//! Converts between Rustclad values and JSON. Blobs become hex strings; booleans become 0 or 1; arrays and objects are stored as their JSON text. `objects` turns a result into an array of row objects, `result` adds the columns, affected count and tag.

use rustclad::{Rows, Value};
use serde_json::{Map, Value as Json, json};

pub fn cell(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Int(i) => json!(i),
        Value::Real(f) => json!(f),
        Value::Text(s) => json!(s),
        Value::Blob(b) => json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
    }
}

pub fn value(j: &Json) -> Value {
    match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Int(*b as i64),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Real(n.as_f64().unwrap_or(0.0)),
        },
        Json::String(s) => Value::Text(s.clone()),
        other => Value::Text(other.to_string()),
    }
}

pub fn objects(r: &Rows) -> Json {
    Json::Array(
        r.rows
            .iter()
            .map(|row| {
                let mut m = Map::new();
                for (name, v) in r.columns.iter().zip(row) {
                    m.insert(name.clone(), cell(v));
                }
                Json::Object(m)
            })
            .collect(),
    )
}

pub fn result(r: &Rows) -> Json {
    json!({ "columns": r.columns, "rows": objects(r), "affected": r.affected, "tag": r.tag })
}
