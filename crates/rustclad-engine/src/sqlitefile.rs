//! This file reads and writes SQLite database files directly, without the SQLite library. It knows the file header, pages, B-tree cells and record format. It can list the objects in a file, read the rows of a table, and write a new file from a set of rows.
//!
//!
//! - `MAGIC` and `PAGE`: the file header signature and the page size of 4096 bytes.
//! - `Object` and `Content`: a schema object (table, index and so on) and its contents.
//! - `Item`: one stored item.
//! - `get_varint` and `put_varint`: read and write SQLite variable-length integers.
//! - `Image`: an open database file. `open` reads it, `page` returns one page, `payload` reads a cell's data across overflow pages.
//! - `record(b)`: decodes a record into values.
//! - `walk` and `rows(root)`: walk a B-tree and return its rows.
//! - `objects()`: lists the schema objects.
//! - `class`, `compare`, `compare_rows`: order values the way SQLite does.
//! - `encode_record`: writes values as a record.
//! - `Builder` and `Node`: build a new file from rows.

use crate::value::Value;
use std::cmp::Ordering;
use std::path::Path;

const MAGIC: &[u8; 16] = b"SQLite format 3\0";
const PAGE: usize = 4096;

pub struct Object {
    pub kind: String,
    pub name: String,
    pub table: String,
    pub root: u32,
    pub sql: Option<String>,
}

pub enum Content {
    None,
    Table(Vec<(i64, Vec<Value>)>),
    Index(Vec<Vec<Value>>),
}

pub struct Item {
    pub kind: String,
    pub name: String,
    pub table: String,
    pub sql: Option<String>,
    pub content: Content,
}

fn be16(b: &[u8], at: usize) -> usize {
    (b[at] as usize) << 8 | b[at + 1] as usize
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn get_varint(b: &[u8], at: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    for i in 0..9 {
        let byte = *b.get(*at).ok_or("sqlite: truncated varint")?;
        *at += 1;
        if i == 8 {
            return Ok(v << 8 | byte as u64);
        }
        v = v << 7 | (byte & 0x7f) as u64;
        if byte < 0x80 {
            return Ok(v);
        }
    }
    Err("sqlite: bad varint".into())
}

fn put_varint(out: &mut Vec<u8>, v: u64) {
    if v >> 56 != 0 {
        let mut tmp = [0u8; 9];
        tmp[8] = v as u8;
        let mut rest = v >> 8;
        for i in (0..8).rev() {
            tmp[i] = (rest & 0x7f) as u8 | 0x80;
            rest >>= 7;
        }
        out.extend_from_slice(&tmp);
        return;
    }
    let mut tmp = [0u8; 9];
    let mut n = 0;
    let mut rest = v;
    loop {
        tmp[n] = (rest & 0x7f) as u8;
        n += 1;
        rest >>= 7;
        if rest == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(tmp[i] | if i == 0 { 0 } else { 0x80 });
    }
}

pub struct Image {
    data: Vec<u8>,
    page: usize,
    usable: usize,
    encoding: u32,
}

impl Image {
    pub fn open(path: &Path) -> Result<Image, String> {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if data.len() < 100 || &data[..16] != MAGIC {
            return Err("not a SQLite database file".into());
        }
        let page = match be16(&data, 16) {
            1 => 65536,
            n if n >= 512 && n.is_power_of_two() => n,
            _ => return Err("sqlite: bad page size".into()),
        };
        let usable = page - data[20] as usize;
        let encoding = be32(&data, 56);
        if !(1..=3).contains(&encoding) && encoding != 0 {
            return Err("sqlite: unknown text encoding".into());
        }
        if data.len() % page != 0 {
            return Err("sqlite: the file is not a whole number of pages".into());
        }
        Ok(Image { data, page, usable, encoding: encoding.max(1) })
    }

    fn page(&self, n: u32) -> Result<&[u8], String> {
        let at = (n as usize).checked_sub(1).ok_or("sqlite: page zero")? * self.page;
        self.data.get(at..at + self.page).ok_or_else(|| "sqlite: page past the end of the file".to_string())
    }

    fn payload(&self, page: &[u8], mut at: usize, total: usize, index: bool) -> Result<Vec<u8>, String> {
        let u = self.usable;
        let max_local = if index { (u - 12) * 64 / 255 - 23 } else { u - 35 };
        let min_local = (u - 12) * 32 / 255 - 23;
        let local = if total <= max_local {
            total
        } else {
            let k = min_local + (total - min_local) % (u - 4);
            if k <= max_local { k } else { min_local }
        };
        let mut out = page.get(at..at + local).ok_or("sqlite: cell past the end of its page")?.to_vec();
        at += local;
        if total > local {
            let mut next = be32(page, at);
            while out.len() < total {
                if next == 0 {
                    return Err("sqlite: overflow chain ends early".into());
                }
                let p = self.page(next)?;
                let take = (total - out.len()).min(u - 4);
                out.extend_from_slice(&p[4..4 + take]);
                next = be32(p, 0);
            }
        }
        Ok(out)
    }

    fn text(&self, bytes: &[u8]) -> String {
        match self.encoding {
            2 | 3 => {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| {
                        if self.encoding == 2 {
                            u16::from_le_bytes([c[0], c[1]])
                        } else {
                            u16::from_be_bytes([c[0], c[1]])
                        }
                    })
                    .collect();
                String::from_utf16_lossy(&units)
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        }
    }

    fn record(&self, b: &[u8]) -> Result<Vec<Value>, String> {
        let bad = || "sqlite: corrupt record".to_string();
        let mut at = 0;
        let header = get_varint(b, &mut at)? as usize;
        let mut types = Vec::new();
        while at < header {
            types.push(get_varint(b, &mut at)?);
        }
        let mut pos = header;
        let mut out = Vec::with_capacity(types.len());
        for t in types {
            let size = match t {
                0 | 8 | 9 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 4,
                5 => 6,
                6 | 7 => 8,
                n if n >= 12 => (n as usize - 12) / 2,
                _ => return Err(bad()),
            };
            let body = b.get(pos..pos + size).ok_or_else(bad)?;
            pos += size;
            out.push(match t {
                0 => Value::Null,
                8 => Value::Int(0),
                9 => Value::Int(1),
                1..=6 => {
                    let mut v: i64 = if body[0] & 0x80 != 0 { -1 } else { 0 };
                    for &x in body {
                        v = v << 8 | x as i64;
                    }
                    Value::Int(v)
                }
                7 => Value::Real(f64::from_bits(u64::from_be_bytes(body.try_into().map_err(|_| bad())?))),
                n if n % 2 == 0 => Value::Blob(body.to_vec()),
                _ => Value::Text(self.text(body)),
            });
        }
        Ok(out)
    }

    fn walk(&self, root: u32, out: &mut Vec<(i64, Vec<u8>)>, depth: usize) -> Result<(), String> {
        if depth > 40 {
            return Err("sqlite: b-tree too deep".into());
        }
        let p = self.page(root)?;
        let base = if root == 1 { 100 } else { 0 };
        let kind = p[base];
        let cells = be16(p, base + 3);
        match kind {
            13 => {
                for i in 0..cells {
                    let cell = be16(p, base + 8 + 2 * i);
                    let mut at = cell;
                    let total = get_varint(p, &mut at)? as usize;
                    let rowid = get_varint(p, &mut at)? as i64;
                    let payload = self.payload(p, at, total, false)?;
                    out.push((rowid, payload));
                }
                Ok(())
            }
            5 => {
                for i in 0..cells {
                    let cell = be16(p, base + 12 + 2 * i);
                    self.walk(be32(p, cell), out, depth + 1)?;
                }
                self.walk(be32(p, base + 8), out, depth + 1)
            }
            _ => Err("sqlite: unexpected b-tree page type".into()),
        }
    }

    pub fn rows(&self, root: u32) -> Result<Vec<(i64, Vec<Value>)>, String> {
        let mut raw = Vec::new();
        self.walk(root, &mut raw, 0)?;
        raw.into_iter().map(|(id, b)| Ok((id, self.record(&b)?))).collect()
    }

    pub fn objects(&self) -> Result<Vec<Object>, String> {
        let mut out = Vec::new();
        for (_, row) in self.rows(1)? {
            if row.len() < 5 {
                return Err("sqlite: corrupt schema row".into());
            }
            let text = |v: &Value| match v {
                Value::Text(s) => s.clone(),
                _ => String::new(),
            };
            out.push(Object {
                kind: text(&row[0]),
                name: text(&row[1]),
                table: text(&row[2]),
                root: if let Value::Int(i) = row[3] { i as u32 } else { 0 },
                sql: if let Value::Text(s) = &row[4] { Some(s.clone()) } else { None },
            });
        }
        Ok(out)
    }
}

fn class(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Int(_) | Value::Real(_) => 1,
        Value::Text(_) => 2,
        Value::Blob(_) => 3,
    }
}

fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Int(x), Value::Real(y)) => (*x as f64).partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::Real(x), Value::Int(y)) => x.partial_cmp(&(*y as f64)).unwrap_or(Ordering::Equal),
        (Value::Real(x), Value::Real(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::Text(x), Value::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Blob(x), Value::Blob(y)) => x.cmp(y),
        _ => class(a).cmp(&class(b)),
    }
}

fn compare_rows(a: &[Value], b: &[Value]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = compare(x, y);
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

fn encode_record(values: &[Value]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut body = Vec::new();
    for v in values {
        match v {
            Value::Null => put_varint(&mut types, 0),
            Value::Int(0) => put_varint(&mut types, 8),
            Value::Int(1) => put_varint(&mut types, 9),
            Value::Int(i) => {
                let (t, n) = if i8::try_from(*i).is_ok() {
                    (1, 1)
                } else if i16::try_from(*i).is_ok() {
                    (2, 2)
                } else if (-(1 << 23)..(1 << 23)).contains(i) {
                    (3, 3)
                } else if i32::try_from(*i).is_ok() {
                    (4, 4)
                } else if (-(1i64 << 47)..(1i64 << 47)).contains(i) {
                    (5, 6)
                } else {
                    (6, 8)
                };
                put_varint(&mut types, t);
                body.extend_from_slice(&i.to_be_bytes()[8 - n..]);
            }
            Value::Real(r) => {
                put_varint(&mut types, 7);
                body.extend_from_slice(&r.to_bits().to_be_bytes());
            }
            Value::Text(s) => {
                put_varint(&mut types, 13 + 2 * s.len() as u64);
                body.extend_from_slice(s.as_bytes());
            }
            Value::Blob(b) => {
                put_varint(&mut types, 12 + 2 * b.len() as u64);
                body.extend_from_slice(b);
            }
        }
    }
    let mut size = types.len() + 1;
    if size >= 127 {
        size = types.len() + 2;
    }
    let mut out = Vec::with_capacity(size + body.len());
    put_varint(&mut out, size as u64);
    out.extend_from_slice(&types);
    out.extend_from_slice(&body);
    out
}

struct Builder {
    pages: Vec<Vec<u8>>,
}

struct Node {
    page: u32,
    max_key: i64,
}

impl Builder {
    fn alloc(&mut self) -> u32 {
        self.pages.push(vec![0u8; PAGE]);
        self.pages.len() as u32
    }

    fn local_size(total: usize, index: bool) -> usize {
        let max_local = if index { (PAGE - 12) * 64 / 255 - 23 } else { PAGE - 35 };
        let min_local = (PAGE - 12) * 32 / 255 - 23;
        if total <= max_local {
            total
        } else {
            let k = min_local + (total - min_local) % (PAGE - 4);
            if k <= max_local { k } else { min_local }
        }
    }

    fn spill(&mut self, payload: &[u8], index: bool) -> Vec<u8> {
        let local = Self::local_size(payload.len(), index);
        let mut cell = Vec::new();
        put_varint(&mut cell, payload.len() as u64);
        cell.extend_from_slice(&payload[..local]);
        if payload.len() > local {
            let rest = &payload[local..];
            let chunks: Vec<&[u8]> = rest.chunks(PAGE - 4).collect();
            let numbers: Vec<u32> = chunks.iter().map(|_| self.alloc()).collect();
            for (i, chunk) in chunks.iter().enumerate() {
                let next = numbers.get(i + 1).copied().unwrap_or(0);
                let page = &mut self.pages[numbers[i] as usize - 1];
                page[..4].copy_from_slice(&next.to_be_bytes());
                page[4..4 + chunk.len()].copy_from_slice(chunk);
            }
            cell.extend_from_slice(&numbers[0].to_be_bytes());
        }
        cell
    }

    fn image(kind: u8, base: usize, cells: &[Vec<u8>], right: Option<u32>) -> Vec<u8> {
        let mut page = vec![0u8; PAGE];
        let header = if right.is_some() { 12 } else { 8 };
        page[base] = kind;
        page[base + 3..base + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
        if let Some(r) = right {
            page[base + 8..base + 12].copy_from_slice(&r.to_be_bytes());
        }
        let mut top = PAGE;
        for (i, cell) in cells.iter().enumerate() {
            top -= cell.len();
            page[top..top + cell.len()].copy_from_slice(cell);
            let slot = base + header + 2 * i;
            page[slot..slot + 2].copy_from_slice(&(top as u16).to_be_bytes());
        }
        page[base + 5..base + 7].copy_from_slice(&(top as u16).to_be_bytes());
        page
    }

    fn table_leaf_cells(&mut self, rows: &[(i64, Vec<Value>)]) -> Vec<(i64, Vec<u8>)> {
        let mut out = Vec::with_capacity(rows.len());
        for (id, values) in rows {
            let payload = encode_record(values);
            let body = self.spill(&payload, false);
            let mut cell = Vec::new();
            let mut at = 0;
            let total = get_varint(&body, &mut at).unwrap_or(0);
            put_varint(&mut cell, total);
            put_varint(&mut cell, *id as u64);
            cell.extend_from_slice(&body[at..]);
            out.push((*id, cell));
        }
        out
    }

    fn table(&mut self, rows: &[(i64, Vec<Value>)], fixed_root: Option<u32>) -> u32 {
        let cells = self.table_leaf_cells(rows);
        let base_for = |root: bool| if root && fixed_root == Some(1) { 100 } else { 0 };
        let capacity = |base: usize, header: usize| PAGE - base - header;
        let mut groups: Vec<Vec<(i64, Vec<u8>)>> = Vec::new();
        let mut current: Vec<(i64, Vec<u8>)> = Vec::new();
        let mut used = 0;
        let limit = capacity(0, 8);
        for c in cells {
            if !current.is_empty() && used + c.1.len() + 2 > limit {
                groups.push(std::mem::take(&mut current));
                used = 0;
            }
            used += c.1.len() + 2;
            current.push(c);
        }
        groups.push(current);
        if groups.len() == 1 {
            let only = groups.pop().unwrap_or_default();
            let cells: Vec<Vec<u8>> = only.into_iter().map(|c| c.1).collect();
            let root = fixed_root.unwrap_or_else(|| self.alloc());
            let base = base_for(true);
            let fits = cells.iter().map(|c| c.len() + 2).sum::<usize>() <= capacity(base, 8);
            if fits {
                self.pages[root as usize - 1] = Self::image(13, base, &cells, None);
                return root;
            }
            let mid = cells.len() / 2;
            let left = Self::image(13, 0, &cells[..mid], None);
            let right = Self::image(13, 0, &cells[mid..], None);
            let (l, r) = (self.alloc(), self.alloc());
            self.pages[l as usize - 1] = left;
            self.pages[r as usize - 1] = right;
            return self.interior_table(
                vec![Node { page: l, max_key: rows[mid - 1].0 }, Node { page: r, max_key: rows[rows.len() - 1].0 }],
                fixed_root,
            );
        }
        let mut level: Vec<Node> = Vec::new();
        for g in groups {
            let max_key = g.last().map(|c| c.0).unwrap_or(0);
            let cells: Vec<Vec<u8>> = g.into_iter().map(|c| c.1).collect();
            let p = self.alloc();
            self.pages[p as usize - 1] = Self::image(13, 0, &cells, None);
            level.push(Node { page: p, max_key });
        }
        self.interior_table(level, fixed_root)
    }

    fn interior_table(&mut self, mut level: Vec<Node>, fixed_root: Option<u32>) -> u32 {
        loop {
            let n = level.len();
            let cell_of = |node: &Node| {
                let mut c = Vec::new();
                c.extend_from_slice(&node.page.to_be_bytes());
                put_varint(&mut c, node.max_key as u64);
                c
            };
            let fits = |nodes: &[Node], base: usize| {
                nodes[..nodes.len() - 1].iter().map(|x| cell_of(x).len() + 2).sum::<usize>() <= PAGE - base - 12
            };
            let top_base = if fixed_root == Some(1) { 100 } else { 0 };
            if n <= 1 {
                return level[0].page;
            }
            if fits(&level, top_base) {
                let cells: Vec<Vec<u8>> = level[..n - 1].iter().map(cell_of).collect();
                let root = fixed_root.unwrap_or_else(|| self.alloc());
                self.pages[root as usize - 1] = Self::image(5, top_base, &cells, Some(level[n - 1].page));
                return root;
            }
            let mut p = 2;
            let sizes = loop {
                let groups: Vec<usize> = (0..p).map(|i| (n * (i + 1) / p) - (n * i / p)).collect();
                let mut start = 0;
                let mut ok = true;
                for &g in &groups {
                    if g < 2 || !fits(&level[start..start + g], 0) {
                        ok = false;
                        break;
                    }
                    start += g;
                }
                if ok {
                    break groups;
                }
                p += 1;
                if p > n {
                    break vec![n];
                }
            };
            let mut next = Vec::new();
            let mut start = 0;
            for g in sizes {
                let slice = &level[start..start + g];
                let cells: Vec<Vec<u8>> = slice[..g - 1].iter().map(cell_of).collect();
                let page = self.alloc();
                self.pages[page as usize - 1] = Self::image(5, 0, &cells, Some(slice[g - 1].page));
                next.push(Node { page, max_key: slice[g - 1].max_key });
                start += g;
            }
            level = next;
        }
    }

    fn index(&mut self, entries: &[Vec<Value>]) -> u32 {
        let bodies: Vec<Vec<u8>> = entries.iter().map(|e| self.spill(&encode_record(e), true)).collect();
        let m = bodies.len();
        let leaf_size = |i: usize| bodies[i].len() + 2;
        let leaf_limit = PAGE - 8;
        let mut leaves = 1;
        let plan = loop {
            let seps = leaves - 1;
            if m < seps + leaves.max(1) && leaves > 1 {
                break None;
            }
            let leaf_entries = m - seps;
            let mut layout: Vec<(usize, usize)> = Vec::new();
            let mut start = 0;
            let mut ok = true;
            for i in 0..leaves {
                let count = (leaf_entries * (i + 1) / leaves) - (leaf_entries * i / leaves);
                let bytes: usize = (start..start + count).map(leaf_size).sum();
                if bytes > leaf_limit {
                    ok = false;
                    break;
                }
                layout.push((start, count));
                start += count + 1;
            }
            if ok {
                break Some(layout);
            }
            leaves += 1;
        };
        let layout = match plan {
            Some(l) => l,
            None => vec![(0, m)],
        };
        let mut nodes: Vec<u32> = Vec::new();
        let mut seps: Vec<usize> = Vec::new();
        for (i, &(start, count)) in layout.iter().enumerate() {
            let cells: Vec<Vec<u8>> = (start..start + count).map(|j| bodies[j].clone()).collect();
            let page = self.alloc();
            self.pages[page as usize - 1] = Self::image(10, 0, &cells, None);
            nodes.push(page);
            if i + 1 < layout.len() {
                seps.push(start + count);
            }
        }
        while nodes.len() > 1 {
            let n = nodes.len();
            let cell_size = |sep: usize| 4 + bodies[sep].len() + 2;
            let fits = |from: usize, g: usize, seps: &[usize]| {
                (from..from + g - 1).map(|j| cell_size(seps[j])).sum::<usize>() <= PAGE - 12
            };
            let mut p = 1;
            let sizes = loop {
                let groups: Vec<usize> = (0..p).map(|i| (n * (i + 1) / p) - (n * i / p)).collect();
                let mut start = 0;
                let mut ok = true;
                for &g in &groups {
                    if g < 2 || !fits(start, g, &seps) {
                        ok = false;
                        break;
                    }
                    start += g;
                }
                if ok {
                    break groups;
                }
                p += 1;
                if p > n / 2 {
                    break vec![n];
                }
            };
            let mut next_nodes = Vec::new();
            let mut next_seps = Vec::new();
            let mut start = 0;
            for (gi, g) in sizes.iter().enumerate() {
                let mut cells = Vec::new();
                for j in start..start + g - 1 {
                    let mut c = nodes[j].to_be_bytes().to_vec();
                    c.extend_from_slice(&bodies[seps[j]]);
                    cells.push(c);
                }
                let page = self.alloc();
                self.pages[page as usize - 1] = Self::image(2, 0, &cells, Some(nodes[start + g - 1]));
                next_nodes.push(page);
                if gi + 1 < sizes.len() {
                    next_seps.push(seps[start + g - 1]);
                }
                start += g;
            }
            nodes = next_nodes;
            seps = next_seps;
        }
        nodes[0]
    }
}

pub fn sort_index_entries(entries: &mut [Vec<Value>]) {
    entries.sort_by(|a, b| compare_rows(a, b));
}

pub fn write(path: &Path, items: Vec<Item>) -> Result<(), String> {
    let mut b = Builder { pages: vec![vec![0u8; PAGE]] };
    let mut schema: Vec<(i64, Vec<Value>)> = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        let root = match &item.content {
            Content::Table(rows) => b.table(rows, None),
            Content::Index(entries) => b.index(entries),
            Content::None => 0,
        };
        schema.push((
            i as i64 + 1,
            vec![
                Value::Text(item.kind),
                Value::Text(item.name),
                Value::Text(item.table),
                Value::Int(root as i64),
                item.sql.map(Value::Text).unwrap_or(Value::Null),
            ],
        ));
    }
    b.table(&schema, Some(1));
    let count = b.pages.len() as u32;
    let first = &mut b.pages[0];
    first[..16].copy_from_slice(MAGIC);
    first[16..18].copy_from_slice(&(PAGE as u16).to_be_bytes());
    first[18] = 1;
    first[19] = 1;
    first[21] = 64;
    first[22] = 32;
    first[23] = 32;
    first[24..28].copy_from_slice(&1u32.to_be_bytes());
    first[28..32].copy_from_slice(&count.to_be_bytes());
    first[40..44].copy_from_slice(&1u32.to_be_bytes());
    first[44..48].copy_from_slice(&4u32.to_be_bytes());
    first[56..60].copy_from_slice(&1u32.to_be_bytes());
    first[92..96].copy_from_slice(&1u32.to_be_bytes());
    first[96..100].copy_from_slice(&3_045_000u32.to_be_bytes());
    let mut file = Vec::with_capacity(b.pages.len() * PAGE);
    for p in &b.pages {
        file.extend_from_slice(p);
    }
    let tmp = path.with_extension("rustclad-tmp");
    std::fs::write(&tmp, &file).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}
