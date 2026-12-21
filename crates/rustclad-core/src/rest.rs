//! The automatic REST API, shaped like PostgREST. Routes: `GET /rest/v1` (tables), `GET|POST|PATCH|DELETE /rest/v1/{table}` with `?column=eq.value` filters, `POST /sql` with `{"query": ...}`, `GET /health`. `limit` is capped at 10000 and request bodies at 16 MiB. A key in the `apikey` header or `Authorization: Bearer` is required when one is set. On a non-loopback address without `RUSTCLAD_KEY`, `serve` makes up a key and prints it, so a public server is never open. The server handles one connection at a time because a Rustclad database is not shared between threads.

use crate::json;
use crate::studio::Studio;
use rustclad::Value;
use serde_json::{Value as Json, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub key: Option<String>,
    pub body: Vec<u8>,
}

pub struct Response {
    pub status: u16,
    pub body: Json,
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_target(target: &str) -> (String, Vec<(String, String)>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let pairs = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect();
    (decode(path), pairs)
}

fn filter(query: &[(String, String)]) -> Option<(String, Value)> {
    query.iter().find_map(|(k, v)| {
        let rest = v.strip_prefix("eq.")?;
        let value = rest.parse::<i64>().map(Value::Int).unwrap_or_else(|_| Value::Text(rest.to_string()));
        Some((k.clone(), value))
    })
}

fn number(query: &[(String, String)], name: &str, default: usize) -> usize {
    query.iter().find(|(k, _)| k == name).and_then(|(_, v)| v.parse().ok()).unwrap_or(default)
}

fn object(body: &[u8]) -> Result<Vec<(String, Value)>, String> {
    match serde_json::from_slice::<Json>(body) {
        Ok(Json::Object(m)) => Ok(m.iter().map(|(k, v)| (k.clone(), json::value(v))).collect()),
        _ => Err("the body must be a JSON object".into()),
    }
}

fn fail(status: u16, message: impl Into<String>) -> Response {
    Response { status, body: json!({ "error": message.into() }) }
}

pub fn handle(studio: &mut Studio, key: Option<&str>, req: &Request) -> Response {
    if let Some(expected) = key
        && req.key.as_deref() != Some(expected)
    {
        return fail(401, "missing or wrong api key");
    }
    let parts: Vec<&str> = req.path.trim_matches('/').split('/').collect();
    match (req.method.as_str(), parts.as_slice()) {
        ("GET", ["rest", "v1"]) => {
            let tables: Vec<Json> = studio.tables().into_iter().map(|t| json!({ "name": t.name, "rows": t.rows, "columns": t.columns.iter().map(|c| json!({ "name": c.name, "type": c.type_name, "not_null": c.not_null, "primary": c.primary })).collect::<Vec<_>>() })).collect();
            Response { status: 200, body: Json::Array(tables) }
        }
        ("GET", ["rest", "v1", table]) => {
            let f = filter(&req.query);
            let f = f.as_ref().map(|(c, v)| (c.as_str(), v.clone()));
            match studio.select(table, f, number(&req.query, "offset", 0), number(&req.query, "limit", 100).min(10_000))
            {
                Ok(r) => Response { status: 200, body: json::objects(&r) },
                Err(e) => fail(400, e),
            }
        }
        ("POST", ["rest", "v1", table]) => match object(&req.body).and_then(|v| studio.insert(table, &v)) {
            Ok(r) => Response { status: 201, body: json::objects(&r) },
            Err(e) => fail(400, e),
        },
        ("PATCH", ["rest", "v1", table]) => {
            let Some((column, key)) = filter(&req.query) else {
                return fail(400, "a filter such as ?id=eq.1 is required");
            };
            match object(&req.body).and_then(|v| studio.update(table, &column, key, &v)) {
                Ok(n) => Response { status: 200, body: json!({ "affected": n }) },
                Err(e) => fail(400, e),
            }
        }
        ("DELETE", ["rest", "v1", table]) => {
            let Some((column, key)) = filter(&req.query) else {
                return fail(400, "a filter such as ?id=eq.1 is required");
            };
            match studio.delete(table, &column, key) {
                Ok(n) => Response { status: 200, body: json!({ "affected": n }) },
                Err(e) => fail(400, e),
            }
        }
        ("POST", ["sql"]) => {
            let query = serde_json::from_slice::<Json>(&req.body)
                .ok()
                .and_then(|j| j.get("query").and_then(|q| q.as_str().map(String::from)));
            match query {
                Some(q) => match studio.run(&q) {
                    Ok(results) => {
                        Response { status: 200, body: Json::Array(results.iter().map(json::result).collect()) }
                    }
                    Err(e) => fail(400, e),
                },
                None => fail(400, "the body must be {\"query\": \"...\"}"),
            }
        }
        ("GET", ["health"]) => Response { status: 200, body: json!({ "ok": true }) },
        _ => fail(404, "no such route"),
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    }
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let method = it.next()?.to_string();
    let (path, query) = parse_target(it.next()?);
    let mut length = 0usize;
    let mut key = None;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().ok()?,
            "apikey" => key = Some(value.to_string()),
            "authorization" => key = key.or_else(|| value.strip_prefix("Bearer ").map(String::from)),
            _ => {}
        }
    }
    if length > 16 << 20 {
        return None;
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request { method, path, query, key, body })
}

pub fn random_key() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    (0..4)
        .map(|i| {
            let mut h = RandomState::new().build_hasher();
            h.write_u64(i);
            format!("{:016x}", h.finish())
        })
        .collect()
}

pub fn is_local(addr: &str) -> bool {
    addr.starts_with("127.") || addr.starts_with("localhost") || addr.starts_with("[::1]")
}

pub fn serve(mut studio: Studio, addr: &str, key: Option<String>) -> Result<(), String> {
    let key = match key {
        None if !is_local(addr) => {
            let generated = random_key();
            eprintln!("RUSTCLAD_KEY was not set for a public address; this run uses the api key {generated}");
            Some(generated)
        }
        other => other,
    };
    let listener = TcpListener::bind(addr).map_err(|e| format!("{addr}: {e}"))?;
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let response = match read_request(&stream) {
            Some(req) => handle(&mut studio, key.as_deref(), &req),
            None => fail(400, "bad request"),
        };
        let body = response.body.to_string();
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.status,
            reason(response.status),
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
    }
    Ok(())
}
