//! The Model Context Protocol server over standard input and output (one JSON message per line). Tools: `list_tables`, `query`, `read_rows`, `insert_row`. Tool failures come back as results with `isError` set, as the protocol asks.
//!
//! The stdio server records the client and each tool call with `extras_mcp::activity`, which the Scade desktop app shows.

use crate::json;
use crate::studio::Studio;
use extras_mcp::activity::Activity;
use serde_json::{Value as Json, json};
use std::io::{BufRead, Write};

fn tools() -> Json {
    json!([
        { "name": "list_tables", "description": "Tables of the project with columns and row counts", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "query", "description": "Run SQL (one or more statements) and return every result", "inputSchema": { "type": "object", "properties": { "sql": { "type": "string" } }, "required": ["sql"] } },
        { "name": "read_rows", "description": "Rows of a table", "inputSchema": { "type": "object", "properties": { "table": { "type": "string" }, "limit": { "type": "integer" }, "offset": { "type": "integer" } }, "required": ["table"] } },
        { "name": "insert_row", "description": "Insert one row given as an object", "inputSchema": { "type": "object", "properties": { "table": { "type": "string" }, "values": { "type": "object" } }, "required": ["table", "values"] } }
    ])
}

fn call(studio: &mut Studio, name: &str, args: &Json) -> Result<Json, String> {
    let text = |key: &str| args.get(key).and_then(|v| v.as_str()).ok_or_else(|| format!("{key} is required"));
    match name {
        "list_tables" => Ok(Json::Array(studio.tables().into_iter().map(|t| json!({ "name": t.name, "rows": t.rows, "columns": t.columns.iter().map(|c| json!({ "name": c.name, "type": c.type_name, "primary": c.primary })).collect::<Vec<_>>() })).collect())),
        "query" => Ok(Json::Array(studio.run(text("sql")?)?.iter().map(json::result).collect())),
        "read_rows" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(100).min(1000) as usize;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            Ok(json::objects(&studio.page(text("table")?, offset, limit)?))
        }
        "insert_row" => {
            let values: Vec<_> = args.get("values").and_then(|v| v.as_object()).ok_or("values must be an object")?.iter().map(|(k, v)| (k.clone(), json::value(v))).collect();
            Ok(json::objects(&studio.insert(text("table")?, &values)?))
        }
        other => Err(format!("unknown tool {other}")),
    }
}

pub fn handle(studio: &mut Studio, message: &Json) -> Option<Json> {
    let id = message.get("id")?.clone();
    let method = message.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let result = match method {
        "initialize" => Ok(
            json!({ "protocolVersion": "2024-11-05", "capabilities": { "tools": {} }, "serverInfo": { "name": "rustclad", "version": "0.1.0" } }),
        ),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => {
            let params = message.get("params").cloned().unwrap_or(Json::Null);
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            Ok(match call(studio, name, &args) {
                Ok(v) => json!({ "content": [{ "type": "text", "text": v.to_string() }] }),
                Err(e) => json!({ "isError": true, "content": [{ "type": "text", "text": e }] }),
            })
        }
        "ping" => Ok(json!({})),
        _ => Err(json!({ "code": -32601, "message": "method not found" })),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
    })
}

pub fn serve(mut studio: Studio) -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    let mut activity = Activity::open("rustclad", "0.1.0");
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Json>(&line) else { continue };
        let started = std::time::Instant::now();
        if let Some(reply) = handle(&mut studio, &message) {
            if let Some(activity) = &mut activity {
                let params = message.get("params").cloned().unwrap_or(Json::Null);
                match message.get("method").and_then(|m| m.as_str()) {
                    Some("initialize") => activity.agent(&params["clientInfo"]),
                    Some("tools/call") => {
                        let tool = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                        let failed = reply.get("result").and_then(|r| r.get("isError")).is_some();
                        activity.call(
                            tool,
                            &params.get("arguments").map(|a| a.to_string()).unwrap_or_default(),
                            !failed,
                            started.elapsed(),
                        );
                    }
                    _ => {}
                }
            }
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}
