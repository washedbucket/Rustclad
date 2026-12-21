//! The MySQL and MariaDB wire protocol, beside the PostgreSQL one. `serve_both` in `server.rs` starts it when `--mysql` is given; both share the one database thread, so transactions of one protocol hold the others back.
//!
//! - Handshake: protocol version 10, announcing `8.0.36-rustclad` and `mysql_native_password`. The reply is read and accepted without checking: there is no authentication, so the listener is loopback only.
//! - Commands: query, ping, select database (ignored) and quit. Prepared statements and any other command get an error.
//! - Client housekeeping is answered here: `SET`, `USE`, `SELECT @@name`, `SHOW DATABASES`, `SELECT DATABASE()`. `SHOW TABLES` reads `sqlite_master`, `START TRANSACTION` becomes `BEGIN`.
//! - Results are sent as text. A column's type comes from its first value that is not NULL. Packets of 16 MiB or more are not supported.
//! - Only the last result of a multi-statement query is returned.

use crate::Rows;
use crate::server::Request;
use crate::value::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{Sender, channel};

const CAPABILITIES: u32 = 0x0001 | 0x0004 | 0x0008 | 0x0200 | 0x2000 | 0x8000 | 0x0008_0000;
const STATUS_AUTOCOMMIT: u16 = 0x0002;
const STATUS_IN_TRANSACTION: u16 = 0x0001;

fn lenenc(out: &mut Vec<u8>, n: u64) {
    match n {
        0..=250 => out.push(n as u8),
        251..=0xffff => {
            out.push(0xfc);
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        0x1_0000..=0xff_ffff => {
            out.push(0xfd);
            out.extend_from_slice(&(n as u32).to_le_bytes()[..3]);
        }
        _ => {
            out.push(0xfe);
            out.extend_from_slice(&n.to_le_bytes());
        }
    }
}

fn lenenc_str(out: &mut Vec<u8>, bytes: &[u8]) {
    lenenc(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Wire {
    stream: TcpStream,
    seq: u8,
}

impl Wire {
    fn read(&mut self) -> std::io::Result<Vec<u8>> {
        let mut head = [0u8; 4];
        self.stream.read_exact(&mut head)?;
        let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
        if len == 0xff_ffff {
            return Err(std::io::Error::other("packets of 16 MiB or more are not supported"));
        }
        self.seq = head[3].wrapping_add(1);
        let mut payload = vec![0u8; len];
        self.stream.read_exact(&mut payload)?;
        Ok(payload)
    }

    fn write(&mut self, out: &mut Vec<u8>, payload: &[u8]) -> std::io::Result<()> {
        if payload.len() >= 0xff_ffff {
            return Err(std::io::Error::other("a result row is too large for one packet"));
        }
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes()[..3]);
        out.push(self.seq);
        self.seq = self.seq.wrapping_add(1);
        out.extend_from_slice(payload);
        Ok(())
    }

    fn flush(&mut self, out: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(out)
    }
}

fn ok(affected: u64, status: u16) -> Vec<u8> {
    let mut p = vec![0x00];
    lenenc(&mut p, affected);
    lenenc(&mut p, 0);
    p.extend_from_slice(&status.to_le_bytes());
    p.extend_from_slice(&0u16.to_le_bytes());
    p
}

fn eof(status: u16) -> Vec<u8> {
    let mut p = vec![0xfe, 0, 0];
    p.extend_from_slice(&status.to_le_bytes());
    p
}

fn error_code(message: &str) -> (u16, &'static str) {
    let m = message.to_ascii_lowercase();
    if m.contains("unique constraint") {
        (1062, "23000")
    } else if m.contains("foreign key") {
        (1452, "23000")
    } else if m.contains("not null constraint") {
        (1048, "23000")
    } else if m.contains("no such table") {
        (1146, "42S02")
    } else if m.contains("no such column") {
        (1054, "42S22")
    } else if m.contains("already exists") {
        (1050, "42S01")
    } else if m.contains("expected") || m.contains("unexpected") || m.contains("unknown statement") {
        (1064, "42000")
    } else {
        (1105, "HY000")
    }
}

fn error(message: &str) -> Vec<u8> {
    let (code, state) = error_code(message);
    let mut p = vec![0xff];
    p.extend_from_slice(&code.to_le_bytes());
    p.push(b'#');
    p.extend_from_slice(state.as_bytes());
    p.extend_from_slice(message.as_bytes());
    p
}

fn column(name: &str, kind: u8, flags: u16) -> Vec<u8> {
    let mut p = Vec::new();
    for s in ["def", "", "", "", name, ""] {
        lenenc_str(&mut p, s.as_bytes());
    }
    p.push(0x0c);
    p.extend_from_slice(&33u16.to_le_bytes());
    p.extend_from_slice(&0xffffu32.to_le_bytes());
    p.push(kind);
    p.extend_from_slice(&flags.to_le_bytes());
    p.push(0);
    p.extend_from_slice(&[0, 0]);
    p
}

fn kind_of(rows: &Rows, col: usize) -> (u8, u16) {
    match rows.rows.iter().map(|r| &r[col]).find(|v| !v.is_null()) {
        Some(Value::Int(_)) => (0x08, 0),
        Some(Value::Real(_)) => (0x05, 0),
        Some(Value::Blob(_)) => (0xfc, 0x80),
        _ => (0xfd, 0),
    }
}

fn result_set(wire: &mut Wire, out: &mut Vec<u8>, rows: &Rows, status: u16) -> std::io::Result<()> {
    let mut count = Vec::new();
    lenenc(&mut count, rows.columns.len() as u64);
    wire.write(out, &count)?;
    for (i, name) in rows.columns.iter().enumerate() {
        let (kind, flags) = kind_of(rows, i);
        wire.write(out, &column(name, kind, flags))?;
    }
    wire.write(out, &eof(status))?;
    for row in &rows.rows {
        let mut p = Vec::new();
        for v in row {
            match v {
                Value::Null => p.push(0xfb),
                Value::Blob(b) => lenenc_str(&mut p, b),
                other => lenenc_str(&mut p, other.as_text().as_bytes()),
            }
        }
        wire.write(out, &p)?;
    }
    wire.write(out, &eof(status))
}

fn single(name: &str, value: &str) -> Rows {
    Rows {
        columns: vec![name.into()],
        rows: vec![vec![Value::Text(value.into())]],
        affected: 0,
        tag: "SELECT 1".into(),
    }
}

fn variable(sql: &str) -> Option<Rows> {
    let rest = sql.strip_prefix("select ")?;
    let first = rest.split(|c: char| c == ',' || c.is_whitespace()).next()?;
    let name = first.strip_prefix("@@")?;
    let name = name.trim_start_matches("session.").trim_start_matches("global.");
    let value = match name {
        "version_comment" => "Rustclad",
        "version" => "8.0.36-rustclad",
        "max_allowed_packet" => "16777216",
        "autocommit" | "auto_increment_increment" => "1",
        "sql_mode" => "",
        "lower_case_table_names" => "0",
        "character_set_client" | "character_set_results" | "character_set_connection" => "utf8mb4",
        "time_zone" | "system_time_zone" => "UTC",
        _ => "",
    };
    Some(single(&format!("@@{name}"), value))
}

pub(crate) fn run(stream: TcpStream, conn: u64, tx: Sender<Request>) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut wire = Wire { stream, seq: 0 };
    let mut hello = vec![10];
    hello.extend_from_slice(b"8.0.36-rustclad\0");
    hello.extend_from_slice(&(conn as u32).to_le_bytes());
    hello.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0]);
    hello.extend_from_slice(&(CAPABILITIES as u16).to_le_bytes());
    hello.push(33);
    hello.extend_from_slice(&STATUS_AUTOCOMMIT.to_le_bytes());
    hello.extend_from_slice(&((CAPABILITIES >> 16) as u16).to_le_bytes());
    hello.push(21);
    hello.extend_from_slice(&[0; 10]);
    hello.extend_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0]);
    hello.extend_from_slice(b"mysql_native_password\0");
    let mut out = Vec::new();
    wire.write(&mut out, &hello)?;
    wire.flush(&out)?;
    wire.read()?;
    let mut out = Vec::new();
    wire.write(&mut out, &ok(0, STATUS_AUTOCOMMIT))?;
    wire.flush(&out)?;
    let mut in_transaction = false;
    loop {
        wire.seq = 0;
        let packet = match wire.read() {
            Ok(p) => p,
            Err(_) => return Ok(()),
        };
        wire.seq = 1;
        let status = STATUS_AUTOCOMMIT | if in_transaction { STATUS_IN_TRANSACTION } else { 0 };
        let mut out = Vec::new();
        match packet.first() {
            None | Some(0x01) => return Ok(()),
            Some(0x02 | 0x0e) => wire.write(&mut out, &ok(0, status))?,
            Some(0x03) => {
                let sql = String::from_utf8_lossy(&packet[1..]).into_owned();
                let trimmed = sql.trim().trim_end_matches(';').trim();
                let lower = trimmed.to_ascii_lowercase();
                if lower.starts_with("set ") || lower.starts_with("use ") {
                    wire.write(&mut out, &ok(0, status))?;
                } else if let Some(r) = variable(&lower) {
                    result_set(&mut wire, &mut out, &r, status)?;
                } else if lower == "show databases" || lower == "select database()" {
                    let r = single(if lower == "select database()" { "database()" } else { "Database" }, "rustclad");
                    result_set(&mut wire, &mut out, &r, status)?;
                } else {
                    let forwarded = match lower.as_str() {
                        "start transaction" => "BEGIN".to_string(),
                        "show tables" => {
                            "SELECT name AS Tables FROM sqlite_master WHERE type = 'table' ORDER BY name".to_string()
                        }
                        _ => sql.clone(),
                    };
                    let (reply, answer) = channel();
                    if tx.send(Request::Run { conn, sql: forwarded, params: Vec::new(), reply }).is_err() {
                        return Ok(());
                    }
                    match answer.recv() {
                        Ok((Ok(mut results), open)) => {
                            in_transaction = open;
                            let status = STATUS_AUTOCOMMIT | if open { STATUS_IN_TRANSACTION } else { 0 };
                            match results.pop() {
                                Some(r) if !r.columns.is_empty() => result_set(&mut wire, &mut out, &r, status)?,
                                Some(r) => wire.write(&mut out, &ok(r.affected, status))?,
                                None => wire.write(&mut out, &ok(0, status))?,
                            }
                        }
                        Ok((Err(e), open)) => {
                            in_transaction = open;
                            wire.write(&mut out, &error(&e))?;
                        }
                        Err(_) => return Ok(()),
                    }
                }
            }
            Some(other) => wire.write(&mut out, &error(&format!("command {other} is not supported")))?,
        }
        wire.flush(&out)?;
    }
}
