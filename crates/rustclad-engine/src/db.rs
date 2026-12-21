//! The database: schema, transactions, and the statements that change data or definitions.
//!
//! Every statement outside `BEGIN` is its own transaction. Inside one, a failing statement is undone alone and
//! the transaction goes on, as in SQLite and MariaDB.

use crate::btree;
use crate::eval::Env;
use crate::pager::Pager;
use crate::parse::{
    ColumnDef, Conflict, Expr, ForeignAction, ForeignKey, InsertSource, Op, OrAction, SelectItem, Stmt, parse,
};
use crate::query::{Relation, table_cols};
use crate::value::{Affinity, Value, decode_into, decode_record, encode_key, encode_record, key_rowid, rowid_key};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

/// The result of a statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// Rows inserted, changed or deleted.
    pub affected: u64,
    /// What the statement was, PostgreSQL style: `SELECT 3`, `INSERT 0 1`, `CREATE TABLE`.
    pub tag: String,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub type_name: String,
    pub affinity: Affinity,
    pub not_null: bool,
    pub default: Option<Expr>,
    pub check: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    pub root: u32,
    /// The column that is the rowid (an integer primary key), if any.
    pub rowid: Option<usize>,
    pub primary: Vec<String>,
    pub checks: Vec<Expr>,
    pub foreign: Vec<ForeignKey>,
    /// The definition between the parentheses of CREATE TABLE.
    pub body: String,
}

impl Table {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn sql(&self) -> String {
        format!("CREATE TABLE {} ({})", quote(&self.name), self.body)
    }
}

#[derive(Clone, Debug)]
pub struct Index {
    pub name: String,
    pub table: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub root: u32,
    /// Made for a PRIMARY KEY or UNIQUE constraint; goes with its table.
    pub auto: bool,
}

impl Index {
    fn sql(&self) -> String {
        format!(
            "CREATE {}INDEX {} ON {} ({})",
            if self.unique { "UNIQUE " } else { "" },
            quote(&self.name),
            quote(&self.table),
            self.columns.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ")
        )
    }
}

pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

pub struct Database {
    pub pager: Pager,
    tables: HashMap<String, Rc<Table>>,
    indexes: HashMap<String, Rc<Index>>,
    /// Inside BEGIN ... COMMIT.
    explicit: bool,
    pub last_insert_id: i64,
    pub changes: u64,
    /// Filled with access lines while EXPLAIN runs.
    pub plan: Option<Vec<String>>,
    /// Lowercased column names the running SELECT reads; `None` reads them all.
    pub wanted: Option<Rc<HashSet<String>>>,
    parsed: HashMap<String, Rc<(Vec<Stmt>, usize)>>,
    pub extras: Vec<crate::sqlitefile::Object>,
}

impl Database {
    /// Opens or creates a database file.
    pub fn open(path: impl AsRef<Path>) -> Result<Database, String> {
        Database::with(Pager::open(Some(path.as_ref()))?)
    }

    /// A database in memory, gone when dropped.
    pub fn memory() -> Database {
        Database::with(Pager::open(None).expect("a memory pager opens")).expect("an empty schema loads")
    }

    fn with(pager: Pager) -> Result<Database, String> {
        let mut db = Database {
            pager,
            tables: HashMap::new(),
            indexes: HashMap::new(),
            explicit: false,
            last_insert_id: 0,
            changes: 0,
            plan: None,
            wanted: None,
            parsed: HashMap::new(),
            extras: Vec::new(),
        };
        db.load_schema()?;
        Ok(db)
    }

    pub fn in_transaction(&self) -> bool {
        self.explicit
    }

    pub fn table(&self, name: &str) -> Option<Rc<Table>> {
        self.tables.get(&lower(name)).cloned()
    }

    /// Table names, sorted.
    pub fn tables(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tables.values().map(|t| t.name.clone()).collect();
        names.sort();
        names
    }

    pub fn indexes_of(&self, table: &str) -> Vec<Rc<Index>> {
        let mut v: Vec<Rc<Index>> =
            self.indexes.values().filter(|i| i.table.eq_ignore_ascii_case(table)).cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// Runs every statement in `sql` and returns the last result.
    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Rows, String> {
        Ok(self.execute_all(sql, params)?.pop().unwrap_or_default())
    }

    /// Runs every statement in `sql`, returning each result; stops at the first error.
    pub fn execute_all(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Rows>, String> {
        let parsed = match self.parsed.get(sql) {
            Some(p) => p.clone(),
            None => {
                let p = Rc::new(parse(sql)?);
                if sql.len() <= 1024 {
                    if self.parsed.len() >= 128 {
                        self.parsed.clear();
                    }
                    self.parsed.insert(sql.to_string(), p.clone());
                }
                p
            }
        };
        let (stmts, needed) = (&parsed.0, parsed.1);
        if params.len() < needed {
            return Err(format!("the statement needs {needed} parameters, {} given", params.len()));
        }
        let mut out = Vec::with_capacity(stmts.len());
        for s in stmts {
            out.push(self.run(s, params)?);
        }
        Ok(out)
    }

    fn run(&mut self, s: &Stmt, params: &[Value]) -> Result<Rows, String> {
        match s {
            Stmt::Begin => {
                if self.explicit {
                    return Err("a transaction is already open".into());
                }
                self.pager.begin();
                self.explicit = true;
                Ok(tag("BEGIN"))
            }
            Stmt::Commit => {
                if !self.explicit {
                    return Ok(tag("COMMIT"));
                }
                self.explicit = false;
                if let Err(e) = self.pager.commit() {
                    self.pager.rollback();
                    self.load_schema()?;
                    return Err(e);
                }
                Ok(tag("COMMIT"))
            }
            Stmt::Rollback => {
                self.explicit = false;
                self.pager.rollback();
                self.load_schema()?;
                Ok(tag("ROLLBACK"))
            }
            Stmt::Select(_) | Stmt::Setting(_) | Stmt::ShowTables | Stmt::Explain(_) if !self.explicit => {
                self.statement(s, params)
            }
            _ if self.explicit => {
                self.pager.statement_begin();
                match self.statement(s, params) {
                    Ok(r) => {
                        self.pager.statement_end();
                        Ok(r)
                    }
                    Err(e) => {
                        self.pager.statement_undo();
                        self.load_schema()?;
                        Err(e)
                    }
                }
            }
            _ => {
                self.pager.begin();
                let r = self.statement(s, params).and_then(|r| self.pager.commit().map(|_| r));
                if r.is_err() {
                    self.pager.rollback();
                    self.load_schema()?;
                }
                r
            }
        }
    }

    fn statement(&mut self, s: &Stmt, params: &[Value]) -> Result<Rows, String> {
        match s {
            Stmt::Select(sel) => {
                let r = self.select(sel, params, None)?;
                let n = r.rows.len();
                Ok(Rows {
                    columns: r.cols.into_iter().map(|c| c.name).collect(),
                    rows: r.rows,
                    affected: 0,
                    tag: format!("SELECT {n}"),
                })
            }
            Stmt::Explain(inner) => {
                self.plan = Some(Vec::new());
                let r = match &**inner {
                    Stmt::Select(sel) => self.select(sel, params, None).map(|_| ()),
                    _ => Err("EXPLAIN works on SELECT".into()),
                };
                let lines = self.plan.take().unwrap_or_default();
                r?;
                Ok(Rows {
                    columns: vec!["detail".into()],
                    rows: lines.into_iter().map(|l| vec![Value::Text(l)]).collect(),
                    affected: 0,
                    tag: "EXPLAIN".into(),
                })
            }
            Stmt::Setting(_) => Ok(tag("SET")),
            Stmt::ShowTables => Ok(Rows {
                columns: vec!["name".into()],
                rows: self.tables().into_iter().map(|t| vec![Value::Text(t)]).collect(),
                affected: 0,
                tag: "SHOW".into(),
            }),
            Stmt::Vacuum => Err("VACUUM is not supported yet".into()),
            Stmt::CreateTable { name, if_not_exists, columns, primary, uniques, checks, foreign, body } => {
                self.create_table(name, *if_not_exists, columns, primary, uniques, checks, foreign, body)
            }
            Stmt::DropTable { name, if_exists } => self.drop_table(name, *if_exists),
            Stmt::CreateIndex { name, table, columns, unique, if_not_exists } => {
                if self.indexes.contains_key(&lower(name)) || self.tables.contains_key(&lower(name)) {
                    return if *if_not_exists {
                        Ok(tag("CREATE INDEX"))
                    } else {
                        Err(format!("{name} already exists"))
                    };
                }
                self.create_index(name, table, columns, *unique, false)?;
                Ok(tag("CREATE INDEX"))
            }
            Stmt::DropIndex { name, if_exists } => {
                let Some(idx) = self.indexes.get(&lower(name)).cloned() else {
                    return if *if_exists { Ok(tag("DROP INDEX")) } else { Err(format!("no such index: {name}")) };
                };
                if idx.auto {
                    return Err(format!("index {name} belongs to a constraint of {} and cannot be dropped", idx.table));
                }
                btree::clear(&mut self.pager, idx.root, true)?;
                self.schema_remove(&idx.name)?;
                self.indexes.remove(&lower(name));
                Ok(tag("DROP INDEX"))
            }
            Stmt::RenameTable { name, to } => self.rename_table(name, to),
            Stmt::AddColumn { table, column, text } => self.add_column(table, column, text),
            Stmt::Insert { table, columns, source, or, conflict, returning } => {
                self.insert(table, columns, source, *or, conflict.as_ref(), returning, params)
            }
            Stmt::Update { table, sets, filter, returning } => {
                self.update(table, sets, filter.as_ref(), returning, params)
            }
            Stmt::Delete { table, filter, returning } => self.delete(table, filter.as_ref(), returning, params),
            Stmt::Begin | Stmt::Commit | Stmt::Rollback => unreachable!("handled by run"),
        }
    }

    /// Schema.
    fn load_schema(&mut self) -> Result<(), String> {
        self.tables.clear();
        self.indexes.clear();
        for row in self.schema_rows()? {
            let (Value::Text(kind), Value::Text(name), Value::Int(root), Value::Text(sql)) =
                (&row[0], &row[1], &row[3], &row[4])
            else {
                return Err("corrupt schema entry".into());
            };
            let (stmts, _) = parse(sql).map_err(|e| format!("corrupt schema entry {name}: {e}"))?;
            match (kind.as_str(), stmts.into_iter().next()) {
                ("table", Some(Stmt::CreateTable { name, columns, primary, checks, foreign, body, .. })) => {
                    let (t, _) = build_table(&name, &columns, &primary, &checks, &foreign, &body, *root as u32)?;
                    self.tables.insert(lower(&t.name), Rc::new(t));
                }
                ("index" | "autoindex", Some(Stmt::CreateIndex { name, table, columns, unique, .. })) => {
                    self.indexes.insert(
                        lower(&name),
                        Rc::new(Index { name, table, columns, unique, root: *root as u32, auto: kind == "autoindex" }),
                    );
                }
                _ => return Err(format!("corrupt schema entry {name}")),
            }
        }
        Ok(())
    }

    /// Schema rows: type, name, table, root page, SQL.
    pub fn schema_rows(&mut self) -> Result<Vec<Vec<Value>>, String> {
        let root = self.pager.schema_root()?;
        let mut cursor = btree::seek(&mut self.pager, root, &[])?;
        let mut out = Vec::new();
        while let Some((_, v)) = cursor.next(&mut self.pager)? {
            let row = decode_record(&v)?;
            if row.len() != 5 {
                return Err("corrupt schema entry".into());
            }
            out.push(row);
        }
        Ok(out)
    }

    fn schema_key(name: &str) -> Vec<u8> {
        let mut k = Vec::new();
        encode_key(&mut k, &Value::Text(lower(name)));
        k
    }

    fn schema_put(&mut self, kind: &str, name: &str, table: &str, root: u32, sql: &str) -> Result<(), String> {
        let rec = encode_record(&[
            Value::Text(kind.into()),
            Value::Text(name.into()),
            Value::Text(table.into()),
            Value::Int(root as i64),
            Value::Text(sql.into()),
        ]);
        let sroot = self.pager.schema_root()?;
        btree::insert(&mut self.pager, sroot, &Self::schema_key(name), &rec)
    }

    fn schema_remove(&mut self, name: &str) -> Result<(), String> {
        let sroot = self.pager.schema_root()?;
        btree::delete(&mut self.pager, sroot, &Self::schema_key(name)).map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    fn create_table(
        &mut self,
        name: &str,
        if_not_exists: bool,
        columns: &[ColumnDef],
        primary: &[String],
        uniques: &[Vec<String>],
        checks: &[Expr],
        foreign: &[ForeignKey],
        body: &str,
    ) -> Result<Rows, String> {
        if self.tables.contains_key(&lower(name)) || self.indexes.contains_key(&lower(name)) {
            return if if_not_exists { Ok(tag("CREATE TABLE")) } else { Err(format!("table {name} already exists")) };
        }
        if matches!(lower(name).as_str(), "rustclad_master" | "sqlite_master" | "sqlite_schema") {
            return Err(format!("{name} is a reserved name"));
        }
        let root = btree::create(&mut self.pager)?;
        let (t, mut unique_sets) = build_table(name, columns, primary, checks, foreign, body, root)?;
        for u in uniques {
            for c in u {
                t.column(c).ok_or_else(|| format!("no such column: {c}"))?;
            }
            unique_sets.push(u.clone());
        }
        for fk in &t.foreign {
            for c in &fk.columns {
                t.column(c).ok_or_else(|| format!("no such column: {c}"))?;
            }
        }
        self.schema_put("table", &t.name, &t.name, root, &t.sql())?;
        let tname = t.name.clone();
        self.tables.insert(lower(&tname), Rc::new(t));
        for (k, cols) in unique_sets.iter().enumerate() {
            self.create_index(&format!("{tname}_key{}", k + 1), &tname, cols, true, true)?;
        }
        Ok(tag("CREATE TABLE"))
    }

    fn create_index(
        &mut self,
        name: &str,
        table: &str,
        columns: &[String],
        unique: bool,
        auto: bool,
    ) -> Result<(), String> {
        let t = self.table(table).ok_or_else(|| format!("no such table: {table}"))?;
        let mut cis = Vec::new();
        for c in columns {
            cis.push(t.column(c).ok_or_else(|| format!("no such column: {c}"))?);
        }
        let root = btree::create(&mut self.pager)?;
        let idx = Index {
            name: name.to_string(),
            table: t.name.clone(),
            columns: cis.iter().map(|&i| t.columns[i].name.clone()).collect(),
            unique,
            root,
            auto,
        };
        // Fill from the rows already there, in key order when no uniqueness check needs row order.
        let mut pending = Vec::new();
        let keep: Vec<bool> = (0..t.columns.len()).map(|i| cis.contains(&i)).collect();
        let (mut key, mut record, mut row) = (Vec::new(), Vec::new(), Vec::new());
        let mut cursor = btree::seek(&mut self.pager, t.root, &[])?;
        while cursor.next_into(&mut self.pager, &mut key, &mut record)? {
            let id = key_rowid(&key);
            self.read_into(&t, id, &record, &keep, &mut row)?;
            let vals: Vec<&Value> = cis.iter().map(|&i| &row[i]).collect();
            if unique && !vals.iter().any(|v| v.is_null()) && self.index_conflict(&idx, &vals, None)?.is_some() {
                return Err(format!("UNIQUE constraint failed: {}.{}", t.name, idx.columns.join(", ")));
            }
            if unique {
                btree::insert(&mut self.pager, root, &index_key(&vals, id), &[])?;
            } else {
                pending.push(index_key(&vals, id));
            }
        }
        pending.sort_unstable();
        for key in pending {
            btree::insert(&mut self.pager, root, &key, &[])?;
        }
        self.schema_put(if auto { "autoindex" } else { "index" }, name, &t.name, root, &idx.sql())?;
        self.indexes.insert(lower(name), Rc::new(idx));
        Ok(())
    }

    fn drop_table(&mut self, name: &str, if_exists: bool) -> Result<Rows, String> {
        let Some(t) = self.table(name) else {
            return if if_exists { Ok(tag("DROP TABLE")) } else { Err(format!("no such table: {name}")) };
        };
        for idx in self.indexes_of(&t.name) {
            btree::clear(&mut self.pager, idx.root, true)?;
            self.schema_remove(&idx.name)?;
            self.indexes.remove(&lower(&idx.name));
        }
        btree::clear(&mut self.pager, t.root, true)?;
        self.schema_remove(&t.name)?;
        self.tables.remove(&lower(&t.name));
        Ok(tag("DROP TABLE"))
    }

    fn rename_table(&mut self, name: &str, to: &str) -> Result<Rows, String> {
        let t = self.table(name).ok_or_else(|| format!("no such table: {name}"))?;
        if self.tables.contains_key(&lower(to)) || self.indexes.contains_key(&lower(to)) {
            return Err(format!("{to} already exists"));
        }
        let mut renamed = (*t).clone();
        renamed.name = to.to_string();
        self.schema_remove(&t.name)?;
        self.schema_put("table", to, to, renamed.root, &renamed.sql())?;
        self.tables.remove(&lower(&t.name));
        self.tables.insert(lower(to), Rc::new(renamed));
        for idx in self.indexes_of(&t.name) {
            let mut i = (*idx).clone();
            i.table = to.to_string();
            self.schema_put(if i.auto { "autoindex" } else { "index" }, &i.name, to, i.root, &i.sql())?;
            self.indexes.insert(lower(&i.name), Rc::new(i));
        }
        Ok(tag("ALTER TABLE"))
    }

    fn add_column(&mut self, table: &str, column: &ColumnDef, text: &str) -> Result<Rows, String> {
        let t = self.table(table).ok_or_else(|| format!("no such table: {table}"))?;
        if t.column(&column.name).is_some() {
            return Err(format!("duplicate column name: {}", column.name));
        }
        if column.primary || column.unique {
            return Err("ADD COLUMN cannot add a PRIMARY KEY or UNIQUE column".into());
        }
        if column.not_null && column.default.is_none() && !self.table_rows(&t, &[])?.is_empty() {
            return Err("cannot add a NOT NULL column without a default to a table with rows".into());
        }
        let mut changed = (*t).clone();
        changed.columns.push(column_from(column));
        if let Some(fk) = &column.references {
            changed.foreign.push(fk.clone());
        }
        changed.body = format!("{}, {text}", changed.body);
        self.schema_put("table", &changed.name, &changed.name, changed.root, &changed.sql())?;
        self.tables.insert(lower(&changed.name), Rc::new(changed));
        Ok(tag("ALTER TABLE"))
    }

    /// Rows.
    /// A stored row as values of every column: missing trailing columns (added later) take their defaults, and
    /// the rowid column its rowid. The hidden rowid comes last.
    pub fn read_row(&mut self, t: &Table, id: i64, record: &[u8]) -> Result<Vec<Value>, String> {
        self.read_columns(t, id, record, &[])
    }

    pub fn read_columns(&mut self, t: &Table, id: i64, record: &[u8], keep: &[bool]) -> Result<Vec<Value>, String> {
        let mut row = Vec::new();
        self.read_into(t, id, record, keep, &mut row)?;
        Ok(row)
    }

    pub fn read_into(
        &mut self,
        t: &Table,
        id: i64,
        record: &[u8],
        keep: &[bool],
        row: &mut Vec<Value>,
    ) -> Result<(), String> {
        decode_into(record, keep, row)?;
        row.truncate(t.columns.len());
        while row.len() < t.columns.len() {
            let c = &t.columns[row.len()];
            let v = match &c.default {
                Some(d) => self.eval(d, &Env::EMPTY, &[])?,
                None => Value::Null,
            };
            row.push(v);
        }
        if let Some(r) = t.rowid {
            row[r] = Value::Int(id);
        }
        row.push(Value::Int(id));
        Ok(())
    }

    /// The first row of the index with these key values, other than `except`.
    fn index_conflict(&mut self, idx: &Index, vals: &[&Value], except: Option<i64>) -> Result<Option<i64>, String> {
        let mut prefix = Vec::new();
        for v in vals {
            encode_key(&mut prefix, v);
        }
        let mut cursor = btree::seek(&mut self.pager, idx.root, &prefix)?;
        while let Some(k) = cursor.next_key(&mut self.pager)? {
            if !k.starts_with(&prefix) || k.len() != prefix.len() + 8 {
                return Ok(None);
            }
            let id = key_rowid(&k);
            if Some(id) != except {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Rows that `row` (to be stored as `id`) would collide with: the rowid, then each unique index.
    fn conflicts(
        &mut self,
        t: &Table,
        row: &[Value],
        id: i64,
        except: Option<i64>,
    ) -> Result<Vec<(String, i64)>, String> {
        let mut out = Vec::new();
        if Some(id) != except && btree::get(&mut self.pager, t.root, &rowid_key(id))?.is_some() {
            let what = t.rowid.map_or("rowid".to_string(), |r| t.columns[r].name.clone());
            out.push((format!("{}.{what}", t.name), id));
        }
        for idx in self.indexes_of(&t.name).into_iter().filter(|i| i.unique) {
            let vals: Vec<&Value> =
                idx.columns.iter().map(|c| &row[t.column(c).expect("index columns exist")]).collect();
            if vals.iter().any(|v| v.is_null()) {
                continue;
            }
            if let Some(other) = self.index_conflict(&idx, &vals, except)?
                && !out.iter().any(|(_, o)| *o == other)
            {
                out.push((format!("{}.{}", t.name, idx.columns.join(", ")), other));
            }
        }
        Ok(out)
    }

    /// Checks NOT NULL, CHECK and the row's foreign keys.
    fn check_row(&mut self, t: &Table, row: &[Value], params: &[Value]) -> Result<(), String> {
        for (i, c) in t.columns.iter().enumerate() {
            if c.not_null && row[i].is_null() && t.rowid != Some(i) {
                return Err(format!("NOT NULL constraint failed: {}.{}", t.name, c.name));
            }
        }
        let checked = !t.checks.is_empty() || t.columns.iter().any(|c| c.check.is_some());
        let cols = if checked { table_cols(t, &t.name) } else { Vec::new() };
        let env = Env::new(&cols, row, None);
        for (check, what) in t
            .columns
            .iter()
            .filter_map(|c| c.check.as_ref().map(|e| (e, c.name.clone())))
            .chain(t.checks.iter().map(|e| (e, t.name.clone())))
        {
            if self.truth(check, &env, params)? == Some(false) {
                return Err(format!("CHECK constraint failed: {what}"));
            }
        }
        for fk in &t.foreign {
            let vals: Vec<Value> =
                fk.columns.iter().map(|c| row[t.column(c).expect("checked at create")].clone()).collect();
            if vals.iter().any(Value::is_null) {
                continue;
            }
            let parent =
                self.table(&fk.table).ok_or_else(|| format!("FOREIGN KEY constraint failed: no table {}", fk.table))?;
            // A row referring to itself (same table, same key) is fine before it exists.
            let targets = parent_columns(&parent, fk)?;
            if parent.name.eq_ignore_ascii_case(&t.name)
                && targets.iter().zip(&vals).all(|(&ti, v)| row[ti].compare(v) == Some(std::cmp::Ordering::Equal))
            {
                continue;
            }
            let eqs: Vec<(usize, Vec<Value>)> = targets.into_iter().zip(vals).map(|(i, v)| (i, vec![v])).collect();
            if self
                .table_rows(&parent, &eqs)?
                .iter()
                .all(|r| !eqs.iter().all(|(i, v)| r[*i].compare(&v[0]) == Some(std::cmp::Ordering::Equal)))
            {
                return Err(format!(
                    "FOREIGN KEY constraint failed: {}({}) references {}",
                    t.name,
                    fk.columns.join(", "),
                    fk.table
                ));
            }
        }
        Ok(())
    }

    fn write_record(&mut self, t: &Table, id: i64, row: &[Value]) -> Result<(), String> {
        let mut stored = row[..t.columns.len()].to_vec();
        if let Some(r) = t.rowid {
            stored[r] = Value::Null;
        }
        btree::insert(&mut self.pager, t.root, &rowid_key(id), &encode_record(&stored))
    }

    fn write_row(&mut self, t: &Table, id: i64, row: &[Value]) -> Result<(), String> {
        self.write_record(t, id, row)?;
        for idx in self.indexes.values().filter(|i| i.table.eq_ignore_ascii_case(&t.name)) {
            let vals: Vec<&Value> =
                idx.columns.iter().map(|c| &row[t.column(c).expect("index columns exist")]).collect();
            btree::insert(&mut self.pager, idx.root, &index_key(&vals, id), &[])?;
        }
        Ok(())
    }

    fn erase_row(&mut self, t: &Table, id: i64, row: &[Value]) -> Result<(), String> {
        // Borrowed in place: `indexes_of` clones and sorts, and the order of erasing does not matter.
        for idx in self.indexes.values().filter(|i| i.table.eq_ignore_ascii_case(&t.name)) {
            let vals: Vec<&Value> =
                idx.columns.iter().map(|c| &row[t.column(c).expect("index columns exist")]).collect();
            btree::delete(&mut self.pager, idx.root, &index_key(&vals, id))?;
        }
        btree::delete(&mut self.pager, t.root, &rowid_key(id))?;
        Ok(())
    }

    /// Tables with foreign keys into `parent`.
    fn referencing(&self, parent: &str) -> Vec<(Rc<Table>, ForeignKey)> {
        self.tables
            .values()
            .flat_map(|t| {
                t.foreign.iter().filter(|f| f.table.eq_ignore_ascii_case(parent)).map(move |f| (t.clone(), f.clone()))
            })
            .collect()
    }

    /// Deletes one row, applying the ON DELETE actions of rows that refer to it.
    fn delete_row(&mut self, t: &Table, id: i64, row: &[Value], depth: usize) -> Result<(), String> {
        if depth > 64 {
            return Err("foreign key cascade too deep".into());
        }
        self.erase_row(t, id, row)?;
        for (child, fk) in self.referencing(&t.name) {
            let targets = parent_columns(t, &fk)?;
            let vals: Vec<Value> = targets.iter().map(|&i| row[i].clone()).collect();
            if vals.iter().any(Value::is_null) {
                continue;
            }
            let cis: Vec<usize> = fk.columns.iter().map(|c| child.column(c).expect("checked at create")).collect();
            let eqs: Vec<(usize, Vec<Value>)> = cis.iter().zip(&vals).map(|(&i, v)| (i, vec![v.clone()])).collect();
            let hits: Vec<Vec<Value>> = self
                .table_rows(&child, &eqs)?
                .into_iter()
                .filter(|r| cis.iter().zip(&vals).all(|(&i, v)| r[i].compare(v) == Some(std::cmp::Ordering::Equal)))
                .collect();
            for r in hits {
                let cid = match r.last() {
                    Some(Value::Int(i)) => *i,
                    _ => continue,
                };
                match fk.on_delete {
                    ForeignAction::Cascade => {
                        // It may be gone already through another path.
                        if btree::get(&mut self.pager, child.root, &rowid_key(cid))?.is_some() {
                            self.delete_row(&child, cid, &r, depth + 1)?;
                        }
                    }
                    ForeignAction::SetNull => {
                        let mut new = r.clone();
                        for &i in &cis {
                            new[i] = Value::Null;
                        }
                        self.erase_row(&child, cid, &r)?;
                        self.write_row(&child, cid, &new)?;
                    }
                    ForeignAction::NoAction | ForeignAction::Restrict => {
                        return Err(format!("FOREIGN KEY constraint failed: {} rows refer to {}", child.name, t.name));
                    }
                }
            }
        }
        Ok(())
    }

    fn next_rowid(&mut self, t: &Table) -> Result<i64, String> {
        match btree::last_key(&mut self.pager, t.root)? {
            Some(k) => key_rowid(&k).checked_add(1).ok_or_else(|| "rowids are exhausted".to_string()),
            None => Ok(1),
        }
    }

    fn returning(
        &mut self,
        t: &Table,
        items: &[SelectItem],
        row: &[Value],
        params: &[Value],
        out: &mut Rows,
    ) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        let cols = table_cols(t, &t.name);
        let env = Env::new(&cols, row, None);
        let mut values = Vec::new();
        let mut names = Vec::new();
        for item in items {
            match item {
                SelectItem::All | SelectItem::TableAll(_) => {
                    for (i, c) in t.columns.iter().enumerate() {
                        names.push(c.name.clone());
                        values.push(row[i].clone());
                    }
                }
                SelectItem::Expr(e, alias) => {
                    names.push(alias.clone().unwrap_or_else(|| match e {
                        Expr::Column(_, n) => n.clone(),
                        _ => "?column?".into(),
                    }));
                    values.push(self.eval(e, &env, params)?);
                }
            }
        }
        out.columns = names;
        out.rows.push(values);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        &mut self,
        table: &str,
        columns: &[String],
        source: &InsertSource,
        or: OrAction,
        conflict: Option<&(Vec<String>, Conflict)>,
        returning: &[SelectItem],
        params: &[Value],
    ) -> Result<Rows, String> {
        let t = self.table(table).ok_or_else(|| format!("no such table: {table}"))?;
        let targets: Vec<usize> = if columns.is_empty() {
            (0..t.columns.len()).collect()
        } else {
            columns
                .iter()
                .map(|c| t.column(c).ok_or_else(|| format!("table {} has no column named {c}", t.name)))
                .collect::<Result<_, _>>()?
        };
        let rows: Vec<Vec<Value>> = match source {
            InsertSource::Defaults => vec![Vec::new()],
            InsertSource::Values(rows) => {
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    let mut vals = Vec::with_capacity(r.len());
                    for e in r {
                        vals.push(self.eval(e, &Env::EMPTY, params)?);
                    }
                    out.push(vals);
                }
                out
            }
            InsertSource::Select(s) => self.select(s, params, None)?.rows,
        };
        let mut result = Rows::default();
        for vals in rows {
            if !matches!(source, InsertSource::Defaults) && vals.len() != targets.len() {
                return Err(format!("{} values for {} columns", vals.len(), targets.len()));
            }
            let mut row = vec![None; t.columns.len()];
            for (&ci, v) in targets.iter().zip(vals) {
                row[ci] = Some(v);
            }
            let mut full = Vec::with_capacity(t.columns.len() + 1);
            for (i, c) in t.columns.iter().enumerate() {
                let v = match row[i].take() {
                    Some(v) => v,
                    None => match &c.default {
                        Some(d) => self.eval(d, &Env::EMPTY, params)?,
                        None => Value::Null,
                    },
                };
                full.push(c.affinity.apply(v));
            }
            let id = match t.rowid.map(|r| full[r].clone()) {
                Some(Value::Null) | None => self.next_rowid(&t)?,
                Some(Value::Int(i)) => i,
                Some(other) => {
                    return Err(format!(
                        "datatype mismatch: {} must be an integer, got {}",
                        t.columns[t.rowid.expect("some")].name,
                        other.type_name()
                    ));
                }
            };
            if let Some(r) = t.rowid {
                full[r] = Value::Int(id);
            }
            full.push(Value::Int(id));
            self.check_row(&t, &full, params)?;
            let clashes = self.conflicts(&t, &full, id, None)?;
            if let Some((what, other)) = clashes.first().cloned() {
                match (or, conflict) {
                    (OrAction::Ignore, _) | (_, Some((_, Conflict::Nothing))) => continue,
                    (OrAction::Replace, _) => {
                        for (_, o) in &clashes {
                            if let Some(rec) = btree::get(&mut self.pager, t.root, &rowid_key(*o))? {
                                let old = self.read_row(&t, *o, &rec)?;
                                self.delete_row(&t, *o, &old, 0)?;
                            }
                        }
                    }
                    (_, Some((_, Conflict::Update(sets, filter)))) => {
                        let rec = btree::get(&mut self.pager, t.root, &rowid_key(other))?
                            .ok_or("conflicting row vanished")?;
                        let old = self.read_row(&t, other, &rec)?;
                        let mut cols = table_cols(&t, &t.name);
                        cols.extend(table_cols(&t, "excluded"));
                        let mut both = old.clone();
                        both.extend(full.iter().cloned());
                        let env = Env::new(&cols, &both, None);
                        if let Some(f) = filter
                            && self.truth(f, &env, params)? != Some(true)
                        {
                            continue;
                        }
                        let mut new = old.clone();
                        for (name, e) in sets {
                            let ci = t.column(name).ok_or_else(|| format!("no such column: {name}"))?;
                            new[ci] = t.columns[ci].affinity.apply(self.eval(e, &env, params)?);
                        }
                        let nid = self.update_row(&t, other, &old, new, params)?;
                        result.affected += 1;
                        self.last_insert_id = nid;
                        let rec =
                            btree::get(&mut self.pager, t.root, &rowid_key(nid))?.ok_or("updated row vanished")?;
                        let now = self.read_row(&t, nid, &rec)?;
                        self.returning(&t, returning, &now, params, &mut result)?;
                        continue;
                    }
                    _ => return Err(format!("UNIQUE constraint failed: {what}")),
                }
            }
            self.write_row(&t, id, &full)?;
            self.last_insert_id = id;
            result.affected += 1;
            self.returning(&t, returning, &full, params, &mut result)?;
        }
        self.changes = result.affected;
        result.tag = format!("INSERT 0 {}", result.affected);
        Ok(result)
    }

    /// Replaces a row (its rowid may change); returns the rowid it is stored under.
    fn update_row(
        &mut self,
        t: &Table,
        id: i64,
        old: &[Value],
        mut new: Vec<Value>,
        params: &[Value],
    ) -> Result<i64, String> {
        let nid = match t.rowid.map(|r| new[r].clone()) {
            Some(Value::Int(i)) => i,
            Some(Value::Null) | None => id,
            Some(other) => {
                return Err(format!(
                    "datatype mismatch: {} must be an integer, got {}",
                    t.columns[t.rowid.expect("some")].name,
                    other.type_name()
                ));
            }
        };
        if let Some(r) = t.rowid {
            new[r] = Value::Int(nid);
        }
        let last = new.len() - 1;
        new[last] = Value::Int(nid);
        self.check_row(t, &new, params)?;
        let keys_same = nid == id
            && self.indexes_of(&t.name).iter().all(|idx| {
                let key = |row: &[Value]| {
                    let vals: Vec<&Value> =
                        idx.columns.iter().map(|c| &row[t.column(c).expect("index columns exist")]).collect();
                    index_key(&vals, id)
                };
                idx.columns.iter().all(|c| {
                    let i = t.column(c).expect("index columns exist");
                    old[i] == new[i]
                }) || key(old) == key(&new)
            });
        if !keys_same && let Some((what, _)) = self.conflicts(t, &new, nid, Some(id))?.first() {
            return Err(format!("UNIQUE constraint failed: {what}"));
        }
        // A key other rows refer to may not change under them.
        for (child, fk) in self.referencing(&t.name) {
            let targets = parent_columns(t, &fk)?;
            if targets.iter().any(|&i| old[i].compare(&new[i]) != Some(std::cmp::Ordering::Equal)) {
                let vals: Vec<Value> = targets.iter().map(|&i| old[i].clone()).collect();
                if vals.iter().any(Value::is_null) {
                    continue;
                }
                let cis: Vec<usize> = fk.columns.iter().map(|c| child.column(c).expect("checked at create")).collect();
                let eqs: Vec<(usize, Vec<Value>)> = cis.iter().zip(&vals).map(|(&i, v)| (i, vec![v.clone()])).collect();
                let referenced = self
                    .table_rows(&child, &eqs)?
                    .iter()
                    .any(|r| r.last() != Some(&Value::Int(id)) || !child.name.eq_ignore_ascii_case(&t.name));
                if referenced {
                    return Err(format!(
                        "FOREIGN KEY constraint failed: {} rows refer to the old key of {}",
                        child.name, t.name
                    ));
                }
            }
        }
        if keys_same {
            self.write_record(t, id, &new)?;
        } else {
            self.erase_row(t, id, old)?;
            self.write_row(t, nid, &new)?;
        }
        Ok(nid)
    }

    /// The rows a WHERE picks, with their rowids, using the same access paths as SELECT.
    fn targets(&mut self, t: &Table, filter: Option<&Expr>, params: &[Value]) -> Result<Vec<Vec<Value>>, String> {
        if let Some(Expr::Binary(Op::Eq, a, b)) = filter
            && let Expr::Column(None, name) = &**a
            && matches!(&**b, Expr::Lit(_) | Expr::Param(_))
            && t.rowid.is_some_and(|r| t.columns[r].name.eq_ignore_ascii_case(name))
            && let Value::Int(id) = self.eval(b, &Env::EMPTY, params)?
        {
            return match btree::get(&mut self.pager, t.root, &rowid_key(id))? {
                Some(record) => Ok(vec![self.read_columns(t, id, &record, &[])?]),
                None => Ok(Vec::new()),
            };
        }
        // The FROM stage keeps the hidden rowid, which the projection would drop.
        let s = crate::parse::Select {
            distinct: false,
            items: vec![SelectItem::All],
            from: Some(crate::parse::TableRef { source: crate::parse::Source::Table(t.name.clone()), alias: None }),
            joins: Vec::new(),
            filter: filter.cloned(),
            group_by: Vec::new(),
            having: None,
            compound: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None,
        };
        // `rowid = value`, the usual single-row write, needs no plan.
        let rel: Relation = self.from(&s, params, None)?;
        Ok(rel.rows)
    }

    fn update(
        &mut self,
        table: &str,
        sets: &[(String, Expr)],
        filter: Option<&Expr>,
        returning: &[SelectItem],
        params: &[Value],
    ) -> Result<Rows, String> {
        let t = self.table(table).ok_or_else(|| format!("no such table: {table}"))?;
        let mut cis = Vec::with_capacity(sets.len());
        for (name, _) in sets {
            cis.push(t.column(name).ok_or_else(|| format!("no such column: {name}"))?);
        }
        let cols = table_cols(&t, &t.name);
        let mut result = Rows::default();
        for old in self.targets(&t, filter, params)? {
            let id = match old.last() {
                Some(Value::Int(i)) => *i,
                _ => return Err("corrupt row".into()),
            };
            let env = Env::new(&cols, &old, None);
            let mut new = old.clone();
            for ((_, e), &ci) in sets.iter().zip(&cis) {
                new[ci] = t.columns[ci].affinity.apply(self.eval(e, &env, params)?);
            }
            result.affected += 1;
            if returning.is_empty() {
                self.update_row(&t, id, &old, new, params)?;
                continue;
            }
            let nid = self.update_row(&t, id, &old, new.clone(), params)?;
            if let Some(r) = t.rowid {
                new[r] = Value::Int(nid);
            }
            let last = new.len() - 1;
            new[last] = Value::Int(nid);
            self.returning(&t, returning, &new, params, &mut result)?;
        }
        self.changes = result.affected;
        result.tag = format!("UPDATE {}", result.affected);
        Ok(result)
    }

    fn delete(
        &mut self,
        table: &str,
        filter: Option<&Expr>,
        returning: &[SelectItem],
        params: &[Value],
    ) -> Result<Rows, String> {
        let t = self.table(table).ok_or_else(|| format!("no such table: {table}"))?;
        let mut result = Rows::default();
        for row in self.targets(&t, filter, params)? {
            let id = match row.last() {
                Some(Value::Int(i)) => *i,
                _ => return Err("corrupt row".into()),
            };
            // A cascade from an earlier row may have taken it already.
            if btree::get(&mut self.pager, t.root, &rowid_key(id))?.is_none() {
                continue;
            }
            self.delete_row(&t, id, &row, 0)?;
            result.affected += 1;
            self.returning(&t, returning, &row, params, &mut result)?;
        }
        self.changes = result.affected;
        result.tag = format!("DELETE {}", result.affected);
        Ok(result)
    }
}

fn tag(t: &str) -> Rows {
    Rows { tag: t.into(), ..Default::default() }
}

fn index_key(vals: &[&Value], id: i64) -> Vec<u8> {
    // Room for numbers and short text without growing.
    let mut k = Vec::with_capacity(32);
    for v in vals {
        encode_key(&mut k, v);
    }
    k.extend_from_slice(&rowid_key(id));
    k
}

/// The parent columns a foreign key points at: those named, else the parent's primary key.
fn parent_columns(parent: &Table, fk: &ForeignKey) -> Result<Vec<usize>, String> {
    let names: Vec<String> = if fk.targets.is_empty() {
        match parent.rowid {
            Some(r) => vec![parent.columns[r].name.clone()],
            None => parent.primary.clone(),
        }
    } else {
        fk.targets.clone()
    };
    if names.len() != fk.columns.len() {
        return Err(format!("foreign key to {} does not match its key", parent.name));
    }
    names.iter().map(|n| parent.column(n).ok_or_else(|| format!("no such column: {}.{n}", parent.name))).collect()
}

fn column_from(c: &ColumnDef) -> Column {
    Column {
        name: c.name.clone(),
        type_name: c.type_name.clone(),
        affinity: Affinity::of(&c.type_name),
        not_null: c.not_null || c.primary,
        default: c.default.clone(),
        check: c.check.clone(),
    }
}

/// A table from its definition, and the column sets that need unique indexes.
#[allow(clippy::type_complexity)]
fn build_table(
    name: &str,
    columns: &[ColumnDef],
    primary: &[String],
    checks: &[Expr],
    foreign: &[ForeignKey],
    body: &str,
    root: u32,
) -> Result<(Table, Vec<Vec<String>>), String> {
    if columns.is_empty() {
        return Err("a table needs at least one column".into());
    }
    let mut cols: Vec<Column> = Vec::with_capacity(columns.len());
    for c in columns {
        if cols.iter().any(|x| x.name.eq_ignore_ascii_case(&c.name)) {
            return Err(format!("duplicate column name: {}", c.name));
        }
        cols.push(column_from(c));
    }
    let inline: Vec<&ColumnDef> = columns.iter().filter(|c| c.primary).collect();
    if inline.len() > 1 || (!inline.is_empty() && !primary.is_empty()) {
        return Err(format!("table {name} has more than one primary key"));
    }
    let pk: Vec<String> =
        if primary.is_empty() { inline.iter().map(|c| c.name.clone()).collect() } else { primary.to_vec() };
    let find = |cols: &[Column], n: &str| {
        cols.iter().position(|c| c.name.eq_ignore_ascii_case(n)).ok_or_else(|| format!("no such column: {n}"))
    };
    let mut rowid = None;
    let mut uniques = Vec::new();
    if pk.len() == 1 && cols[find(&cols, &pk[0])?].affinity == Affinity::Integer {
        rowid = Some(find(&cols, &pk[0])?);
    } else if !pk.is_empty() {
        for n in &pk {
            let i = find(&cols, n)?;
            cols[i].not_null = true;
        }
        uniques.push(pk.clone());
    }
    for c in columns.iter().filter(|c| c.unique && !(c.primary && rowid.is_some())) {
        uniques.push(vec![c.name.clone()]);
    }
    let mut fks: Vec<ForeignKey> = columns.iter().filter_map(|c| c.references.clone()).collect();
    fks.extend(foreign.iter().cloned());
    let primary = pk.iter().map(|n| cols[find(&cols, n).expect("checked")].name.clone()).collect();
    Ok((
        Table {
            name: name.to_string(),
            columns: cols,
            root,
            rowid,
            primary,
            checks: checks.to_vec(),
            foreign: fks,
            body: body.to_string(),
        },
        uniques,
    ))
}

impl Database {
    pub fn import_sqlite(path: &Path) -> Result<Database, String> {
        let image = crate::sqlitefile::Image::open(path)?;
        let objects = image.objects()?;
        let mut db = Database::memory();
        let mut indexes = Vec::new();
        db.execute("BEGIN", &[])?;
        for o in objects {
            let Some(sql) = o.sql.clone() else { continue };
            match o.kind.as_str() {
                "table" => {
                    let up = sql.to_ascii_uppercase();
                    if up.contains("WITHOUT ROWID") || up.contains("VIRTUAL TABLE") {
                        return Err(format!(
                            "table {} is WITHOUT ROWID or virtual, which this engine does not read",
                            o.name
                        ));
                    }
                    if o.name.starts_with("sqlite_") && o.name != "sqlite_sequence" {
                        continue;
                    }
                    db.execute(&sql, &[]).map_err(|e| format!("table {}: {e}", o.name))?;
                    let rows = image.rows(o.root)?;
                    db.load_rows(&o.name, rows)?;
                }
                "index" => indexes.push((o.name, sql)),
                _ => db.extras.push(o),
            }
        }
        for (name, sql) in indexes {
            db.execute(&sql, &[]).map_err(|e| format!("index {name}: {e}"))?;
        }
        db.execute("COMMIT", &[])?;
        Ok(db)
    }

    fn load_rows(&mut self, name: &str, rows: Vec<(i64, Vec<Value>)>) -> Result<(), String> {
        let t = self.table(name).ok_or("the table vanished")?;
        if t.columns.is_empty() {
            return Ok(());
        }
        let cols: Vec<String> = t.columns.iter().map(|c| quote(&c.name)).collect();
        let marks: Vec<String> = (1..=cols.len()).map(|i| format!("${i}")).collect();
        let sql = format!("INSERT INTO {} ({}) VALUES ({})", quote(&t.name), cols.join(", "), marks.join(", "));
        for (id, mut vals) in rows {
            vals.resize(cols.len(), Value::Null);
            if let Some(r) = t.rowid {
                vals[r] = Value::Int(id);
            }
            self.execute(&sql, &vals).map_err(|e| format!("table {name}: {e}"))?;
        }
        Ok(())
    }

    pub fn export_sqlite(&mut self, path: &Path) -> Result<(), String> {
        use crate::sqlitefile::{Content, Item, sort_index_entries, write};
        let mut items = Vec::new();
        let mut later = Vec::new();
        for name in self.tables() {
            let t = self.table(&name).ok_or("the table vanished")?;
            let indexes = self.indexes_of(&t.name);
            if !indexes.is_empty() && t.body.to_ascii_uppercase().contains("COLLATE") {
                return Err(format!(
                    "table {} declares a collation and has indexes; their order cannot be written in the SQLite file yet",
                    t.name
                ));
            }
            let mut full_rows: Vec<(i64, Vec<Value>)> = Vec::new();
            for mut row in self.table_rows(&t, &[])? {
                match row.pop() {
                    Some(Value::Int(id)) => full_rows.push((id, row)),
                    _ => return Err("corrupt row".into()),
                }
            }
            full_rows.sort_by_key(|r| r.0);
            let mut stored = full_rows.clone();
            if let Some(r) = t.rowid {
                for (_, v) in stored.iter_mut() {
                    v[r] = Value::Null;
                }
            }
            items.push(Item {
                kind: "table".into(),
                name: t.name.clone(),
                table: t.name.clone(),
                sql: Some(t.sql()),
                content: Content::Table(stored),
            });
            let mut auto = 0;
            for idx in indexes {
                let cis: Vec<usize> = idx
                    .columns
                    .iter()
                    .map(|c| t.column(c).ok_or_else(|| format!("no such column: {c}")))
                    .collect::<Result<_, _>>()?;
                let mut entries: Vec<Vec<Value>> = full_rows
                    .iter()
                    .map(|(id, v)| {
                        let mut e: Vec<Value> = cis.iter().map(|&i| v[i].clone()).collect();
                        e.push(Value::Int(*id));
                        e
                    })
                    .collect();
                sort_index_entries(&mut entries);
                let (name, sql) = if idx.auto {
                    auto += 1;
                    (format!("sqlite_autoindex_{}_{auto}", t.name), None)
                } else {
                    (idx.name.clone(), Some(idx.sql()))
                };
                later.push(Item {
                    kind: "index".into(),
                    name,
                    table: t.name.clone(),
                    sql,
                    content: Content::Index(entries),
                });
            }
        }
        items.extend(later);
        for o in &self.extras {
            items.push(Item {
                kind: o.kind.clone(),
                name: o.name.clone(),
                table: o.table.clone(),
                sql: o.sql.clone(),
                content: Content::None,
            });
        }
        write(path, items)
    }
}
