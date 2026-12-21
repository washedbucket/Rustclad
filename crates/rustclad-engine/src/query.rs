//! SELECT: sources and joins (with rowid and index lookups for equalities), filtering, grouping and aggregates,
//! projection, compound queries, ordering and limits.

use crate::btree;
use crate::db::{Database, Table};
use crate::eval::{Col, Env, arith, bind, has_aggregate, is_aggregate, walk};
use crate::parse::{Compound, Expr, JoinKind, Op, Select, SelectItem, Source, TableRef};
use crate::value::{Value, encode_key, key_rowid, rowid_key};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

type Sink<'a> = dyn FnMut(&mut Database, &[Value]) -> Result<bool, String> + 'a;

enum Base {
    Once,
    Rows(Vec<Vec<Value>>),
    Scan(Rc<Table>),
}

struct Step {
    table: Option<Rc<Table>>,
    fixed: Option<Rc<Vec<Vec<Value>>>>,
    lookups: Vec<(usize, Expr)>,
    conds: Vec<Expr>,
    left_join: bool,
    width: usize,
    left: Vec<Col>,
    cols: Vec<Col>,
}

struct Plan {
    cols: Vec<Col>,
    base: Base,
    steps: Vec<Step>,
    filter: Option<Expr>,
}

#[derive(Default)]
struct Memo {
    /// Which columns a rowid lookup has to decode, worked out once per query.
    keep: Option<Vec<bool>>,
    key: Vec<u8>,
    values: Vec<Value>,
    found: HashMap<Vec<u8>, Rc<Vec<Vec<Value>>>>,
    all: Option<Rc<Vec<Vec<Value>>>>,
}

struct Run<'p, 'o> {
    plan: &'p Plan,
    params: &'p [Value],
    outer: Option<&'p Env<'o>>,
    memo: &'p mut Vec<Memo>,
}

/// An aggregate folded row by row.
struct Fold {
    name: String,
    arg: Option<Expr>,
    count: i64,
    value: Value,
    sum: f64,
}

impl Fold {
    fn fresh(&self) -> Fold {
        Fold { name: self.name.clone(), arg: self.arg.clone(), count: 0, value: Value::Null, sum: 0.0 }
    }

    fn add(&mut self, v: Value) {
        if v.is_null() {
            return;
        }
        self.count += 1;
        match self.name.as_str() {
            "sum" | "total" => {
                if self.value.is_null() {
                    self.value = if self.name == "total" { Value::Real(0.0) } else { Value::Int(0) };
                }
                self.value = arith(Op::Add, &self.value, &v.number().unwrap_or(Value::Int(0)));
            }
            "avg" => {
                if let Some(x) = v.as_f64() {
                    self.sum += x;
                }
            }
            "min" if self.value.is_null() || v.order(&self.value) == Ordering::Less => self.value = v,
            "max" if self.value.is_null() || v.order(&self.value) != Ordering::Less => self.value = v,
            _ => {}
        }
    }

    fn done(self) -> Value {
        match self.name.as_str() {
            "count" => Value::Int(self.count),
            "total" if self.count == 0 => Value::Real(0.0),
            "avg" if self.count == 0 => Value::Null,
            "avg" => Value::Real(self.sum / self.count as f64),
            _ => self.value,
        }
    }
}

/// Moves the aggregate calls of `e` into `folds`, leaving their slot behind; false if one cannot be folded.
fn lift(e: &mut Expr, first: usize, folds: &mut Vec<Fold>) -> bool {
    if let Expr::Func { name, args, distinct, star } = e
        && is_aggregate(name, args.len())
    {
        let foldable = !*distinct
            && matches!(name.as_str(), "count" | "sum" | "total" | "avg" | "min" | "max")
            && args.len() <= 1
            && (*star || !args.is_empty() || name == "count")
            && !args.iter().any(has_aggregate);
        if !foldable {
            return false;
        }
        let name = std::mem::take(name);
        let arg = if *star { None } else { args.pop() };
        folds.push(Fold { name, arg, count: 0, value: Value::Null, sum: 0.0 });
        *e = Expr::Slot(first + folds.len() - 1);
        return true;
    }
    match e {
        Expr::Neg(x) | Expr::Not(x) | Expr::IsNull(x, _) | Expr::Cast(x, _) => lift(x, first, folds),
        Expr::Binary(_, a, b) | Expr::Is(a, b, _) => lift(a, first, folds) && lift(b, first, folds),
        Expr::Between(a, b, c, _) => lift(a, first, folds) && lift(b, first, folds) && lift(c, first, folds),
        Expr::Func { args, .. } => args.iter_mut().all(|a| lift(a, first, folds)),
        Expr::Lit(_) | Expr::Column(..) | Expr::Slot(_) | Expr::Param(_) => true,
        other => !has_aggregate(other) && !has_subquery(other),
    }
}

/// Rows with named columns.
pub struct Relation {
    pub cols: Vec<Col>,
    pub rows: Vec<Vec<Value>>,
}

/// The columns a table shows under `alias`, then its hidden rowid.
pub fn table_cols(t: &Table, alias: &str) -> Vec<Col> {
    let mut cols: Vec<Col> =
        t.columns.iter().map(|c| Col { table: alias.to_string(), name: c.name.clone(), hidden: false }).collect();
    cols.push(Col { table: alias.to_string(), name: "rowid".into(), hidden: true });
    cols
}

fn conjuncts<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::Binary(Op::And, a, b) = e {
        conjuncts(a, out);
        conjuncts(b, out);
    } else {
        out.push(e);
    }
}

fn has_subquery(e: &Expr) -> bool {
    let mut found = false;
    walk(e, &mut |x| found |= matches!(x, Expr::Subquery(_) | Expr::Exists(..) | Expr::InSelect(..)));
    found
}

/// Whether any column `e` names could be one of `cols` (or any column at all when `opaque`).
fn touches(e: &Expr, cols: &[Col], opaque: &[String]) -> bool {
    let mut hit = false;
    walk(e, &mut |x| {
        if let Expr::Column(t, n) = x {
            hit |= match t {
                Some(t) => {
                    opaque.iter().any(|o| o.eq_ignore_ascii_case(t))
                        || cols.iter().any(|c| c.table.eq_ignore_ascii_case(t) && c.name.eq_ignore_ascii_case(n))
                }
                None => !opaque.is_empty() || cols.iter().any(|c| c.name.eq_ignore_ascii_case(n)),
            };
        }
    });
    hit
}

/// The column of `cols` (one table's) that `e` names, if it is a plain reference to it.
fn column_of(e: &Expr, cols: &[Col], alias: &str) -> Option<usize> {
    let Expr::Column(t, n) = e else { return None };
    if t.as_ref().is_some_and(|t| !t.eq_ignore_ascii_case(alias)) {
        return None;
    }
    cols.iter().position(|c| c.name.eq_ignore_ascii_case(n))
}

/// The columns a SELECT reads, or `None` when that cannot be told from its own expressions.
fn wanted_columns(s: &Select) -> Option<HashSet<String>> {
    let mut exprs: Vec<&Expr> = Vec::new();
    for item in &s.items {
        match item {
            SelectItem::Expr(e, _) => exprs.push(e),
            _ => return None,
        }
    }
    if s.joins.iter().any(|j| !j.using.is_empty()) {
        return None;
    }
    exprs.extend(s.filter.iter().chain(&s.having).chain(&s.group_by));
    exprs.extend(s.order_by.iter().map(|o| &o.0));
    exprs.extend(s.joins.iter().filter_map(|j| j.on.as_ref()));
    if exprs.iter().any(|e| has_subquery(e)) {
        return None;
    }
    let mut names = HashSet::new();
    for e in exprs {
        walk(e, &mut |x| {
            if let Expr::Column(_, n) = x {
                names.insert(n.to_ascii_lowercase());
            }
        });
    }
    Some(names)
}

fn item_name(e: &Expr) -> String {
    match e {
        Expr::Column(_, n) => n.clone(),
        Expr::Func { name, .. } => name.clone(),
        Expr::Cast(x, _) => item_name(x),
        _ => "?column?".into(),
    }
}

fn row_key(row: &[Value]) -> Vec<u8> {
    let mut k = Vec::new();
    for v in row {
        encode_key(&mut k, v);
    }
    k
}

fn sort_rows(rows: &mut [(Vec<Value>, Vec<Value>)], desc: &[bool]) {
    rows.sort_by(|a, b| {
        for (i, d) in desc.iter().enumerate() {
            let o = a.1[i].order(&b.1[i]);
            if o != Ordering::Equal {
                return if *d { o.reverse() } else { o };
            }
        }
        Ordering::Equal
    });
}

impl Database {
    pub fn note(&mut self, line: String) {
        if let Some(plan) = self.plan.as_mut() {
            plan.push(line);
        }
    }

    /// Rows of `t` (with the hidden rowid last) where each listed column equals one of its values; every row
    /// when `eqs` is empty. Uses the rowid or the index with the most leading columns given.
    pub fn table_rows(&mut self, t: &Table, eqs: &[(usize, Vec<Value>)]) -> Result<Vec<Vec<Value>>, String> {
        let hidden = t.columns.len();
        let rowid_col = t.rowid.unwrap_or(usize::MAX);
        let mut out = Vec::new();
        let keep = self.keep(t);
        if let Some((_, values)) = eqs.iter().find(|(c, _)| *c == rowid_col || *c == hidden) {
            if self.plan.is_some() {
                self.note(format!("SEARCH {} USING ROWID", t.name));
            }
            let mut seen = HashSet::new();
            for v in values {
                let id = match crate::value::Affinity::Integer.apply(v.clone()) {
                    Value::Int(i) => i,
                    _ => continue,
                };
                if seen.insert(id)
                    && let Some(rec) = btree::get(&mut self.pager, t.root, &rowid_key(id))?
                {
                    out.push(self.read_columns(t, id, &rec, &keep)?);
                }
            }
            return Ok(out);
        }
        let single: Vec<(usize, &Value)> = eqs.iter().filter(|(_, v)| v.len() == 1).map(|(c, v)| (*c, &v[0])).collect();
        let mut best: Option<(std::rc::Rc<crate::db::Index>, Vec<Value>)> = None;
        for idx in self.indexes_of(&t.name) {
            let mut vals = Vec::new();
            for name in &idx.columns {
                let Some(ci) = t.column(name) else { break };
                match single.iter().find(|(c, _)| *c == ci) {
                    Some((_, v)) => vals.push(t.columns[ci].affinity.apply((*v).clone())),
                    None => break,
                }
            }
            if !vals.is_empty() && best.as_ref().is_none_or(|(_, b)| vals.len() > b.len()) {
                best = Some((idx, vals));
            }
        }
        if let Some((idx, vals)) = best {
            if self.plan.is_some() {
                let terms: Vec<String> = idx.columns[..vals.len()].iter().map(|c| format!("{c}=?")).collect();
                self.note(format!("SEARCH {} USING INDEX {} ({})", t.name, idx.name, terms.join(" AND ")));
            }
            if vals.iter().any(Value::is_null) {
                return Ok(out);
            }
            let prefix = row_key(&vals);
            let mut cursor = btree::seek(&mut self.pager, idx.root, &prefix)?;
            let mut ids = Vec::new();
            while let Some(k) = cursor.next_key(&mut self.pager)? {
                if !k.starts_with(&prefix) {
                    break;
                }
                ids.push(key_rowid(&k));
            }
            for id in ids {
                if let Some(rec) = btree::get(&mut self.pager, t.root, &rowid_key(id))? {
                    out.push(self.read_columns(t, id, &rec, &keep)?);
                }
            }
            return Ok(out);
        }
        self.note(format!("SCAN {}", t.name));
        let mut cursor = btree::seek(&mut self.pager, t.root, &[])?;
        while let Some((k, rec)) = cursor.next(&mut self.pager)? {
            out.push(self.read_columns(t, key_rowid(&k), &rec, &keep)?);
        }
        Ok(out)
    }

    /// Equalities in `conds` between a column of `cols` (table `alias`) and an expression `env` can evaluate,
    /// with the values they give.
    fn equalities(
        &mut self,
        cols: &[Col],
        alias: &str,
        conds: &[&Expr],
        usable: &dyn Fn(&Expr) -> bool,
        env: &Env,
        params: &[Value],
    ) -> Result<Vec<(usize, Vec<Value>)>, String> {
        let mut out = Vec::new();
        for c in conds {
            match c {
                Expr::Binary(Op::Eq, a, b) => {
                    for (col, other) in [(a, b), (b, a)] {
                        if let Some(i) = column_of(col, cols, alias)
                            && !has_subquery(other)
                            && usable(other)
                        {
                            out.push((i, vec![self.eval(other, env, params)?]));
                            break;
                        }
                    }
                }
                Expr::InList(col, list, false) => {
                    if let Some(i) = column_of(col, cols, alias)
                        && list.iter().all(|e| !has_subquery(e) && usable(e))
                    {
                        let mut values = Vec::with_capacity(list.len());
                        for e in list {
                            values.push(self.eval(e, env, params)?);
                        }
                        out.push((i, values));
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// The rows of the built-in schema table.
    fn master(&mut self, alias: &str) -> Result<Relation, String> {
        let names = ["type", "name", "tbl_name", "rootpage", "sql"];
        let cols = names.iter().map(|n| Col { table: alias.to_string(), name: n.to_string(), hidden: false }).collect();
        Ok(Relation { cols, rows: self.schema_rows()? })
    }

    /// The columns and rows of one FROM source, narrowed by `conds` where an index or the rowid helps.
    fn source(
        &mut self,
        tr: &TableRef,
        conds: &[&Expr],
        local: &[Col],
        opaque: &[String],
        params: &[Value],
        outer: Option<&Env>,
    ) -> Result<Relation, String> {
        match &tr.source {
            Source::Table(name) => {
                let Some(t) = self.table(name) else {
                    if matches!(
                        name.to_ascii_lowercase().as_str(),
                        "rustclad_master" | "sqlite_master" | "sqlite_schema"
                    ) {
                        return self.master(tr.alias.as_deref().unwrap_or(name));
                    }
                    return Err(format!("no such table: {name}"));
                };
                let alias = tr.alias.clone().unwrap_or_else(|| t.name.clone());
                let cols = table_cols(&t, &alias);
                let env = Env { cols: &[], row: &[], group: None, outer };
                let eqs = self.equalities(&cols, &alias, conds, &|e| !touches(e, local, opaque), &env, params)?;
                let rows = self.table_rows(&t, &eqs)?;
                Ok(Relation { cols, rows })
            }
            Source::Select(s) => {
                let r = self.select(s, params, outer)?;
                let alias = tr.alias.clone().unwrap_or_else(|| "subquery".into());
                Ok(Relation {
                    cols: r.cols.into_iter().map(|c| Col { table: alias.clone(), ..c }).collect(),
                    rows: r.rows,
                })
            }
        }
    }

    /// FROM and WHERE: the joined, filtered rows.
    pub fn from(&mut self, s: &Select, params: &[Value], outer: Option<&Env>) -> Result<Relation, String> {
        let plan = self.plan_from(s, params, outer)?;
        let mut rows = Vec::new();
        let cols = plan.cols.clone();
        self.stream(plan, params, outer, &mut |_, row| {
            rows.push(row.to_vec());
            Ok(true)
        })?;
        Ok(Relation { cols, rows })
    }

    fn plan_from(&mut self, s: &Select, params: &[Value], outer: Option<&Env>) -> Result<Plan, String> {
        let mut conds = Vec::new();
        if let Some(f) = &s.filter {
            conjuncts(f, &mut conds);
        }
        let mut plan = Plan { cols: Vec::new(), base: Base::Once, steps: Vec::new(), filter: s.filter.clone() };
        let Some(base) = &s.from else { return Ok(plan) };
        // Every column the FROM clause brings in, for telling constants from references.
        let (mut local, mut opaque) = (Vec::new(), Vec::new());
        for tr in std::iter::once(base).chain(s.joins.iter().map(|j| &j.table)) {
            match &tr.source {
                Source::Table(name) => match self.table(name) {
                    Some(t) => local.extend(table_cols(&t, tr.alias.as_deref().unwrap_or(&t.name))),
                    None => opaque.push(tr.alias.clone().unwrap_or_else(|| name.clone())),
                },
                Source::Select(_) => opaque.push(tr.alias.clone().unwrap_or_else(|| "subquery".into())),
            }
        }
        let table = match &base.source {
            Source::Table(name) => self.table(name),
            Source::Select(_) => None,
        };
        match table {
            Some(t) => {
                let alias = base.alias.clone().unwrap_or_else(|| t.name.clone());
                plan.cols = table_cols(&t, &alias);
                let env = Env { cols: &[], row: &[], group: None, outer };
                let eqs =
                    self.equalities(&plan.cols, &alias, &conds, &|e| !touches(e, &local, &opaque), &env, params)?;
                plan.base = if eqs.is_empty() { Base::Scan(t) } else { Base::Rows(self.table_rows(&t, &eqs)?) };
            }
            None => {
                let r = self.source(base, &conds, &local, &opaque, params, outer)?;
                plan.cols = r.cols;
                plan.base = Base::Rows(r.rows);
            }
        }
        for j in &s.joins {
            let alias = j.table.alias.clone().unwrap_or_else(|| match &j.table.source {
                Source::Table(n) => self.table(n).map_or(n.clone(), |t| t.name.clone()),
                Source::Select(_) => "subquery".into(),
            });
            let mut on = Vec::new();
            if let Some(e) = &j.on {
                conjuncts(e, &mut on);
            }
            let using: Vec<Expr> = j
                .using
                .iter()
                .map(|c| {
                    Expr::Binary(
                        Op::Eq,
                        Box::new(Expr::Column(None, c.clone())),
                        Box::new(Expr::Column(Some(alias.clone()), c.clone())),
                    )
                })
                .collect();
            // A table joined by equalities on its rowid or an index is looked up per left row; anything else is
            // read once.
            let table = match &j.table.source {
                Source::Table(n) => self.table(n),
                Source::Select(_) => None,
            };
            let (mut tcols, fixed): (Vec<Col>, Option<Rc<Vec<Vec<Value>>>>) = match &table {
                Some(t) => (table_cols(t, &alias), None),
                None => {
                    let r = self.source(&j.table, &[], &[], &[], params, outer)?;
                    (r.cols, Some(Rc::new(r.rows)))
                }
            };
            for c in &j.using {
                if let Some(i) = tcols.iter().position(|x| x.name.eq_ignore_ascii_case(c)) {
                    tcols[i].hidden = true;
                }
            }
            let left = plan.cols.clone();
            let mut cols = left.clone();
            cols.extend(tcols.iter().cloned());
            // The ON equalities usable for lookups: the other side reads only the left columns.
            let lookups: Vec<(usize, Expr)> = match &table {
                Some(_) => on
                    .iter()
                    .filter_map(|c| match c {
                        Expr::Binary(Op::Eq, a, b) => [(a, b), (b, a)].into_iter().find_map(|(col, other)| {
                            let i = column_of(col, &tcols, &alias)?;
                            // An unqualified name that the left side also has is not ours to claim.
                            if matches!(&**col, Expr::Column(None, n) if left.iter().any(|c| c.name.eq_ignore_ascii_case(n))) {
                                return None;
                            }
                            (!has_subquery(other) && !touches(other, &tcols, &[])).then(|| {
                                let mut other = (**other).clone();
                                bind(&mut other, &left);
                                (i, other)
                            })
                        }),
                        _ => None,
                    })
                    .collect(),
                None => Vec::new(),
            };
            let conds: Vec<Expr> = on
                .iter()
                .copied()
                .chain(using.iter())
                .map(|c| {
                    let mut c = c.clone();
                    bind(&mut c, &cols);
                    c
                })
                .collect();
            let width = tcols.len();
            let left_join = j.kind == JoinKind::Left;
            plan.steps.push(Step { table, fixed, lookups, conds, left_join, width, left, cols: cols.clone() });
            plan.cols = cols;
        }
        if let Some(f) = plan.filter.as_mut() {
            bind(f, &plan.cols);
        }
        Ok(plan)
    }

    /// Feeds every joined, filtered row to `sink` until it returns false.
    fn stream(&mut self, mut plan: Plan, params: &[Value], outer: Option<&Env>, sink: &mut Sink) -> Result<(), String> {
        let base = std::mem::replace(&mut plan.base, Base::Once);
        let mut memo: Vec<Memo> = plan.steps.iter().map(|_| Memo::default()).collect();
        let mut run = Run { plan: &plan, params, outer, memo: &mut memo };
        let mut row = Vec::new();
        match base {
            Base::Once => {
                self.joined(&mut run, 0, &mut row, sink)?;
            }
            Base::Rows(rows) => {
                for r in rows {
                    row.clear();
                    row.extend(r);
                    if !self.joined(&mut run, 0, &mut row, sink)? {
                        break;
                    }
                }
            }
            Base::Scan(t) => {
                self.note(format!("SCAN {}", t.name));
                let keep = self.keep(&t);
                let mut cursor = btree::seek(&mut self.pager, t.root, &[])?;
                let (mut key, mut record) = (Vec::new(), Vec::new());
                while cursor.next_into(&mut self.pager, &mut key, &mut record)? {
                    self.read_into(&t, key_rowid(&key), &record, &keep, &mut row)?;
                    if !self.joined(&mut run, 0, &mut row, sink)? {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn joined(&mut self, run: &mut Run, level: usize, row: &mut Vec<Value>, sink: &mut Sink) -> Result<bool, String> {
        let plan = run.plan;
        let (params, outer) = (run.params, run.outer);
        let Some(step) = plan.steps.get(level) else {
            if let Some(f) = &plan.filter
                && self.truth(f, &Env::new(&plan.cols, row, outer), params)? != Some(true)
            {
                return Ok(true);
            }
            return sink(self, row);
        };
        let candidates: Rc<Vec<Vec<Value>>> = match (&step.table, &step.fixed) {
            (_, Some(rows)) => rows.clone(),
            // A join on the rowid is one seek: cheaper than remembering its rows.
            (Some(t), None) if matches!(step.lookups.as_slice(), [(c, _)] if Some(*c) == t.rowid || *c == t.columns.len()) =>
            {
                let v = self.eval(&step.lookups[0].1, &Env::new(&step.left, row, outer), params)?;
                if self.plan.is_some() {
                    self.note(format!("SEARCH {} USING ROWID", t.name));
                }
                let mut rows = Vec::new();
                if let Value::Int(id) = crate::value::Affinity::Integer.apply(v)
                    && let Some(rec) = btree::get(&mut self.pager, t.root, &rowid_key(id))?
                {
                    let keep = run.memo[level].keep.get_or_insert_with(|| self.keep(t));
                    rows.push(self.read_columns(t, id, &rec, keep)?);
                }
                Rc::new(rows)
            }
            (Some(t), None) if !step.lookups.is_empty() => {
                let memo = &mut run.memo[level];
                memo.key.clear();
                memo.values.clear();
                for (_, e) in &step.lookups {
                    let v = self.eval(e, &Env::new(&step.left, row, outer), params)?;
                    encode_key(&mut memo.key, &v);
                    memo.values.push(v);
                }
                match memo.found.get(&memo.key) {
                    Some(rows) => rows.clone(),
                    None => {
                        let eqs: Vec<(usize, Vec<Value>)> =
                            step.lookups.iter().zip(&memo.values).map(|((i, _), v)| (*i, vec![v.clone()])).collect();
                        let rows = Rc::new(self.table_rows(t, &eqs)?);
                        memo.found.insert(memo.key.clone(), rows.clone());
                        rows
                    }
                }
            }
            (Some(t), None) => match &run.memo[level].all {
                Some(rows) => rows.clone(),
                None => {
                    let rows = Rc::new(self.table_rows(t, &[])?);
                    run.memo[level].all = Some(rows.clone());
                    rows
                }
            },
            (None, None) => unreachable!("sources without a table are read above"),
        };
        let left = row.len();
        let mut matched = false;
        for right in candidates.iter() {
            row.truncate(left);
            row.extend_from_slice(right);
            let mut ok = true;
            for c in &step.conds {
                if self.truth(c, &Env::new(&step.cols, row, outer), params)? != Some(true) {
                    ok = false;
                    break;
                }
            }
            if ok {
                matched = true;
                if !self.joined(run, level + 1, row, sink)? {
                    return Ok(false);
                }
            }
        }
        if !matched && step.left_join {
            row.truncate(left);
            row.resize(left + step.width, Value::Null);
            if !self.joined(run, level + 1, row, sink)? {
                return Ok(false);
            }
        }
        row.truncate(left);
        Ok(true)
    }

    fn keep(&self, t: &Table) -> Vec<bool> {
        match &self.wanted {
            Some(w) => t.columns.iter().map(|c| w.contains(&c.name.to_ascii_lowercase())).collect(),
            None => Vec::new(),
        }
    }

    pub fn select(&mut self, s: &Select, params: &[Value], outer: Option<&Env>) -> Result<Relation, String> {
        if s.compound.is_empty() {
            return self.select_body(s, params, outer, true);
        }
        let mut result = self.select_body(s, params, outer, false)?;
        for (kind, part) in &s.compound {
            let r = self.select_body(part, params, outer, false)?;
            if r.cols.len() != result.cols.len() {
                return Err("the parts of a compound SELECT have different numbers of columns".into());
            }
            let dedupe = |rows: Vec<Vec<Value>>| {
                let mut seen = HashSet::new();
                rows.into_iter().filter(|r| seen.insert(row_key(r))).collect::<Vec<_>>()
            };
            result.rows = match kind {
                Compound::UnionAll => {
                    result.rows.extend(r.rows);
                    result.rows
                }
                Compound::Union => {
                    result.rows.extend(r.rows);
                    dedupe(result.rows)
                }
                Compound::Intersect => {
                    let right: HashSet<Vec<u8>> = r.rows.iter().map(|x| row_key(x)).collect();
                    dedupe(result.rows.into_iter().filter(|x| right.contains(&row_key(x))).collect())
                }
                Compound::Except => {
                    let right: HashSet<Vec<u8>> = r.rows.iter().map(|x| row_key(x)).collect();
                    dedupe(result.rows.into_iter().filter(|x| !right.contains(&row_key(x))).collect())
                }
            };
        }
        // ORDER BY over a compound names output columns, by name or position.
        if !s.order_by.is_empty() {
            let mut keyed = Vec::with_capacity(result.rows.len());
            for row in std::mem::take(&mut result.rows) {
                let mut keys = Vec::new();
                for (e, _) in &s.order_by {
                    keys.push(match e {
                        Expr::Lit(Value::Int(k)) if *k >= 1 && (*k as usize) <= row.len() => {
                            row[*k as usize - 1].clone()
                        }
                        _ => self.eval(e, &Env::new(&result.cols, &row, outer), params)?,
                    });
                }
                keyed.push((row, keys));
            }
            sort_rows(&mut keyed, &s.order_by.iter().map(|o| o.1).collect::<Vec<_>>());
            result.rows = keyed.into_iter().map(|k| k.0).collect();
        }
        let (offset, limit) = self.limits(s, params, outer)?;
        result.rows = result.rows.into_iter().skip(offset).take(limit).collect();
        Ok(result)
    }

    fn limits(&mut self, s: &Select, params: &[Value], outer: Option<&Env>) -> Result<(usize, usize), String> {
        let env = Env { cols: &[], row: &[], group: None, outer };
        let mut get = |e: &Option<Expr>, none: usize| -> Result<usize, String> {
            Ok(match e {
                Some(e) => match self.eval(e, &env, params)?.as_i64() {
                    Some(n) if n >= 0 => n as usize,
                    Some(_) => none,
                    None => return Err("LIMIT and OFFSET need integers".into()),
                },
                None => none,
            })
        };
        let offset = get(&s.offset, 0)?;
        let limit = get(&s.limit, usize::MAX)?;
        Ok((offset, limit))
    }

    fn select_body(
        &mut self,
        s: &Select,
        params: &[Value],
        outer: Option<&Env>,
        order: bool,
    ) -> Result<Relation, String> {
        let before = std::mem::replace(&mut self.wanted, wanted_columns(s).map(Rc::new));
        let planned = self.plan_from(s, params, outer);
        let result = planned.and_then(|plan| self.project(s, plan, params, outer, order));
        self.wanted = before;
        result
    }

    fn project(
        &mut self,
        s: &Select,
        plan: Plan,
        params: &[Value],
        outer: Option<&Env>,
        order: bool,
    ) -> Result<Relation, String> {
        let source_cols = plan.cols.clone();
        // The output columns, with `*` spelled out as plain column references.
        let mut items: Vec<(Expr, String)> = Vec::new();
        for item in &s.items {
            match item {
                SelectItem::All => {
                    if source_cols.is_empty() && s.from.is_some() {
                        continue;
                    }
                    if s.from.is_none() {
                        return Err("SELECT * needs a FROM clause".into());
                    }
                    items.extend(
                        source_cols
                            .iter()
                            .filter(|c| !c.hidden)
                            .map(|c| (Expr::Column(Some(c.table.clone()), c.name.clone()), c.name.clone())),
                    );
                }
                SelectItem::TableAll(t) => {
                    let before = items.len();
                    items.extend(
                        source_cols
                            .iter()
                            .filter(|c| !c.hidden && c.table.eq_ignore_ascii_case(t))
                            .map(|c| (Expr::Column(Some(c.table.clone()), c.name.clone()), c.name.clone())),
                    );
                    if items.len() == before {
                        return Err(format!("no such table: {t}"));
                    }
                }
                SelectItem::Expr(e, alias) => items.push((e.clone(), alias.clone().unwrap_or_else(|| item_name(e)))),
            }
        }
        let order_by: &[(Expr, bool)] = if order { &s.order_by } else { &[] };
        let grouped = !s.group_by.is_empty()
            || s.having.is_some()
            || items.iter().any(|(e, _)| has_aggregate(e))
            || order_by.iter().any(|(e, _)| has_aggregate(e));
        // ORDER BY and GROUP BY may name an output column by alias or position.
        let resolve = |e: &Expr| -> Option<usize> {
            match e {
                Expr::Lit(Value::Int(k)) if *k >= 1 && (*k as usize) <= items.len() => Some(*k as usize - 1),
                Expr::Column(None, n) => items
                    .iter()
                    .position(|(_, a)| a.eq_ignore_ascii_case(n))
                    .filter(|_| !source_cols.iter().any(|c| c.name.eq_ignore_ascii_case(n))),
                _ => None,
            }
        };
        let order_pos: Vec<Option<usize>> = order_by.iter().map(|(e, _)| resolve(e)).collect();
        let mut group_exprs: Vec<Expr> =
            s.group_by.iter().map(|e| resolve(e).map_or_else(|| e.clone(), |i| items[i].0.clone())).collect();
        let quick = !grouped && !s.distinct && order_by.is_empty();
        let (offset, limit) = if order { self.limits(s, params, outer)? } else { (0, usize::MAX) };
        let mut out: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
        group_exprs.iter_mut().for_each(|e| bind(e, &source_cols));
        let mut order_exprs: Vec<Expr> = order_by.iter().map(|o| o.0.clone()).collect();
        for (e, pos) in order_exprs.iter_mut().zip(&order_pos) {
            if pos.is_none() {
                bind(e, &source_cols);
            }
        }
        items.iter_mut().for_each(|(e, _)| bind(e, &source_cols));
        // Plain aggregates are folded as rows arrive, without keeping the rows of each group.
        let mut folds = Vec::new();
        let mut having = s.having.clone();
        let folded = grouped && {
            let (mut new_items, mut new_order) = (items.clone(), order_exprs.clone());
            let ok = new_items.iter_mut().all(|(e, _)| lift(e, source_cols.len(), &mut folds))
                && new_order.iter_mut().all(|e| lift(e, source_cols.len(), &mut folds))
                && having.iter_mut().all(|e| lift(e, source_cols.len(), &mut folds));
            if ok {
                items = new_items;
                order_exprs = new_order;
            } else {
                folds.clear();
                having = s.having.clone();
            }
            ok
        };
        folds.iter_mut().for_each(|f| f.arg.iter_mut().for_each(|a| bind(a, &source_cols)));
        let mut group_cols = source_cols.clone();
        group_cols.extend(folds.iter().map(|_| Col { table: String::new(), name: String::new(), hidden: true }));
        // HAVING may name output columns by alias too: they follow the source columns, hidden behind them.
        let mut alias_cols = group_cols.clone();
        alias_cols.extend(items.iter().map(|(_, name)| Col { table: String::new(), name: name.clone(), hidden: true }));
        let emit = |db: &mut Database, env: &Env, out: &mut Vec<(Vec<Value>, Vec<Value>)>| -> Result<(), String> {
            let mut row = Vec::with_capacity(items.len());
            for (e, _) in &items {
                row.push(db.eval(e, env, params)?);
            }
            if let (Some(h), Some(_)) = (&having, env.group) {
                let mut both = env.row.to_vec();
                both.extend(row.iter().cloned());
                if db.truth(h, &Env { cols: &alias_cols, row: &both, group: env.group, outer: env.outer }, params)?
                    != Some(true)
                {
                    return Ok(());
                }
            }
            let mut keys = Vec::with_capacity(order_by.len());
            for (k, e) in order_exprs.iter().enumerate() {
                keys.push(match order_pos[k] {
                    Some(i) => row[i].clone(),
                    None => db.eval(e, env, params)?,
                });
            }
            out.push((row, keys));
            Ok(())
        };
        if folded {
            let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
            let mut groups: Vec<(Vec<Value>, Vec<Fold>)> = Vec::new();
            let mut key = Vec::new();
            self.stream(plan, params, outer, &mut |db, row| {
                key.clear();
                for e in &group_exprs {
                    let v = db.eval(e, &Env::new(&source_cols, row, outer), params)?;
                    encode_key(&mut key, &v);
                }
                let g = match index.get(&key) {
                    Some(&g) => g,
                    None => {
                        index.insert(key.clone(), groups.len());
                        groups.push((row.to_vec(), folds.iter().map(Fold::fresh).collect()));
                        groups.len() - 1
                    }
                };
                for fold in &mut groups[g].1 {
                    match &fold.arg {
                        Some(a) => {
                            let v = db.eval(a, &Env::new(&source_cols, row, outer), params)?;
                            fold.add(v);
                        }
                        None => fold.count += 1,
                    }
                }
                Ok(true)
            })?;
            if groups.is_empty() && s.group_by.is_empty() {
                groups.push((vec![Value::Null; source_cols.len()], folds.iter().map(Fold::fresh).collect()));
            }
            for (mut row, folds) in groups {
                row.extend(folds.into_iter().map(Fold::done));
                let env = Env { cols: &group_cols, row: &row, group: Some(&[]), outer };
                emit(self, &env, &mut out)?;
            }
        } else if grouped {
            let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
            let mut groups: Vec<Vec<Vec<Value>>> = Vec::new();
            self.stream(plan, params, outer, &mut |db, row| {
                let mut key = Vec::new();
                for e in &group_exprs {
                    encode_key(&mut key, &db.eval(e, &Env::new(&source_cols, row, outer), params)?);
                }
                match index.get(&key) {
                    Some(&g) => groups[g].push(row.to_vec()),
                    None => {
                        index.insert(key, groups.len());
                        groups.push(vec![row.to_vec()]);
                    }
                }
                Ok(true)
            })?;
            if groups.is_empty() && s.group_by.is_empty() {
                groups.push(Vec::new());
            }
            let empty = vec![Value::Null; source_cols.len()];
            for g in &groups {
                let env = Env { cols: &source_cols, row: g.first().unwrap_or(&empty), group: Some(g), outer };
                emit(self, &env, &mut out)?;
            }
        } else {
            let wanted_rows = if quick { offset.saturating_add(limit) } else { usize::MAX };
            if wanted_rows > 0 {
                self.stream(plan, params, outer, &mut |db, row| {
                    emit(db, &Env::new(&source_cols, row, outer), &mut out)?;
                    Ok(out.len() < wanted_rows)
                })?;
            }
        }
        if s.distinct {
            let mut seen = HashSet::new();
            out.retain(|(row, _)| seen.insert(row_key(row)));
        }
        if !order_by.is_empty() {
            sort_rows(&mut out, &order_by.iter().map(|o| o.1).collect::<Vec<_>>());
        }
        let rows = out.into_iter().skip(offset).take(limit).map(|(r, _)| r).collect();
        Ok(Relation {
            cols: items.into_iter().map(|(_, name)| Col { table: String::new(), name, hidden: false }).collect(),
            rows,
        })
    }
}
