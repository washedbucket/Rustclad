//! Values, their ordering and arithmetic, and two encodings: records (rows on disk) and keys (bytes whose `memcmp`
//! order is the SQL order, so B+trees compare plain bytes).

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Real(r) => write!(f, "{}", real_text(*r)),
            Value::Text(s) => f.write_str(s),
            Value::Blob(b) => {
                f.write_str("\\x")?;
                b.iter().try_for_each(|x| write!(f, "{x:02x}"))
            }
        }
    }
}

/// A real as text, always with a decimal point or exponent so it reads back as a real.
pub fn real_text(r: f64) -> String {
    let s = format!("{r}");
    if s.contains(['.', 'e', 'E', 'i', 'N']) { s } else { format!("{s}.0") }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The SQL truth of a value: `None` for NULL.
    pub fn truth(&self) -> Option<bool> {
        match self {
            Value::Null => None,
            Value::Int(i) => Some(*i != 0),
            Value::Real(r) => Some(*r != 0.0),
            Value::Text(s) => Some(match s.trim().to_ascii_lowercase().as_str() {
                "t" | "true" | "yes" | "on" => true,
                "f" | "false" | "no" | "off" => false,
                t => t.parse::<f64>().is_ok_and(|v| v != 0.0),
            }),
            Value::Blob(b) => Some(!b.is_empty()),
        }
    }

    /// The value as a number, when it is one or is text that reads as one.
    pub fn number(&self) -> Option<Value> {
        match self {
            Value::Int(_) | Value::Real(_) => Some(self.clone()),
            Value::Text(s) => parse_number(s.trim()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.number()? {
            Value::Int(i) => Some(i as f64),
            Value::Real(r) => Some(r),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.number()? {
            Value::Int(i) => Some(i),
            Value::Real(r) if r.fract() == 0.0 && r.abs() < 9.2e18 => Some(r as i64),
            _ => None,
        }
    }

    pub fn as_text(&self) -> String {
        self.to_string()
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Int(_) => "integer",
            Value::Real(_) => "real",
            Value::Text(_) => "text",
            Value::Blob(_) => "blob",
        }
    }

    /// Total order: NULL, then numbers (by value), then text, then blobs.
    pub fn order(&self, other: &Value) -> Ordering {
        fn rank(v: &Value) -> u8 {
            match v {
                Value::Null => 0,
                Value::Int(_) | Value::Real(_) => 1,
                Value::Text(_) => 2,
                Value::Blob(_) => 3,
            }
        }
        match (self, other) {
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Int(a), Value::Real(b)) => cmp_int_real(*a, *b),
            (Value::Real(a), Value::Int(b)) => cmp_int_real(*b, *a).reverse(),
            (Value::Real(a), Value::Real(b)) => a.total_cmp(b),
            (Value::Text(a), Value::Text(b)) => a.cmp(b),
            (Value::Blob(a), Value::Blob(b)) => a.cmp(b),
            _ => rank(self).cmp(&rank(other)),
        }
    }

    /// SQL comparison: NULL when either side is NULL; text that reads as a number compares as one against numbers.
    pub fn compare(&self, other: &Value) -> Option<Ordering> {
        if self.is_null() || other.is_null() {
            return None;
        }
        let numeric = |v: &Value| matches!(v, Value::Int(_) | Value::Real(_));
        match (self, other) {
            (Value::Text(_), o) if numeric(o) => self.number().map(|n| n.order(o)).or(Some(Ordering::Greater)),
            (s, Value::Text(_)) if numeric(s) => other.number().map(|n| s.order(&n)).or(Some(Ordering::Less)),
            _ => Some(self.order(other)),
        }
    }
}

fn cmp_int_real(a: i64, b: f64) -> Ordering {
    if b.is_nan() {
        return Ordering::Less;
    }
    if b >= 9.223_372_036_854_776e18 {
        return Ordering::Less;
    }
    if b < -9.223_372_036_854_776e18 {
        return Ordering::Greater;
    }
    let f = b.floor();
    match a.cmp(&(f as i64)) {
        Ordering::Equal if b > f => Ordering::Less,
        o => o,
    }
}

pub fn parse_number(s: &str) -> Option<Value> {
    if s.is_empty() {
        return None;
    }
    if let Ok(i) = s.parse::<i64>() {
        return Some(Value::Int(i));
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("inf") || lower.contains("nan") {
        return None;
    }
    s.parse::<f64>().ok().map(Value::Real)
}

/// Column affinity, from the declared type as SQLite derives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Affinity {
    Integer,
    Real,
    Text,
    Blob,
    Numeric,
}

impl Affinity {
    pub fn of(declared: &str) -> Affinity {
        let t = declared.to_ascii_uppercase();
        if t.contains("INT") || t.contains("SERIAL") {
            Affinity::Integer
        } else if t.contains("CHAR")
            || t.contains("CLOB")
            || t.contains("TEXT")
            || t.contains("UUID")
            || t.contains("JSON")
        {
            Affinity::Text
        } else if t.is_empty() || t.contains("BLOB") || t.contains("BYTEA") || t.contains("BINARY") {
            Affinity::Blob
        } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
            Affinity::Real
        } else {
            Affinity::Numeric
        }
    }

    /// Converts a value being stored into a column of this affinity, when it converts without loss.
    pub fn apply(self, v: Value) -> Value {
        match (self, v) {
            (Affinity::Text, Value::Int(i)) => Value::Text(i.to_string()),
            (Affinity::Text, Value::Real(r)) => Value::Text(real_text(r)),
            (Affinity::Integer | Affinity::Numeric, Value::Text(s)) => match s.trim().to_ascii_lowercase().as_str() {
                "true" => Value::Int(1),
                "false" => Value::Int(0),
                t => match parse_number(t) {
                    Some(Value::Real(r)) if r.fract() == 0.0 && r.abs() < 9.2e18 => Value::Int(r as i64),
                    Some(n) => n,
                    None => Value::Text(s),
                },
            },
            (Affinity::Integer | Affinity::Numeric, Value::Real(r)) if r.fract() == 0.0 && r.abs() < 9.2e18 => {
                Value::Int(r as i64)
            }
            (Affinity::Real, Value::Int(i)) => Value::Real(i as f64),
            (Affinity::Real, Value::Text(s)) => match parse_number(s.trim()) {
                Some(Value::Int(i)) => Value::Real(i as f64),
                Some(n) => n,
                None => Value::Text(s),
            },
            (_, v) => v,
        }
    }
}

/// Converts a value to a SQL type for `CAST` and `::`.
pub fn cast(v: Value, to: &str) -> Value {
    if v.is_null() {
        return v;
    }
    let t = to.to_ascii_uppercase();
    if t.contains("BOOL") {
        return v.truth().map_or(Value::Null, |b| Value::Int(b as i64));
    }
    match Affinity::of(&t) {
        Affinity::Integer => match &v {
            Value::Real(r) => Value::Int(*r as i64),
            Value::Blob(_) => Value::Int(0),
            _ => v
                .as_i64()
                .map(Value::Int)
                .or_else(|| v.as_f64().map(|f| Value::Int(f as i64)))
                .unwrap_or_else(|| Value::Int(leading_int(&v.as_text()))),
        },
        Affinity::Real => Value::Real(v.as_f64().unwrap_or(0.0)),
        Affinity::Text => match v {
            Value::Blob(b) => Value::Text(String::from_utf8_lossy(&b).into_owned()),
            v => Value::Text(v.as_text()),
        },
        Affinity::Blob if !t.is_empty() => match v {
            Value::Text(s) => Value::Blob(s.into_bytes()),
            v => Value::Blob(v.as_text().into_bytes()),
        },
        _ => v.number().unwrap_or(v),
    }
}

fn leading_int(s: &str) -> i64 {
    let s = s.trim();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
        .map_or(s.len(), |(i, _)| i);
    s[..end].parse().unwrap_or(0)
}

/// Records: one tag byte per value, then its payload.
pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn get_varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= ((byte & 0x7f) as u64) << shift;
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

pub fn encode_record(values: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in values {
        match v {
            Value::Null => out.push(0),
            Value::Int(i) => {
                out.push(1);
                put_varint(&mut out, ((*i << 1) ^ (*i >> 63)) as u64);
            }
            Value::Real(r) => {
                out.push(2);
                out.extend_from_slice(&r.to_le_bytes());
            }
            Value::Text(s) => {
                out.push(3);
                put_varint(&mut out, s.len() as u64);
                out.extend_from_slice(s.as_bytes());
            }
            Value::Blob(b) => {
                out.push(4);
                put_varint(&mut out, b.len() as u64);
                out.extend_from_slice(b);
            }
        }
    }
    out
}

pub fn decode_record(b: &[u8]) -> Result<Vec<Value>, String> {
    decode_columns(b, &[])
}

/// `decode_record`, leaving Null in the text and blob columns whose `keep` entry is false.
pub fn decode_columns(b: &[u8], keep: &[bool]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    decode_into(b, keep, &mut out)?;
    Ok(out)
}

/// `decode_columns` into a row the caller keeps.
pub fn decode_into(b: &[u8], keep: &[bool], out: &mut Vec<Value>) -> Result<(), String> {
    let bad = || "corrupt record".to_string();
    out.clear();
    let mut at = 0;
    while at < b.len() {
        let tag = b[at];
        at += 1;
        out.push(match tag {
            0 => Value::Null,
            1 => {
                let z = get_varint(b, &mut at).ok_or_else(bad)?;
                Value::Int((z >> 1) as i64 ^ -((z & 1) as i64))
            }
            2 => {
                let bytes = b.get(at..at + 8).ok_or_else(bad)?;
                at += 8;
                Value::Real(f64::from_le_bytes(bytes.try_into().expect("8 bytes")))
            }
            3 | 4 => {
                let n = get_varint(b, &mut at).ok_or_else(bad)? as usize;
                let bytes = b.get(at..at.checked_add(n).ok_or_else(bad)?).ok_or_else(bad)?;
                at += n;
                if keep.get(out.len()) == Some(&false) {
                    Value::Null
                } else if tag == 3 {
                    Value::Text(String::from_utf8_lossy(bytes).into_owned())
                } else {
                    Value::Blob(bytes.to_vec())
                }
            }
            _ => return Err(bad()),
        });
    }
    Ok(())
}

/// Keys: order-preserving bytes.
fn ordered_i64(i: i64) -> [u8; 8] {
    ((i as u64) ^ (1 << 63)).to_be_bytes()
}

fn ordered_f64(f: f64) -> [u8; 8] {
    let bits = f.to_bits();
    (if bits >> 63 == 1 { !bits } else { bits | (1 << 63) }).to_be_bytes()
}

/// Rowids as keys: 8 bytes, big-endian with the sign flipped.
pub fn rowid_key(id: i64) -> [u8; 8] {
    ordered_i64(id)
}

pub fn key_rowid(key: &[u8]) -> i64 {
    let tail: [u8; 8] = key[key.len() - 8..].try_into().expect("8 bytes");
    (u64::from_be_bytes(tail) ^ (1 << 63)) as i64
}

/// Appends `v` as key bytes. Numbers are their floor then their fraction, so integers and reals interleave in value
/// order; text and blobs escape zero bytes and end with `00 00`.
pub fn encode_key(out: &mut Vec<u8>, v: &Value) {
    let escaped = |out: &mut Vec<u8>, bytes: &[u8]| {
        for &b in bytes {
            out.push(b);
            if b == 0 {
                out.push(0xff);
            }
        }
        out.extend_from_slice(&[0, 0]);
    };
    match v {
        Value::Null => out.push(0x05),
        Value::Int(i) => {
            out.push(0x10);
            out.extend_from_slice(&ordered_i64(*i));
            out.extend_from_slice(&ordered_f64(0.0));
        }
        Value::Real(r) => {
            out.push(0x10);
            let f = r.floor();
            if f >= 9.223_372_036_854_776e18 {
                out.extend_from_slice(&ordered_i64(i64::MAX));
                out.extend_from_slice(&ordered_f64(*r));
            } else if f < -9.223_372_036_854_776e18 {
                out.extend_from_slice(&ordered_i64(i64::MIN));
                out.extend_from_slice(&ordered_f64(*r));
            } else {
                out.extend_from_slice(&ordered_i64(f as i64));
                out.extend_from_slice(&ordered_f64(r - f));
            }
        }
        Value::Text(s) => {
            out.push(0x20);
            escaped(out, s.as_bytes());
        }
        Value::Blob(b) => {
            out.push(0x30);
            escaped(out, b);
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::Text(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::Text(s)
    }
}

impl From<i64> for Value {
    fn from(i: i64) -> Value {
        Value::Int(i)
    }
}

impl From<f64> for Value {
    fn from(f: f64) -> Value {
        Value::Real(f)
    }
}

impl From<Vec<u8>> for Value {
    fn from(b: Vec<u8>) -> Value {
        Value::Blob(b)
    }
}
