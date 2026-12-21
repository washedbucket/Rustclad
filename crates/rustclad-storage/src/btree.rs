//! B+trees of byte keys and values in pages. Keys compare as bytes (see `value::encode_key`); values longer than
//! `MAX_INLINE` move to chains of overflow pages. Leaves link to the next leaf for scans. A tree's root page never
//! moves, so the schema can name it.
//! Current limit: deletes do not merge underfull leaves; an emptied leaf stays linked and is skipped. Space comes back
//! when the table is dropped or the database vacuumed.

use crate::pager::{PAGE, Page, Pager};
use crate::value::{get_varint, put_varint};

pub const MAX_KEY: usize = 960;
const MAX_INLINE: usize = 960;
const HEADER: usize = 7;
const LEAF: u8 = 1;
const INTERIOR: u8 = 2;

enum Node {
    /// Cells of key and stored value (inline or an overflow reference), and the next leaf.
    Leaf { next: u32, cells: Vec<(Vec<u8>, Vec<u8>)> },
    /// Cells of child and separator: the child holds keys below the separator. `right` holds the rest.
    Interior { right: u32, cells: Vec<(u32, Vec<u8>)> },
}

pub fn empty_leaf() -> Vec<u8> {
    encode(&Node::Leaf { next: 0, cells: Vec::new() })
}

fn corrupt() -> String {
    "corrupt database: malformed tree page".into()
}

/// Reading cells straight from page bytes, without decoding whole nodes: the paths every lookup and most inserts
/// take. Whole nodes are decoded only to split them.
fn count(page: &[u8]) -> usize {
    u16::from_le_bytes([page[1], page[2]]) as usize
}

fn link(page: &[u8]) -> u32 {
    u32::from_le_bytes(page[3..7].try_into().expect("4 bytes"))
}

fn span(page: &[u8], at: &mut usize) -> Result<std::ops::Range<usize>, String> {
    let len = get_varint(page, at).ok_or_else(corrupt)? as usize;
    let r = *at..at.checked_add(len).filter(|e| *e <= page.len()).ok_or_else(corrupt)?;
    *at = r.end;
    Ok(r)
}

/// The leaf cell at `at`: key and stored value ranges, and where the next cell starts.
fn leaf_cell(page: &[u8], mut at: usize) -> Result<(std::ops::Range<usize>, std::ops::Range<usize>, usize), String> {
    let k = span(page, &mut at)?;
    let v = span(page, &mut at)?;
    Ok((k, v, at))
}

/// The interior cell at `at`: child, separator range, next cell start.
fn interior_cell(page: &[u8], mut at: usize) -> Result<(u32, std::ops::Range<usize>, usize), String> {
    let child = u32::from_le_bytes(page.get(at..at + 4).ok_or_else(corrupt)?.try_into().expect("4 bytes"));
    at += 4;
    let k = span(page, &mut at)?;
    Ok((child, k, at))
}

/// The child of an interior page to follow for `key`, and its position.
fn raw_child(page: &[u8], key: &[u8]) -> Result<(usize, u32), String> {
    let mut at = HEADER;
    for i in 0..count(page) {
        let (child, k, end) = interior_cell(page, at)?;
        if key < &page[k] {
            return Ok((i, child));
        }
        at = end;
    }
    Ok((count(page), link(page)))
}

/// Descends from `root` to the leaf that holds `key`.
fn leaf_for(p: &mut Pager, root: u32, key: &[u8]) -> Result<(u32, Page), String> {
    let mut n = root;
    loop {
        let page = p.get(n)?;
        match page[0] {
            LEAF => return Ok((n, page)),
            INTERIOR => n = raw_child(&page, key)?.1,
            _ => return Err(corrupt()),
        }
    }
}

/// In a leaf: where `key` is or would go (cell start), its cell when present, and the end of the used bytes.
fn leaf_find(page: &[u8], key: &[u8]) -> Result<(usize, Option<(usize, std::ops::Range<usize>)>, usize), String> {
    let mut at = HEADER;
    let mut pos = None;
    let mut found = None;
    for _ in 0..count(page) {
        let (k, v, end) = leaf_cell(page, at)?;
        if pos.is_none() {
            match page[k].cmp(key) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Equal => {
                    pos = Some(at);
                    found = Some((end, v));
                }
                std::cmp::Ordering::Greater => pos = Some(at),
            }
        }
        at = end;
    }
    Ok((pos.unwrap_or(at), found, at))
}

fn decode(page: &[u8]) -> Result<Node, String> {
    let n = u16::from_le_bytes([page[1], page[2]]) as usize;
    let link = u32::from_le_bytes(page[3..7].try_into().expect("4 bytes"));
    let mut at = HEADER;
    let bytes = |at: &mut usize| -> Result<Vec<u8>, String> {
        let len = get_varint(page, at).ok_or_else(corrupt)? as usize;
        let b = page.get(*at..*at + len).ok_or_else(corrupt)?.to_vec();
        *at += len;
        Ok(b)
    };
    match page[0] {
        LEAF => {
            let mut cells = Vec::with_capacity(n);
            for _ in 0..n {
                let k = bytes(&mut at)?;
                let v = bytes(&mut at)?;
                cells.push((k, v));
            }
            Ok(Node::Leaf { next: link, cells })
        }
        INTERIOR => {
            let mut cells = Vec::with_capacity(n);
            for _ in 0..n {
                let child = u32::from_le_bytes(page.get(at..at + 4).ok_or_else(corrupt)?.try_into().expect("4 bytes"));
                at += 4;
                cells.push((child, bytes(&mut at)?));
            }
            Ok(Node::Interior { right: link, cells })
        }
        _ => Err(corrupt()),
    }
}

fn size(node: &Node) -> usize {
    let v = |n: usize| n + if n < 128 { 1 } else { 2 };
    HEADER
        + match node {
            Node::Leaf { cells, .. } => cells.iter().map(|(k, s)| v(k.len()) + v(s.len())).sum::<usize>(),
            Node::Interior { cells, .. } => cells.iter().map(|(_, k)| 4 + v(k.len())).sum(),
        }
}

fn encode(node: &Node) -> Vec<u8> {
    let mut out = Vec::with_capacity(PAGE);
    let (kind, n, link) = match node {
        Node::Leaf { next, cells } => (LEAF, cells.len(), *next),
        Node::Interior { right, cells } => (INTERIOR, cells.len(), *right),
    };
    out.push(kind);
    out.extend_from_slice(&(n as u16).to_le_bytes());
    out.extend_from_slice(&link.to_le_bytes());
    match node {
        Node::Leaf { cells, .. } => {
            for (k, s) in cells {
                put_varint(&mut out, k.len() as u64);
                out.extend_from_slice(k);
                put_varint(&mut out, s.len() as u64);
                out.extend_from_slice(s);
            }
        }
        Node::Interior { cells, .. } => {
            for (c, k) in cells {
                out.extend_from_slice(&c.to_le_bytes());
                put_varint(&mut out, k.len() as u64);
                out.extend_from_slice(k);
            }
        }
    }
    debug_assert!(out.len() <= PAGE, "node overflows its page");
    out.resize(PAGE, 0);
    out
}

fn load(p: &mut Pager, n: u32) -> Result<Node, String> {
    decode(&p.get(n)?)
}

fn store(p: &mut Pager, n: u32, node: &Node) -> Result<(), String> {
    p.put(n, encode(node))
}

/// A value as stored in a leaf: `0` then the bytes, or `1`, the length and the first overflow page.
fn store_value(p: &mut Pager, value: &[u8]) -> Result<Vec<u8>, String> {
    if value.len() <= MAX_INLINE {
        let mut s = Vec::with_capacity(value.len() + 1);
        s.push(0);
        s.extend_from_slice(value);
        return Ok(s);
    }
    let chunk = PAGE - 4;
    let pages: Vec<u32> = (0..value.len().div_ceil(chunk)).map(|_| p.alloc()).collect::<Result<_, _>>()?;
    for (i, part) in value.chunks(chunk).enumerate() {
        let mut page = vec![0u8; PAGE];
        page[..4].copy_from_slice(&pages.get(i + 1).copied().unwrap_or(0).to_le_bytes());
        page[4..4 + part.len()].copy_from_slice(part);
        p.put(pages[i], page)?;
    }
    let mut s = vec![1];
    s.extend_from_slice(&(value.len() as u64).to_le_bytes());
    s.extend_from_slice(&pages[0].to_le_bytes());
    Ok(s)
}

fn overflow(stored: &[u8]) -> Option<(usize, u32)> {
    (stored.first() == Some(&1) && stored.len() == 13).then(|| {
        (
            u64::from_le_bytes(stored[1..9].try_into().expect("8 bytes")) as usize,
            u32::from_le_bytes(stored[9..13].try_into().expect("4 bytes")),
        )
    })
}

fn load_value(p: &mut Pager, stored: &[u8]) -> Result<Vec<u8>, String> {
    let Some((len, mut page)) = overflow(stored) else { return Ok(stored.get(1..).ok_or_else(corrupt)?.to_vec()) };
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        if page == 0 {
            return Err(corrupt());
        }
        let data = p.get(page)?;
        let take = (len - out.len()).min(PAGE - 4);
        out.extend_from_slice(&data[4..4 + take]);
        page = u32::from_le_bytes(data[..4].try_into().expect("4 bytes"));
    }
    Ok(out)
}

fn free_value(p: &mut Pager, stored: &[u8]) -> Result<(), String> {
    if let Some((_, mut page)) = overflow(stored) {
        while page != 0 {
            let next = u32::from_le_bytes(p.get(page)?[..4].try_into().expect("4 bytes"));
            p.free(page)?;
            page = next;
        }
    }
    Ok(())
}

/// A new, empty tree; returns its root page.
pub fn create(p: &mut Pager) -> Result<u32, String> {
    let n = p.alloc()?;
    p.put(n, empty_leaf())?;
    Ok(n)
}

fn child_for(cells: &[(u32, Vec<u8>)], right: u32, key: &[u8]) -> (usize, u32) {
    let i = cells.partition_point(|(_, sep)| sep.as_slice() <= key);
    (i, cells.get(i).map_or(right, |c| c.0))
}

/// The rightmost leaf of a tree as last written, so keys added in order skip the descent and the cell walk.
pub struct Tail {
    leaf: u32,
    page: Page,
    used: usize,
    last: Vec<u8>,
}

/// Whether the remembered tail of `root` is unchanged and `key` sorts after everything in it.
fn past_tail(p: &mut Pager, root: u32, key: &[u8]) -> Result<bool, String> {
    let Some(t) = p.tails.get(&root) else { return Ok(false) };
    if key <= t.last.as_slice() {
        return Ok(false);
    }
    let (leaf, page) = (t.leaf, t.page.clone());
    Ok(leaf < p.count()? && std::rc::Rc::ptr_eq(&p.get(leaf)?, &page))
}

/// The value under `key`.
pub fn get(p: &mut Pager, root: u32, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
    if past_tail(p, root, key)? {
        return Ok(None);
    }
    let (_, page) = leaf_for(p, root, key)?;
    let mut at = HEADER;
    for _ in 0..count(&page) {
        let (k, v, end) = leaf_cell(&page, at)?;
        match page[k].cmp(key) {
            std::cmp::Ordering::Less => at = end,
            std::cmp::Ordering::Equal => return load_value(p, &page[v]).map(Some),
            std::cmp::Ordering::Greater => break,
        }
    }
    Ok(None)
}

/// Inserts or replaces `key`.
pub fn insert(p: &mut Pager, root: u32, key: &[u8], value: &[u8]) -> Result<(), String> {
    if key.len() > MAX_KEY {
        return Err(format!("key of {} bytes is longer than the {MAX_KEY} an index allows", key.len()));
    }
    let stored = store_value(p, value)?;
    if past_tail(p, root, key)? {
        let t = p.tails.remove(&root).expect("just checked");
        let cell = leaf_bytes(key, &stored);
        let Tail { leaf, page, used, mut last } = t;
        if used + cell.len() <= PAGE {
            let cells = (count(&page) + 1) as u16;
            // Released first, so the pager can write into the page instead of a copy.
            drop(page);
            p.modify(leaf, |out| {
                out[used..used + cell.len()].copy_from_slice(&cell);
                out[1..3].copy_from_slice(&cells.to_le_bytes());
            })?;
            let page = p.get(leaf)?;
            last.clear();
            last.extend_from_slice(key);
            p.tails.insert(root, Tail { leaf, page, used: used + cell.len(), last });
            return Ok(());
        }
    }
    let mut tail = None;
    if let Some((sep, right)) = insert_into(p, root, key, stored, &mut tail)? {
        // The root split: move its contents to a new page and make it the parent of both halves.
        let left = p.alloc()?;
        let old = p.get(root)?.as_ref().clone();
        p.put(left, old)?;
        store(p, root, &Node::Interior { right, cells: vec![(left, sep)] })?;
    } else if let Some((leaf, used)) = tail {
        let page = p.get(leaf)?;
        p.tails.insert(root, Tail { leaf, page, used, last: key.to_vec() });
    }
    Ok(())
}

fn leaf_bytes(key: &[u8], stored: &[u8]) -> Vec<u8> {
    let mut cell = Vec::with_capacity(key.len() + stored.len() + 4);
    put_varint(&mut cell, key.len() as u64);
    cell.extend_from_slice(key);
    put_varint(&mut cell, stored.len() as u64);
    cell.extend_from_slice(stored);
    cell
}

fn insert_into(
    p: &mut Pager,
    page: u32,
    key: &[u8],
    stored: Vec<u8>,
    tail: &mut Option<(u32, usize)>,
) -> Result<Option<(Vec<u8>, u32)>, String> {
    let raw = p.get(page)?;
    if raw[0] == LEAF {
        // Splice the cell into the page bytes when it fits.
        let (pos, found, used) = leaf_find(&raw, key)?;
        let cell = leaf_bytes(key, &stored);
        let cut = found.as_ref().map_or(pos, |(end, _)| *end);
        if used - (cut - pos) + cell.len() <= PAGE {
            if let Some((_, v)) = &found {
                let old = raw[v.clone()].to_vec();
                free_value(p, &old)?;
            }
            let mut out = Vec::with_capacity(PAGE);
            out.extend_from_slice(&raw[..pos]);
            out.extend_from_slice(&cell);
            out.extend_from_slice(&raw[cut..used]);
            let n = count(&raw) + found.is_none() as usize;
            out[1..3].copy_from_slice(&(n as u16).to_le_bytes());
            out.resize(PAGE, 0);
            p.put(page, out)?;
            if link(&raw) == 0 && cut == used {
                *tail = Some((page, pos + cell.len()));
            }
            return Ok(None);
        }
    } else if raw[0] == INTERIOR {
        let (_, child) = raw_child(&raw, key)?;
        let Some(split) = insert_into(p, child, key, stored, tail)? else { return Ok(None) };
        return insert_separator(p, page, key, split);
    }
    match load(p, page)? {
        Node::Leaf { next, mut cells } => {
            match cells.binary_search_by(|(k, _)| k.as_slice().cmp(key)) {
                Ok(i) => {
                    let old = std::mem::replace(&mut cells[i].1, stored);
                    free_value(p, &old)?;
                }
                Err(i) => cells.insert(i, (key.to_vec(), stored)),
            }
            let node = Node::Leaf { next, cells };
            if size(&node) <= PAGE {
                store(p, page, &node)?;
                return Ok(None);
            }
            let Node::Leaf { next, mut cells } = node else { unreachable!() };
            let appended = next == 0 && cells.last().is_some_and(|(k, _)| k.as_slice() == key);
            let cut =
                if appended { cells.len() - 1 } else { split_point(cells.iter().map(|(k, s)| k.len() + s.len() + 4)) };
            let right_cells = cells.split_off(cut);
            let sep = right_cells[0].0.clone();
            let new = p.alloc()?;
            store(p, new, &Node::Leaf { next, cells: right_cells })?;
            store(p, page, &Node::Leaf { next: new, cells })?;
            Ok(Some((sep, new)))
        }
        Node::Interior { .. } => unreachable!("interior pages take the path above"),
    }
}

/// Where to cut cells of these sizes so the halves are as even as possible (at least one cell each side).
/// Adds the separator of a split child to interior `page`, splitting it in turn when full.
fn insert_separator(
    p: &mut Pager,
    page: u32,
    key: &[u8],
    (sep, new): (Vec<u8>, u32),
) -> Result<Option<(Vec<u8>, u32)>, String> {
    let Node::Interior { mut right, mut cells } = load(p, page)? else { return Err(corrupt()) };
    let (i, child) = child_for(&cells, right, key);
    if i == cells.len() {
        cells.push((right, sep));
        right = new;
    } else {
        cells.insert(i, (child, sep));
        cells[i + 1].0 = new;
    }
    let node = Node::Interior { right, cells };
    if size(&node) <= PAGE {
        store(p, page, &node)?;
        return Ok(None);
    }
    let Node::Interior { right, mut cells } = node else { unreachable!() };
    let m = split_point(cells.iter().map(|(_, k)| k.len() + 6)).min(cells.len() - 1);
    let upper = cells.split_off(m + 1);
    let (mid_child, mid_key) = cells.pop().expect("middle cell");
    let new = p.alloc()?;
    store(p, new, &Node::Interior { right, cells: upper })?;
    store(p, page, &Node::Interior { right: mid_child, cells })?;
    Ok(Some((mid_key, new)))
}

fn split_point(sizes: impl Iterator<Item = usize>) -> usize {
    let sizes: Vec<usize> = sizes.collect();
    let total: usize = sizes.iter().sum();
    let mut acc = 0;
    for (i, s) in sizes.iter().enumerate() {
        if acc + s / 2 >= total / 2 && i > 0 {
            return i;
        }
        acc += s;
    }
    sizes.len() - 1
}

/// Removes `key`; true when it was there.
pub fn delete(p: &mut Pager, root: u32, key: &[u8]) -> Result<bool, String> {
    let (n, page) = leaf_for(p, root, key)?;
    let (pos, found, used) = leaf_find(&page, key)?;
    let Some((end, v)) = found else { return Ok(false) };
    let old = page[v].to_vec();
    free_value(p, &old)?;
    let cells = (count(&page) - 1) as u16;
    drop(page);
    p.modify(n, |out| {
        out.copy_within(end..used, pos);
        out[pos + used - end..used].fill(0);
        out[1..3].copy_from_slice(&cells.to_le_bytes());
    })?;
    Ok(true)
}

/// Frees every page of the tree except the root, which becomes an empty leaf; with `all`, frees the root too.
pub fn clear(p: &mut Pager, root: u32, all: bool) -> Result<(), String> {
    fn walk(p: &mut Pager, page: u32) -> Result<(), String> {
        match load(p, page)? {
            Node::Interior { right, cells } => {
                for (c, _) in cells {
                    walk(p, c)?;
                    p.free(c)?;
                }
                walk(p, right)?;
                p.free(right)
            }
            Node::Leaf { cells, .. } => cells.iter().try_for_each(|(_, s)| free_value(p, s)),
        }
    }
    walk(p, root)?;
    if all { p.free(root) } else { p.put(root, empty_leaf()) }
}

/// The largest key in the tree.
pub fn last_key(p: &mut Pager, root: u32) -> Result<Option<Vec<u8>>, String> {
    // Usually the rightmost leaf has keys: take its last one without decoding anything.
    let mut n = root;
    loop {
        let page = p.get(n)?;
        match page[0] {
            INTERIOR => n = link(&page),
            LEAF if count(&page) > 0 => {
                let mut at = HEADER;
                let mut last = None;
                for _ in 0..count(&page) {
                    let (k, _, end) = leaf_cell(&page, at)?;
                    last = Some(k);
                    at = end;
                }
                return Ok(last.map(|k| page[k].to_vec()));
            }
            _ => break,
        }
    }
    /// Leaves may be empty after deletes, so scan the last non-empty one by walking right then backing off.
    fn walk(p: &mut Pager, page: u32) -> Result<Option<Vec<u8>>, String> {
        match load(p, page)? {
            Node::Leaf { cells, .. } => Ok(cells.last().map(|c| c.0.clone())),
            Node::Interior { right, cells } => {
                if let Some(k) = walk(p, right)? {
                    return Ok(Some(k));
                }
                for (c, _) in cells.iter().rev() {
                    if let Some(k) = walk(p, *c)? {
                        return Ok(Some(k));
                    }
                }
                Ok(None)
            }
        }
    }
    walk(p, root)
}

/// A position in a tree's leaves, moving forward.
pub struct Cursor {
    page: Page,
    at: usize,
    left: usize,
}

/// A cursor at the first key at or after `key`.
pub fn seek(p: &mut Pager, root: u32, key: &[u8]) -> Result<Cursor, String> {
    let (_, page) = leaf_for(p, root, key)?;
    let (pos, _, _) = leaf_find(&page, key)?;
    // Count the cells from `pos` on.
    let mut at = HEADER;
    let mut before = 0;
    while at < pos {
        at = leaf_cell(&page, at)?.2;
        before += 1;
    }
    let left = count(&page) - before;
    Ok(Cursor { page, at: pos, left })
}

impl Cursor {
    /// Steps to the next cell: its key and stored value ranges in `self.page`.
    fn step(&mut self, p: &mut Pager) -> Result<Option<(std::ops::Range<usize>, std::ops::Range<usize>)>, String> {
        while self.left == 0 {
            let next = link(&self.page);
            if next == 0 {
                return Ok(None);
            }
            let page = p.get(next)?;
            if page[0] != LEAF {
                return Err(corrupt());
            }
            self.left = count(&page);
            self.page = page;
            self.at = HEADER;
        }
        let (k, v, end) = leaf_cell(&self.page, self.at)?;
        self.at = end;
        self.left -= 1;
        Ok(Some((k, v)))
    }

    /// The next key and value.
    pub fn next(&mut self, p: &mut Pager) -> Result<Option<(Vec<u8>, Vec<u8>)>, String> {
        let Some((k, v)) = self.step(p)? else { return Ok(None) };
        let page = self.page.clone();
        Ok(Some((page[k].to_vec(), load_value(p, &page[v])?)))
    }

    /// The next key and value, written into buffers the caller keeps.
    pub fn next_into(&mut self, p: &mut Pager, key: &mut Vec<u8>, value: &mut Vec<u8>) -> Result<bool, String> {
        let Some((k, v)) = self.step(p)? else { return Ok(false) };
        key.clear();
        key.extend_from_slice(&self.page[k]);
        let stored = &self.page[v];
        if overflow(stored).is_some() {
            *value = load_value(p, stored)?;
        } else {
            value.clear();
            value.extend_from_slice(stored.get(1..).ok_or_else(corrupt)?);
        }
        Ok(true)
    }

    /// The next key only, without reading overflow pages.
    pub fn next_key(&mut self, p: &mut Pager) -> Result<Option<Vec<u8>>, String> {
        Ok(self.step(p)?.map(|(k, _)| self.page[k].to_vec()))
    }
}
