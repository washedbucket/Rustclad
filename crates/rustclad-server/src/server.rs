//! A PostgreSQL wire protocol (v3) server, so `psql`, drivers and tools can use a Rustclad file. One thread owns
//! the database and runs requests in order; each connection has a thread. While a connection holds a transaction,
//! the others wait for it to end.
//!
//! Simple and extended queries are supported. Extended statements run at Bind, so Describe of a portal knows its
//! columns; Describe of a statement reports parameters only. Results go out as text unless a client asks for
//! binary integers, reals, text or bytes.
//! Current limit: no authentication yet, so the server only listens on loopback addresses; add SCRAM-SHA-256 before
//! allowing other interfaces.

use crate::value::Value;
use crate::{Database, Rows};
use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

pub(crate) enum Request {
    Run { conn: u64, sql: String, params: Vec<Value>, reply: Sender<(Result<Vec<Rows>, String>, bool)> },
    Close { conn: u64 },
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Serves the database at `path` (`None`: in memory) on `addr` until the process ends.
pub fn serve(path: Option<PathBuf>, addr: &str) -> Result<(), String> {
    serve_both(path, addr, None)
}

/// Like `serve`, and also speaks the MySQL and MariaDB protocol on `mysql` when given. Both listen on loopback only.
pub fn serve_both(path: Option<PathBuf>, addr: &str, mysql: Option<&str>) -> Result<(), String> {
    let listener = TcpListener::bind(addr).map_err(|e| format!("cannot listen on {addr}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    if !local.ip().is_loopback() {
        return Err("only loopback addresses are allowed until password authentication is added".into());
    }
    let mysql_listener = match mysql {
        Some(a) => {
            let l = TcpListener::bind(a).map_err(|e| format!("cannot listen on {a}: {e}"))?;
            if !l.local_addr().map_err(|e| e.to_string())?.ip().is_loopback() {
                return Err("only loopback addresses are allowed until password authentication is added".into());
            }
            Some(l)
        }
        None => None,
    };
    let (tx, rx) = channel();
    let (ready_tx, ready_rx) = channel();
    std::thread::spawn(move || worker(path, rx, ready_tx));
    ready_rx.recv().map_err(|_| "the database thread stopped".to_string())??;
    eprintln!("Rustclad listening on {local} (PostgreSQL protocol)");
    if let Some(l) = mysql_listener {
        eprintln!("Rustclad listening on {} (MySQL protocol)", l.local_addr().map_err(|e| e.to_string())?);
        let tx = tx.clone();
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(stream) = stream else { continue };
                let tx = tx.clone();
                let conn = NEXT.fetch_add(1, Ordering::Relaxed);
                std::thread::spawn(move || {
                    let _ = crate::mysql::run(stream, conn, tx.clone());
                    let _ = tx.send(Request::Close { conn });
                });
            }
        });
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let tx = tx.clone();
        let conn = NEXT.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let _ = Session { conn, tx: tx.clone(), statements: HashMap::new(), portals: HashMap::new() }.run(stream);
            let _ = tx.send(Request::Close { conn });
        });
    }
    Ok(())
}

fn worker(path: Option<PathBuf>, rx: Receiver<Request>, ready: Sender<Result<(), String>>) {
    let mut db = match path {
        Some(p) => match Database::open(&p) {
            Ok(db) => db,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        },
        None => Database::memory(),
    };
    let _ = ready.send(Ok(()));
    let mut owner: Option<u64> = None;
    let mut waiting: VecDeque<Request> = VecDeque::new();
    while let Ok(first) = rx.recv() {
        let mut queue = VecDeque::from([first]);
        while let Some(req) = queue.pop_front() {
            match req {
                Request::Close { conn } => {
                    if owner == Some(conn) {
                        let _ = db.execute("ROLLBACK", &[]);
                        owner = None;
                        queue.extend(waiting.drain(..));
                    }
                    waiting.retain(|r| !matches!(r, Request::Run { conn: c, .. } if *c == conn));
                }
                Request::Run { conn, .. } if owner.is_some_and(|o| o != conn) => waiting.push_back(req),
                Request::Run { conn, sql, params, reply } => {
                    let r = db.execute_all(&sql, &params);
                    let open = db.in_transaction();
                    let _ = reply.send((r, open));
                    let before = owner;
                    owner = open.then_some(conn);
                    if before.is_some() && owner.is_none() {
                        queue.extend(waiting.drain(..));
                    }
                }
            }
        }
    }
}

struct Statement {
    sql: String,
    types: Vec<u32>,
    params: usize,
}

struct Portal {
    result: Result<Vec<Rows>, String>,
    formats: Vec<i16>,
}

struct Session {
    conn: u64,
    tx: Sender<Request>,
    statements: HashMap<String, Statement>,
    portals: HashMap<String, Portal>,
}

fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.replace('\0', "").as_bytes());
    out.push(0);
}

/// Appends a message: type, length, body.
fn message(out: &mut Vec<u8>, kind: u8, body: &[u8]) {
    out.push(kind);
    put_i32(out, body.len() as i32 + 4);
    out.extend_from_slice(body);
}

fn type_oid(rows: &Rows, col: usize) -> u32 {
    match rows.rows.iter().map(|r| &r[col]).find(|v| !v.is_null()) {
        Some(Value::Int(_)) => 20,
        Some(Value::Real(_)) => 701,
        Some(Value::Blob(_)) => 17,
        _ => 25,
    }
}

fn sqlstate(message: &str) -> &'static str {
    let m = message.to_ascii_lowercase();
    if m.contains("unique constraint") {
        "23505"
    } else if m.contains("foreign key") {
        "23503"
    } else if m.contains("not null constraint") {
        "23502"
    } else if m.contains("check constraint") {
        "23514"
    } else if m.contains("no such table") {
        "42P01"
    } else if m.contains("no such column") {
        "42703"
    } else if m.contains("already exists") {
        "42P07"
    } else if m.contains("expected") || m.contains("unexpected") || m.contains("unknown statement") {
        "42601"
    } else {
        "XX000"
    }
}

fn error(out: &mut Vec<u8>, text: &str) {
    let mut body = Vec::new();
    for (field, value) in [(b'S', "ERROR"), (b'V', "ERROR"), (b'C', sqlstate(text)), (b'M', text)] {
        body.push(field);
        put_str(&mut body, value);
    }
    body.push(0);
    message(out, b'E', &body);
}

fn row_description(out: &mut Vec<u8>, rows: &Rows, formats: &[i16]) {
    let mut body = Vec::new();
    body.extend_from_slice(&(rows.columns.len() as i16).to_be_bytes());
    for (i, name) in rows.columns.iter().enumerate() {
        put_str(&mut body, name);
        put_i32(&mut body, 0);
        body.extend_from_slice(&0i16.to_be_bytes());
        put_i32(&mut body, type_oid(rows, i) as i32);
        let size: i16 = match type_oid(rows, i) {
            20 | 701 => 8,
            _ => -1,
        };
        body.extend_from_slice(&size.to_be_bytes());
        put_i32(&mut body, -1);
        body.extend_from_slice(&format_of(formats, i).to_be_bytes());
    }
    message(out, b'T', &body);
}

fn format_of(formats: &[i16], i: usize) -> i16 {
    match formats.len() {
        0 => 0,
        1 => formats[0],
        _ => formats.get(i).copied().unwrap_or(0),
    }
}

fn data_rows(out: &mut Vec<u8>, rows: &Rows, formats: &[i16]) {
    for row in &rows.rows {
        let mut body = Vec::new();
        body.extend_from_slice(&(row.len() as i16).to_be_bytes());
        for (i, v) in row.iter().enumerate() {
            let bytes: Option<Vec<u8>> = match (v, format_of(formats, i)) {
                (Value::Null, _) => None,
                (Value::Int(n), 1) => Some(n.to_be_bytes().to_vec()),
                (Value::Real(r), 1) => Some(r.to_be_bytes().to_vec()),
                (Value::Blob(b), 1) => Some(b.clone()),
                (Value::Real(r), _) => Some(pg_real(*r).into_bytes()),
                (v, _) => Some(v.as_text().into_bytes()),
            };
            match bytes {
                None => put_i32(&mut body, -1),
                Some(b) => {
                    put_i32(&mut body, b.len() as i32);
                    body.extend_from_slice(&b);
                }
            }
        }
        message(out, b'D', &body);
    }
}

fn pg_real(r: f64) -> String {
    if r.is_nan() {
        "NaN".into()
    } else if r.is_infinite() {
        if r > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else {
        format!("{r}")
    }
}

fn complete(out: &mut Vec<u8>, rows: &Rows) {
    let mut body = Vec::new();
    put_str(&mut body, if rows.tag.is_empty() { "OK" } else { &rows.tag });
    message(out, b'C', &body);
}

/// A parameter sent in binary, read by its declared type.
fn binary_param(bytes: &[u8], oid: u32) -> Value {
    let be = |n: usize| bytes.len() == n;
    match oid {
        20 if be(8) => Value::Int(i64::from_be_bytes(bytes.try_into().expect("8"))),
        23 if be(4) => Value::Int(i32::from_be_bytes(bytes.try_into().expect("4")) as i64),
        21 if be(2) => Value::Int(i16::from_be_bytes(bytes.try_into().expect("2")) as i64),
        701 if be(8) => Value::Real(f64::from_be_bytes(bytes.try_into().expect("8"))),
        700 if be(4) => Value::Real(f32::from_be_bytes(bytes.try_into().expect("4")) as f64),
        16 if be(1) => Value::Int(bytes[0] as i64),
        17 => Value::Blob(bytes.to_vec()),
        _ => Value::Text(String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// Reads PostgreSQL message fields.
struct Fields<'a> {
    b: &'a [u8],
    at: usize,
}

impl Fields<'_> {
    fn str(&mut self) -> Result<String, String> {
        let end = self.b[self.at..].iter().position(|&c| c == 0).ok_or("malformed message")?;
        let s = String::from_utf8_lossy(&self.b[self.at..self.at + end]).into_owned();
        self.at += end + 1;
        Ok(s)
    }

    fn i16(&mut self) -> Result<i16, String> {
        let v = self.b.get(self.at..self.at + 2).ok_or("malformed message")?;
        self.at += 2;
        Ok(i16::from_be_bytes([v[0], v[1]]))
    }

    fn i32(&mut self) -> Result<i32, String> {
        let v = self.b.get(self.at..self.at + 4).ok_or("malformed message")?;
        self.at += 4;
        Ok(i32::from_be_bytes(v.try_into().expect("4")))
    }

    fn bytes(&mut self, n: usize) -> Result<&[u8], String> {
        let v = self.b.get(self.at..self.at + n).ok_or("malformed message")?;
        self.at += n;
        Ok(v)
    }
}

const MAX_MESSAGE: usize = 256 << 20;

impl Session {
    fn query(&self, sql: &str, params: Vec<Value>) -> (Result<Vec<Rows>, String>, bool) {
        let (reply, rx) = channel();
        if self.tx.send(Request::Run { conn: self.conn, sql: sql.to_string(), params, reply }).is_err() {
            return (Err("the database stopped".into()), false);
        }
        rx.recv().unwrap_or((Err("the database stopped".into()), false))
    }

    fn run(mut self, stream: TcpStream) -> Result<(), String> {
        let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let io = |e: std::io::Error| e.to_string();
        // Startup: SSL and GSS requests get a "no", then the startup message.
        loop {
            let mut len = [0u8; 4];
            reader.read_exact(&mut len).map_err(io)?;
            let len = i32::from_be_bytes(len) as usize;
            if !(8..=10_000).contains(&len) {
                return Err("bad startup message".into());
            }
            let mut body = vec![0u8; len - 4];
            reader.read_exact(&mut body).map_err(io)?;
            let code = i32::from_be_bytes(body[..4].try_into().expect("4"));
            match code {
                80877103 | 80877104 => writer.write_all(b"N").map_err(io)?,
                80877102 => return Ok(()),
                196608 => break,
                _ => return Err("unsupported protocol version".into()),
            }
        }
        let mut out = Vec::new();
        message(&mut out, b'R', &0i32.to_be_bytes());
        for (k, v) in [
            ("server_version", "16.0"),
            ("server_encoding", "UTF8"),
            ("client_encoding", "UTF8"),
            ("DateStyle", "ISO, MDY"),
            ("integer_datetimes", "on"),
            ("standard_conforming_strings", "on"),
        ] {
            let mut body = Vec::new();
            put_str(&mut body, k);
            put_str(&mut body, v);
            message(&mut out, b'S', &body);
        }
        let mut key = Vec::new();
        put_i32(&mut key, self.conn as i32);
        put_i32(&mut key, 0);
        message(&mut out, b'K', &key);
        message(&mut out, b'Z', b"I");
        writer.write_all(&out).map_err(io)?;
        let mut in_transaction = false;
        // After an error in an extended exchange, messages are skipped until Sync.
        let mut skipping = false;
        loop {
            let mut head = [0u8; 5];
            if reader.read_exact(&mut head).is_err() {
                return Ok(());
            }
            let len = i32::from_be_bytes(head[1..5].try_into().expect("4")) as usize;
            if !(4..=MAX_MESSAGE).contains(&len) {
                return Err("message too large".into());
            }
            let mut body = vec![0u8; len - 4];
            reader.read_exact(&mut body).map_err(io)?;
            let mut f = Fields { b: &body, at: 0 };
            let mut out = Vec::new();
            let kind = head[0];
            if skipping && kind != b'S' && kind != b'X' {
                continue;
            }
            let r: Result<(), String> = (|| {
                match kind {
                    b'Q' => {
                        let sql = f.str()?;
                        if sql.trim().trim_matches(';').trim().is_empty() {
                            message(&mut out, b'I', &[]);
                        } else {
                            let (results, open) = self.query(&sql, Vec::new());
                            in_transaction = open;
                            match results {
                                Ok(all) => {
                                    for rows in &all {
                                        if !rows.columns.is_empty() {
                                            row_description(&mut out, rows, &[]);
                                            data_rows(&mut out, rows, &[]);
                                        }
                                        complete(&mut out, rows);
                                    }
                                }
                                Err(e) => error(&mut out, &e),
                            }
                        }
                        message(&mut out, b'Z', if in_transaction { b"T" } else { b"I" });
                    }
                    b'P' => {
                        let name = f.str()?;
                        let sql = f.str()?;
                        let n = f.i16()?.max(0) as usize;
                        let mut types = Vec::with_capacity(n);
                        for _ in 0..n {
                            types.push(f.i32()? as u32);
                        }
                        let params = crate::parse::parse(&sql).map(|(_, n)| n)?;
                        self.statements.insert(name, Statement { sql, types, params });
                        message(&mut out, b'1', &[]);
                    }
                    b'B' => {
                        let portal = f.str()?;
                        let name = f.str()?;
                        let n = f.i16()?.max(0) as usize;
                        let mut pformats = Vec::with_capacity(n);
                        for _ in 0..n {
                            pformats.push(f.i16()?);
                        }
                        let count = f.i16()?.max(0) as usize;
                        let st = self.statements.get(&name).ok_or_else(|| format!("no prepared statement {name:?}"))?;
                        let mut params = Vec::with_capacity(count);
                        for i in 0..count {
                            let len = f.i32()?;
                            if len < 0 {
                                params.push(Value::Null);
                                continue;
                            }
                            let bytes = f.bytes(len as usize)?;
                            params.push(if format_of(&pformats, i) == 1 {
                                binary_param(bytes, st.types.get(i).copied().unwrap_or(0))
                            } else {
                                Value::Text(String::from_utf8_lossy(bytes).into_owned())
                            });
                        }
                        let n = f.i16()?.max(0) as usize;
                        let mut formats = Vec::with_capacity(n);
                        for _ in 0..n {
                            formats.push(f.i16()?);
                        }
                        let sql = st.sql.clone();
                        let (result, open) = if sql.trim().is_empty() {
                            (Ok(Vec::new()), in_transaction)
                        } else {
                            self.query(&sql, params)
                        };
                        in_transaction = open;
                        if let Err(e) = &result {
                            return Err(e.clone());
                        }
                        self.portals.insert(portal, Portal { result, formats });
                        message(&mut out, b'2', &[]);
                    }
                    b'D' => {
                        let what = f.bytes(1)?[0];
                        let name = f.str()?;
                        if what == b'S' {
                            let st =
                                self.statements.get(&name).ok_or_else(|| format!("no prepared statement {name:?}"))?;
                            let mut body = Vec::new();
                            body.extend_from_slice(&(st.params as i16).to_be_bytes());
                            for i in 0..st.params {
                                put_i32(&mut body, st.types.get(i).copied().unwrap_or(0) as i32);
                            }
                            message(&mut out, b't', &body);
                            message(&mut out, b'n', &[]);
                        } else {
                            let p = self.portals.get(&name).ok_or_else(|| format!("no portal {name:?}"))?;
                            match p.result.as_ref().ok().and_then(|r| r.last()) {
                                Some(rows) if !rows.columns.is_empty() => row_description(&mut out, rows, &p.formats),
                                _ => message(&mut out, b'n', &[]),
                            }
                        }
                    }
                    b'E' => {
                        let name = f.str()?;
                        let p = self.portals.get(&name).ok_or_else(|| format!("no portal {name:?}"))?;
                        match p.result.as_ref().ok().and_then(|r| r.last()) {
                            Some(rows) => {
                                data_rows(&mut out, rows, &p.formats);
                                complete(&mut out, rows);
                            }
                            None => message(&mut out, b'I', &[]),
                        }
                    }
                    b'C' => {
                        let what = f.bytes(1)?[0];
                        let name = f.str()?;
                        if what == b'S' {
                            self.statements.remove(&name);
                        } else {
                            self.portals.remove(&name);
                        }
                        message(&mut out, b'3', &[]);
                    }
                    b'H' => {}
                    b'S' => {
                        self.portals.retain(|k, _| !k.is_empty());
                        message(&mut out, b'Z', if in_transaction { b"T" } else { b"I" });
                    }
                    b'X' => return Err(String::new()),
                    other => return Err(format!("unsupported message {:?}", other as char)),
                }
                Ok(())
            })();
            match r {
                Ok(()) => {
                    if kind == b'S' {
                        skipping = false;
                    }
                }
                Err(e) if e.is_empty() => return Ok(()),
                Err(e) => {
                    error(&mut out, &e);
                    if kind == b'Q' {
                        message(&mut out, b'Z', if in_transaction { b"T" } else { b"I" });
                    } else {
                        skipping = true;
                    }
                }
            }
            if !out.is_empty() {
                writer.write_all(&out).map_err(io)?;
            }
        }
    }
}
