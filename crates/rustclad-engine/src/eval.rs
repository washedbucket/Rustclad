//! Expressions: name lookup through nested scopes, three-valued logic, operators, and the built-in functions
//! (scalar and aggregate) of the three dialects.

use crate::db::Database;
use crate::parse::{Expr, Op};
use crate::value::{Value, cast, encode_key};
use std::cmp::Ordering;
use std::collections::HashSet;

/// A column in scope: the table (or alias) it comes from and its name. Hidden columns (the rowid, the right side
/// of a `USING` join) answer to their name but are left out of `*`.
#[derive(Clone, Debug)]
pub struct Col {
    pub table: String,
    pub name: String,
    pub hidden: bool,
}

/// The row an expression sees: its columns, the group it stands for (for aggregates), and the scope around it.
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub cols: &'a [Col],
    pub row: &'a [Value],
    pub group: Option<&'a [Vec<Value>]>,
    pub outer: Option<&'a Env<'a>>,
}

impl<'a> Env<'a> {
    pub const EMPTY: Env<'static> = Env { cols: &[], row: &[], group: None, outer: None };

    pub fn new(cols: &'a [Col], row: &'a [Value], outer: Option<&'a Env<'a>>) -> Env<'a> {
        Env { cols, row, group: None, outer }
    }

    /// The index of a column in this scope only.
    pub fn find(&self, table: Option<&str>, name: &str) -> Result<Option<usize>, String> {
        let (mut shown, mut hidden) = (None, None);
        for (i, c) in self.cols.iter().enumerate() {
            if c.name.eq_ignore_ascii_case(name) && table.is_none_or(|t| c.table.eq_ignore_ascii_case(t)) {
                if c.hidden {
                    hidden.get_or_insert(i);
                } else if shown.replace(i).is_some() {
                    return Err(format!("ambiguous column name: {name}"));
                }
            }
        }
        Ok(shown.or(hidden))
    }

    pub fn lookup(&self, table: Option<&str>, name: &str) -> Result<Option<Value>, String> {
        match self.find(table, name)? {
            Some(i) => Ok(Some(self.row.get(i).cloned().unwrap_or(Value::Null))),
            None => match self.outer {
                Some(o) => o.lookup(table, name),
                None => Ok(None),
            },
        }
    }
}

pub fn is_aggregate(name: &str, args: usize) -> bool {
    matches!(name, "count" | "sum" | "total" | "avg" | "group_concat" | "string_agg" | "bool_and" | "bool_or" | "every")
        || (matches!(name, "min" | "max") && args <= 1)
}

/// Whether `e` contains an aggregate call outside subqueries.
pub fn has_aggregate(e: &Expr) -> bool {
    let mut found = false;
    walk(e, &mut |x| found |= matches!(x, Expr::Func { name, args, .. } if is_aggregate(name, args.len())));
    found
}

/// Turns the column names of `e` that `cols` answers into positions; the rest still resolve by name.
pub fn bind(e: &mut Expr, cols: &[Col]) {
    match e {
        Expr::Column(table, name) => {
            if let Ok(Some(i)) = Env::new(cols, &[], None).find(table.as_deref(), name) {
                *e = Expr::Slot(i);
            }
        }
        Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) | Expr::Cast(x, _) | Expr::InSelect(x, _, _) => bind(x, cols),
        Expr::Binary(_, a, b) | Expr::Is(a, b, _) => {
            bind(a, cols);
            bind(b, cols);
        }
        Expr::Between(a, b, c, _) => {
            bind(a, cols);
            bind(b, cols);
            bind(c, cols);
        }
        Expr::InList(x, list, _) => {
            bind(x, cols);
            list.iter_mut().for_each(|i| bind(i, cols));
        }
        Expr::Like { expr, pattern, .. } => {
            bind(expr, cols);
            bind(pattern, cols);
        }
        Expr::Case { operand, whens, otherwise } => {
            operand.iter_mut().for_each(|o| bind(o, cols));
            for (w, t) in whens {
                bind(w, cols);
                bind(t, cols);
            }
            otherwise.iter_mut().for_each(|o| bind(o, cols));
        }
        Expr::Func { args, .. } => args.iter_mut().for_each(|a| bind(a, cols)),
        Expr::Lit(_) | Expr::Slot(_) | Expr::Param(_) | Expr::Exists(..) | Expr::Subquery(_) => {}
    }
}

/// Calls `f` on `e` and every expression inside it, not entering subqueries.
pub fn walk(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match e {
        Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) | Expr::Cast(x, _) | Expr::InSelect(x, _, _) => walk(x, f),
        Expr::Binary(_, a, b) | Expr::Is(a, b, _) => {
            walk(a, f);
            walk(b, f);
        }
        Expr::Between(a, b, c, _) => {
            walk(a, f);
            walk(b, f);
            walk(c, f);
        }
        Expr::InList(x, list, _) => {
            walk(x, f);
            list.iter().for_each(|i| walk(i, f));
        }
        Expr::Like { expr, pattern, .. } => {
            walk(expr, f);
            walk(pattern, f);
        }
        Expr::Case { operand, whens, otherwise } => {
            operand.iter().for_each(|o| walk(o, f));
            for (w, t) in whens {
                walk(w, f);
                walk(t, f);
            }
            otherwise.iter().for_each(|o| walk(o, f));
        }
        Expr::Func { args, .. } => args.iter().for_each(|a| walk(a, f)),
        Expr::Lit(_) | Expr::Column(..) | Expr::Slot(_) | Expr::Param(_) | Expr::Exists(..) | Expr::Subquery(_) => {}
    }
}

fn bool_value(b: Option<bool>) -> Value {
    b.map_or(Value::Null, |b| Value::Int(b as i64))
}

pub fn arith(op: Op, a: &Value, b: &Value) -> Value {
    if a.is_null() || b.is_null() {
        return Value::Null;
    }
    let (x, y) = (a.number().unwrap_or(Value::Int(0)), b.number().unwrap_or(Value::Int(0)));
    match (x, y) {
        (Value::Int(x), Value::Int(y)) => {
            let fallback = |f: fn(f64, f64) -> f64| Value::Real(f(x as f64, y as f64));
            match op {
                Op::Add => x.checked_add(y).map_or_else(|| fallback(|a, b| a + b), Value::Int),
                Op::Sub => x.checked_sub(y).map_or_else(|| fallback(|a, b| a - b), Value::Int),
                Op::Mul => x.checked_mul(y).map_or_else(|| fallback(|a, b| a * b), Value::Int),
                Op::Div if y == 0 => Value::Null,
                Op::Div => x.checked_div(y).map_or_else(|| fallback(|a, b| a / b), Value::Int),
                Op::Rem if y == 0 => Value::Null,
                _ => Value::Int(x.wrapping_rem(y)),
            }
        }
        (x, y) => {
            let (x, y) = (x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0));
            match op {
                Op::Add => Value::Real(x + y),
                Op::Sub => Value::Real(x - y),
                Op::Mul => Value::Real(x * y),
                Op::Div | Op::Rem if y == 0.0 => Value::Null,
                Op::Div => Value::Real(x / y),
                _ => Value::Real(x % y),
            }
        }
    }
}

/// SQL `LIKE` (`%`, `_`) or `GLOB` (`*`, `?`, `[...]`) matching.
pub fn pattern_match(text: &str, pattern: &str, insensitive: bool, glob: bool) -> bool {
    let fold = |c: char| if insensitive { c.to_lowercase().next().unwrap_or(c) } else { c };
    let t: Vec<char> = text.chars().map(fold).collect();
    let p: Vec<char> = pattern.chars().map(fold).collect();
    let (many, one) = if glob { ('*', '?') } else { ('%', '_') };
    // Matches one character at p[pi]; returns the pattern length used, or None.
    let single = |pi: usize, c: char| -> Option<usize> {
        if glob && p[pi] == '[' {
            let mut i = pi + 1;
            let negate = p.get(i) == Some(&'^');
            if negate {
                i += 1;
            }
            let mut hit = false;
            let mut first = true;
            while i < p.len() && (p[i] != ']' || first) {
                if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                    hit |= p[i] <= c && c <= p[i + 2];
                    i += 3;
                } else {
                    hit |= p[i] == c;
                    i += 1;
                }
                first = false;
            }
            return (i < p.len() && hit != negate).then_some(i + 1 - pi);
        }
        (p[pi] == one || p[pi] == c).then_some(1)
    };
    let (mut ti, mut pi, mut star): (usize, usize, Option<(usize, usize)>) = (0, 0, None);
    while ti < t.len() {
        if pi < p.len() && p[pi] == many {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some(n) = (pi < p.len()).then(|| single(pi, t[ti])).flatten() {
            ti += 1;
            pi += n;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == many {
        pi += 1;
    }
    pi == p.len()
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

fn now_utc() -> (String, String) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (y, m, d) = civil(secs.div_euclid(86400));
    let s = secs.rem_euclid(86400);
    (format!("{y:04}-{m:02}-{d:02}"), format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
}

/// A quick non-cryptographic random number for `random()` and UUIDs.
fn random_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut x = STATE.load(Ordering::Relaxed);
    if x == 0 {
        x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    STATE.store(x, Ordering::Relaxed);
    x
}

impl Database {
    pub fn truth(&mut self, e: &Expr, env: &Env, params: &[Value]) -> Result<Option<bool>, String> {
        Ok(self.eval(e, env, params)?.truth())
    }

    pub fn eval(&mut self, e: &Expr, env: &Env, params: &[Value]) -> Result<Value, String> {
        Ok(match e {
            Expr::Lit(v) => v.clone(),
            Expr::Slot(i) => env.row.get(*i).cloned().unwrap_or(Value::Null),
            Expr::Column(table, name) => match env.lookup(table.as_deref(), name)? {
                Some(v) => v,
                // PostgreSQL clients write string constants as "x" by mistake; SQLite reads them as text when no
                // column matches. We do the same.
                None if table.is_none() && name.contains(' ') => Value::Text(name.clone()),
                None => {
                    return Err(format!(
                        "no such column: {}{name}",
                        table.as_ref().map_or(String::new(), |t| format!("{t}."))
                    ));
                }
            },
            Expr::Param(i) => params.get(*i).cloned().ok_or_else(|| format!("no value for parameter {}", i + 1))?,
            Expr::Neg(x) => match self.eval(x, env, params)? {
                Value::Null => Value::Null,
                v => arith(Op::Sub, &Value::Int(0), &v),
            },
            Expr::Not(x) => bool_value(self.truth(x, env, params)?.map(|b| !b)),
            Expr::Binary(Op::And, a, b) => {
                let l = self.truth(a, env, params)?;
                if l == Some(false) {
                    return Ok(Value::Int(0));
                }
                match (l, self.truth(b, env, params)?) {
                    (_, Some(false)) => Value::Int(0),
                    (Some(true), Some(true)) => Value::Int(1),
                    _ => Value::Null,
                }
            }
            Expr::Binary(Op::Or, a, b) => {
                let l = self.truth(a, env, params)?;
                if l == Some(true) {
                    return Ok(Value::Int(1));
                }
                match (l, self.truth(b, env, params)?) {
                    (_, Some(true)) => Value::Int(1),
                    (Some(false), Some(false)) => Value::Int(0),
                    _ => Value::Null,
                }
            }
            Expr::Binary(op, a, b) => {
                let (a, b) = (self.eval(a, env, params)?, self.eval(b, env, params)?);
                match op {
                    Op::Concat => {
                        if a.is_null() || b.is_null() {
                            Value::Null
                        } else {
                            Value::Text(a.as_text() + &b.as_text())
                        }
                    }
                    Op::Eq => bool_value(a.compare(&b).map(|o| o == Ordering::Equal)),
                    Op::Ne => bool_value(a.compare(&b).map(|o| o != Ordering::Equal)),
                    Op::Lt => bool_value(a.compare(&b).map(|o| o == Ordering::Less)),
                    Op::Le => bool_value(a.compare(&b).map(|o| o != Ordering::Greater)),
                    Op::Gt => bool_value(a.compare(&b).map(|o| o == Ordering::Greater)),
                    Op::Ge => bool_value(a.compare(&b).map(|o| o != Ordering::Less)),
                    _ => arith(*op, &a, &b),
                }
            }
            Expr::IsNull(x, negated) => Value::Int((self.eval(x, env, params)?.is_null() != *negated) as i64),
            Expr::Is(a, b, negated) => {
                let (a, b) = (self.eval(a, env, params)?, self.eval(b, env, params)?);
                let same = match (a.is_null(), b.is_null()) {
                    (true, true) => true,
                    (false, false) => a.compare(&b) == Some(Ordering::Equal),
                    _ => false,
                };
                Value::Int((same != *negated) as i64)
            }
            Expr::Between(x, lo, hi, negated) => {
                let (x, lo, hi) =
                    (self.eval(x, env, params)?, self.eval(lo, env, params)?, self.eval(hi, env, params)?);
                let a = x.compare(&lo).map(|o| o != Ordering::Less);
                let b = x.compare(&hi).map(|o| o != Ordering::Greater);
                let r = match (a, b) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                };
                bool_value(r.map(|r| r != *negated))
            }
            Expr::InList(x, list, negated) => {
                let v = self.eval(x, env, params)?;
                let mut values = Vec::with_capacity(list.len());
                for item in list {
                    values.push(self.eval(item, env, params)?);
                }
                bool_value(in_values(&v, &values).map(|r| r != *negated))
            }
            Expr::InSelect(x, s, negated) => {
                let v = self.eval(x, env, params)?;
                let r = self.select(s, params, Some(env))?;
                if r.cols.len() != 1 {
                    return Err("IN (SELECT ...) needs exactly one column".into());
                }
                let values: Vec<Value> = r.rows.into_iter().map(|mut row| row.swap_remove(0)).collect();
                bool_value(in_values(&v, &values).map(|r| r != *negated))
            }
            Expr::Like { expr, pattern, negated, insensitive, glob } => {
                let (t, p) = (self.eval(expr, env, params)?, self.eval(pattern, env, params)?);
                if t.is_null() || p.is_null() {
                    Value::Null
                } else {
                    // LIKE ignores ASCII case as in SQLite and MariaDB; GLOB never does.
                    let fold = *insensitive || !*glob;
                    Value::Int((pattern_match(&t.as_text(), &p.as_text(), fold, *glob) != *negated) as i64)
                }
            }
            Expr::Case { operand, whens, otherwise } => {
                let subject = match operand {
                    Some(o) => Some(self.eval(o, env, params)?),
                    None => None,
                };
                for (w, then) in whens {
                    let hit = match &subject {
                        Some(s) => s.compare(&self.eval(w, env, params)?) == Some(Ordering::Equal),
                        None => self.truth(w, env, params)? == Some(true),
                    };
                    if hit {
                        return self.eval(then, env, params);
                    }
                }
                match otherwise {
                    Some(o) => self.eval(o, env, params)?,
                    None => Value::Null,
                }
            }
            Expr::Cast(x, t) => cast(self.eval(x, env, params)?, t),
            Expr::Func { name, args, distinct, star } => self.function(name, args, *distinct, *star, env, params)?,
            Expr::Exists(s, negated) => {
                let r = self.select(s, params, Some(env))?;
                Value::Int((r.rows.is_empty() == *negated) as i64)
            }
            Expr::Subquery(s) => {
                let r = self.select(s, params, Some(env))?;
                r.rows.into_iter().next().and_then(|row| row.into_iter().next()).unwrap_or(Value::Null)
            }
        })
    }

    fn function(
        &mut self,
        name: &str,
        args: &[Expr],
        distinct: bool,
        star: bool,
        env: &Env,
        params: &[Value],
    ) -> Result<Value, String> {
        if is_aggregate(name, args.len()) {
            return self.aggregate(name, args, distinct, star, env, params);
        }
        // MariaDB: VALUES(col) in ON DUPLICATE KEY UPDATE is the row that was being inserted.
        if name == "values"
            && let [Expr::Column(_, c)] = args
        {
            return Ok(env.lookup(Some("excluded"), c)?.unwrap_or(Value::Null));
        }
        // Lazy ones first: only some arguments are evaluated.
        match name {
            "coalesce" | "ifnull" | "nvl" => {
                for a in args {
                    let v = self.eval(a, env, params)?;
                    if !v.is_null() {
                        return Ok(v);
                    }
                }
                return Ok(Value::Null);
            }
            "iif" | "if" if args.len() == 3 => {
                let pick = if self.truth(&args[0], env, params)? == Some(true) { &args[1] } else { &args[2] };
                return self.eval(pick, env, params);
            }
            _ => {}
        }
        let mut v = Vec::with_capacity(args.len());
        for a in args {
            v.push(self.eval(a, env, params)?);
        }
        let arg = |i: usize| v.get(i).cloned().unwrap_or(Value::Null);
        let text = |i: usize| v.get(i).filter(|x| !x.is_null()).map(Value::as_text);
        let int = |i: usize| v.get(i).and_then(Value::as_i64);
        let float = |i: usize| v.get(i).and_then(Value::as_f64);
        Ok(match name {
            "lower" | "lcase" => text(0).map_or(Value::Null, |s| Value::Text(s.to_lowercase())),
            "upper" | "ucase" => text(0).map_or(Value::Null, |s| Value::Text(s.to_uppercase())),
            "length" | "char_length" | "character_length" | "len" => match arg(0) {
                Value::Null => Value::Null,
                Value::Blob(b) => Value::Int(b.len() as i64),
                x => Value::Int(x.as_text().chars().count() as i64),
            },
            "octet_length" => match arg(0) {
                Value::Null => Value::Null,
                Value::Blob(b) => Value::Int(b.len() as i64),
                x => Value::Int(x.as_text().len() as i64),
            },
            "abs" => match arg(0).number() {
                Some(Value::Int(i)) => i.checked_abs().map_or(Value::Real((i as f64).abs()), Value::Int),
                Some(Value::Real(r)) => Value::Real(r.abs()),
                _ => Value::Null,
            },
            "nullif" => {
                if arg(0).compare(&arg(1)) == Some(Ordering::Equal) {
                    Value::Null
                } else {
                    arg(0)
                }
            }
            "substr" | "substring" | "mid" => {
                let Some(s) = text(0) else { return Ok(Value::Null) };
                let chars: Vec<char> = s.chars().collect();
                let n = chars.len() as i64;
                let start = int(1).unwrap_or(1);
                // SQL positions start at 1; 0 and negatives count as in SQLite.
                let mut from = if start > 0 {
                    start - 1
                } else if start < 0 {
                    n + start
                } else {
                    -1
                };
                let mut len = int(2).unwrap_or(i64::MAX / 2);
                if start == 0 && v.len() > 2 {
                    len -= 1;
                }
                if from < 0 {
                    len += from;
                    from = 0;
                }
                let to = from.saturating_add(len.max(0)).min(n);
                Value::Text(if from >= n { String::new() } else { chars[from as usize..to as usize].iter().collect() })
            }
            "left" => text(0)
                .map_or(Value::Null, |s| Value::Text(s.chars().take(int(1).unwrap_or(0).max(0) as usize).collect())),
            "right" => text(0).map_or(Value::Null, |s| {
                let c: Vec<char> = s.chars().collect();
                let k = (int(1).unwrap_or(0).max(0) as usize).min(c.len());
                Value::Text(c[c.len() - k..].iter().collect())
            }),
            "trim" | "ltrim" | "rtrim" | "btrim" => {
                let Some(s) = text(0) else { return Ok(Value::Null) };
                let set: Vec<char> = text(1).unwrap_or_else(|| " ".into()).chars().collect();
                let f = |c: char| set.contains(&c);
                Value::Text(match name {
                    "ltrim" => s.trim_start_matches(f).to_string(),
                    "rtrim" => s.trim_end_matches(f).to_string(),
                    _ => s.trim_matches(f).to_string(),
                })
            }
            "replace" => match (text(0), text(1), text(2)) {
                (Some(s), Some(from), Some(to)) if !from.is_empty() => Value::Text(s.replace(&from, &to)),
                (Some(s), Some(_), Some(_)) => Value::Text(s),
                _ => Value::Null,
            },
            "instr" | "strpos" | "locate" => {
                let (hay, needle) = if name == "locate" { (text(1), text(0)) } else { (text(0), text(1)) };
                match (hay, needle) {
                    (Some(h), Some(n)) => Value::Int(h.find(&n).map_or(0, |b| h[..b].chars().count() as i64 + 1)),
                    _ => Value::Null,
                }
            }
            "concat" => Value::Text(v.iter().filter(|x| !x.is_null()).map(Value::as_text).collect()),
            "concat_ws" => {
                let sep = text(0).unwrap_or_default();
                Value::Text(
                    v.iter().skip(1).filter(|x| !x.is_null()).map(Value::as_text).collect::<Vec<_>>().join(&sep),
                )
            }
            "repeat" => {
                text(0).map_or(Value::Null, |s| Value::Text(s.repeat(int(1).unwrap_or(0).clamp(0, 1 << 20) as usize)))
            }
            "reverse" => text(0).map_or(Value::Null, |s| Value::Text(s.chars().rev().collect())),
            "lpad" | "rpad" => {
                let Some(s) = text(0) else { return Ok(Value::Null) };
                let n = int(1).unwrap_or(0).clamp(0, 1 << 20) as usize;
                let fill: Vec<char> = text(2).unwrap_or_else(|| " ".into()).chars().collect();
                let c: Vec<char> = s.chars().collect();
                if c.len() >= n || fill.is_empty() {
                    Value::Text(c[..n.min(c.len())].iter().collect())
                } else {
                    let pad: String = fill.iter().cycle().take(n - c.len()).collect();
                    Value::Text(if name == "lpad" { pad + &s } else { s + &pad })
                }
            }
            "round" => match arg(0).number() {
                None => Value::Null,
                Some(Value::Int(i)) if int(1).unwrap_or(0) >= 0 => Value::Real(i as f64),
                Some(x) => {
                    let digits = int(1).unwrap_or(0).clamp(-15, 15) as i32;
                    let f = 10f64.powi(digits);
                    let r = (x.as_f64().unwrap_or(0.0) * f).round() / f;
                    Value::Real(r)
                }
            },
            "ceil" | "ceiling" => float(0).map_or(Value::Null, |f| Value::Real(f.ceil())),
            "floor" => float(0).map_or(Value::Null, |f| Value::Real(f.floor())),
            "sqrt" => float(0).filter(|f| *f >= 0.0).map_or(Value::Null, |f| Value::Real(f.sqrt())),
            "power" | "pow" => match (float(0), float(1)) {
                (Some(a), Some(b)) => Value::Real(a.powf(b)),
                _ => Value::Null,
            },
            "exp" => float(0).map_or(Value::Null, |f| Value::Real(f.exp())),
            "ln" | "log" if v.len() == 1 => float(0)
                .filter(|f| *f > 0.0)
                .map_or(Value::Null, |f| Value::Real(if name == "ln" { f.ln() } else { f.log10() })),
            "mod" => arith(Op::Rem, &arg(0), &arg(1)),
            "sign" => float(0).map_or(Value::Null, |f| {
                Value::Int(if f > 0.0 {
                    1
                } else if f < 0.0 {
                    -1
                } else {
                    0
                })
            }),
            "min" | "least" => {
                v.iter().filter(|x| !x.is_null()).min_by(|a, b| a.order(b)).cloned().unwrap_or(Value::Null)
            }
            "max" | "greatest" => {
                v.iter().filter(|x| !x.is_null()).max_by(|a, b| a.order(b)).cloned().unwrap_or(Value::Null)
            }
            "typeof" | "pg_typeof" => Value::Text(arg(0).type_name().into()),
            "hex" => Value::Text(match arg(0) {
                Value::Blob(b) => b.iter().map(|x| format!("{x:02X}")).collect(),
                x => x.as_text().bytes().map(|x| format!("{x:02X}")).collect(),
            }),
            "quote" => Value::Text(match arg(0) {
                Value::Null => "NULL".into(),
                Value::Text(s) => format!("'{}'", s.replace('\'', "''")),
                Value::Blob(b) => format!("X'{}'", b.iter().map(|x| format!("{x:02X}")).collect::<String>()),
                x => x.as_text(),
            }),
            "random" | "rand" => {
                if name == "rand" {
                    Value::Real((random_u64() >> 11) as f64 / (1u64 << 53) as f64)
                } else {
                    Value::Int(random_u64() as i64)
                }
            }
            "gen_random_uuid" | "uuid" | "uuid_generate_v4" => {
                let (a, b) = (random_u64(), random_u64());
                let mut bytes = [0u8; 16];
                bytes[..8].copy_from_slice(&a.to_le_bytes());
                bytes[8..].copy_from_slice(&b.to_le_bytes());
                bytes[6] = (bytes[6] & 0x0f) | 0x40;
                bytes[8] = (bytes[8] & 0x3f) | 0x80;
                let h: String = bytes.iter().map(|x| format!("{x:02x}")).collect();
                Value::Text(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
            }
            "now" | "current_timestamp" | "localtimestamp" | "datetime" | "sysdate" => {
                let (d, t) = now_utc();
                Value::Text(format!("{d} {t}"))
            }
            "current_date" | "curdate" | "date" => Value::Text(now_utc().0),
            "current_time" | "curtime" | "time" => Value::Text(now_utc().1),
            "version" => Value::Text(format!("PostgreSQL 16.0 (Rustclad {})", env!("CARGO_PKG_VERSION"))),
            "sqlite_version" => Value::Text("3.45.0".into()),
            "database" | "current_database" | "current_schema" | "schema" => Value::Text("main".into()),
            "user" | "current_user" | "session_user" => Value::Text("rustclad".into()),
            "last_insert_rowid" | "last_insert_id" | "lastval" => Value::Int(self.last_insert_id),
            "changes" | "row_count" => Value::Int(self.changes as i64),
            "char" | "chr" => {
                Value::Text(v.iter().filter_map(|x| x.as_i64().and_then(|c| char::from_u32(c as u32))).collect())
            }
            "unicode" | "ascii" => text(0).and_then(|s| s.chars().next()).map_or(Value::Null, |c| Value::Int(c as i64)),
            "zeroblob" => Value::Blob(vec![0; int(0).unwrap_or(0).clamp(0, 1 << 30) as usize]),
            _ => return Err(format!("no such function: {name}")),
        })
    }

    fn aggregate(
        &mut self,
        name: &str,
        args: &[Expr],
        distinct: bool,
        star: bool,
        env: &Env,
        params: &[Value],
    ) -> Result<Value, String> {
        let Some(group) = env.group else { return Err(format!("misuse of aggregate function {name}()")) };
        if star || (name == "count" && args.is_empty()) {
            return Ok(Value::Int(group.len() as i64));
        }
        let Some(first) = args.first() else { return Err(format!("{name}() needs an argument")) };
        let mut values = Vec::with_capacity(group.len());
        let mut seen = HashSet::new();
        for row in group {
            let e = Env { cols: env.cols, row, group: None, outer: env.outer };
            let v = self.eval(first, &e, params)?;
            if v.is_null() {
                continue;
            }
            if distinct {
                let mut k = Vec::new();
                encode_key(&mut k, &v);
                if !seen.insert(k) {
                    continue;
                }
            }
            values.push(v);
        }
        Ok(match name {
            "count" => Value::Int(values.len() as i64),
            "sum" | "total" => {
                // group_concat(x [, sep]) and string_agg(x, sep)
                if values.is_empty() {
                    return Ok(if name == "total" { Value::Real(0.0) } else { Value::Null });
                }
                let mut acc = if name == "total" { Value::Real(0.0) } else { Value::Int(0) };
                for v in &values {
                    acc = arith(Op::Add, &acc, &v.number().unwrap_or(Value::Int(0)));
                }
                acc
            }
            "avg" => {
                if values.is_empty() {
                    Value::Null
                } else {
                    Value::Real(values.iter().filter_map(Value::as_f64).sum::<f64>() / values.len() as f64)
                }
            }
            "min" => values.into_iter().min_by(|a, b| a.order(b)).unwrap_or(Value::Null),
            "max" => values.into_iter().max_by(|a, b| a.order(b)).unwrap_or(Value::Null),
            "bool_and" | "every" => {
                if values.is_empty() {
                    Value::Null
                } else {
                    Value::Int(values.iter().all(|v| v.truth() == Some(true)) as i64)
                }
            }
            "bool_or" => {
                if values.is_empty() {
                    Value::Null
                } else {
                    Value::Int(values.iter().any(|v| v.truth() == Some(true)) as i64)
                }
            }
            _ => {
                if values.is_empty() {
                    return Ok(Value::Null);
                }
                let sep = match args.get(1) {
                    Some(s) => {
                        let row = group.first().map_or(&[][..], |r| r.as_slice());
                        self.eval(s, &Env { cols: env.cols, row, group: None, outer: env.outer }, params)?.as_text()
                    }
                    None => ",".into(),
                };
                Value::Text(values.iter().map(Value::as_text).collect::<Vec<_>>().join(&sep))
            }
        })
    }
}

fn in_values(v: &Value, list: &[Value]) -> Option<bool> {
    if v.is_null() {
        return if list.is_empty() { Some(false) } else { None };
    }
    let mut unknown = false;
    for x in list {
        match v.compare(x) {
            Some(Ordering::Equal) => return Some(true),
            None => unknown = true,
            _ => {}
        }
    }
    if unknown { None } else { Some(false) }
}
