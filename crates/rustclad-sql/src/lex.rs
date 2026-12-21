//! SQL tokens. Identifiers quote with `"x"` (standard, PostgreSQL), `` `x` `` (MariaDB) or `[x]` (SQLite);
//! parameters are `?`, `?N`, `$N` or `:name`.

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    /// A bare word: keyword or identifier, as written.
    Word(String),
    Quoted(String),
    Str(String),
    Int(i64),
    Real(f64),
    Blob(Vec<u8>),
    /// A parameter: its 1-based number, or 0 for the next one.
    Param(usize),
    Named(String),
    Sym(&'static str),
}

const SYMBOLS: [&str; 24] = [
    "::", "<>", "!=", "<=", ">=", "==", "||", "->>", "->", "<<", ">>", "(", ")", ",", ";", ".", "+", "-", "*", "/",
    "%", "=", "<", ">",
];

/// The tokens of `sql` and the byte span of each.
pub fn tokenize(sql: &str) -> Result<(Vec<Token>, Vec<(usize, usize)>), String> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let (c, start, before) = (b[i], i, out.len());
        if c.is_ascii_whitespace() {
            i += 1;
        } else if sql[i..].starts_with("--") || (c == b'#' && !sql[i..].starts_with("#>")) {
            i = sql[i..].find('\n').map_or(b.len(), |n| i + n + 1);
        } else if sql[i..].starts_with("/*") {
            i = sql[i + 2..].find("*/").map(|n| i + n + 4).ok_or("unterminated comment")?;
        } else if c == b'\'' || ((c == b'e' || c == b'E') && b.get(i + 1) == Some(&b'\'')) {
            let backslash = c != b'\'';
            if backslash {
                i += 1;
            }
            let (s, next) = quoted(sql, i, b'\'', backslash)?;
            out.push(Token::Str(s));
            i = next;
        } else if (c == b'x' || c == b'X') && b.get(i + 1) == Some(&b'\'') {
            let (s, next) = quoted(sql, i + 1, b'\'', false)?;
            if s.len() % 2 != 0 || !s.bytes().all(|h| h.is_ascii_hexdigit()) {
                return Err("malformed blob literal".into());
            }
            out.push(Token::Blob(
                (0..s.len()).step_by(2).map(|k| u8::from_str_radix(&s[k..k + 2], 16).expect("hex")).collect(),
            ));
            i = next;
        } else if c == b'"' || c == b'`' {
            let (s, next) = quoted(sql, i, c, false)?;
            out.push(Token::Quoted(s));
            i = next;
        } else if c == b'[' {
            let end = sql[i..].find(']').ok_or("unterminated identifier")?;
            out.push(Token::Quoted(sql[i + 1..i + end].to_string()));
            i += end + 1;
        } else if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            if c == b'0' && matches!(b.get(i + 1), Some(b'x' | b'X')) {
                i += 2;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let v = u64::from_str_radix(&sql[start + 2..i], 16).map_err(|_| "malformed hex number")?;
                out.push(Token::Int(v as i64));
                spans.push((start, i));
                continue;
            }
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let mut j = i + 1;
                if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                    j += 1;
                }
                if j < b.len() && b[j].is_ascii_digit() {
                    i = j;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            let text = &sql[start..i];
            out.push(match text.parse::<i64>() {
                Ok(v) => Token::Int(v),
                Err(_) => Token::Real(text.parse().map_err(|_| format!("malformed number {text}"))?),
            });
        } else if c == b'?' || c == b'$' {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if c == b'$' && start == i {
                return Err("expected a number after $".into());
            }
            out.push(Token::Param(if start == i {
                0
            } else {
                sql[start..i].parse().map_err(|_| "parameter number too large")?
            }));
        } else if c == b':' && b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == b'_') {
            let start = i + 1;
            i = start;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Token::Named(sql[start..i].to_string()));
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            out.push(Token::Word(sql[start..i].to_string()));
        } else if let Some(s) = SYMBOLS.iter().find(|s| sql[i..].starts_with(**s)) {
            out.push(Token::Sym(s));
            i += s.len();
        } else {
            return Err(format!("unexpected character {:?}", sql[i..].chars().next().unwrap_or(' ')));
        }
        if out.len() > before {
            spans.push((start, i));
        }
    }
    Ok((out, spans))
}

/// A quoted run starting at `b[start] == q`, with doubled quotes (and backslash escapes when asked) unescaped.
fn quoted(sql: &str, start: usize, q: u8, backslash: bool) -> Result<(String, usize), String> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = start + 1;
    loop {
        let c = *b.get(i).ok_or("unterminated quoted text")?;
        if c == q {
            if b.get(i + 1) == Some(&q) {
                out.push(q);
                i += 2;
                continue;
            }
            return Ok((String::from_utf8(out).map_err(|_| "invalid UTF-8")?, i + 1));
        }
        if backslash && c == b'\\' {
            let e = *b.get(i + 1).ok_or("unterminated quoted text")?;
            out.push(match e {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'0' => 0,
                other => other,
            });
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
}
