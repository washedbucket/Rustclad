//! `Studio` wraps one Rustclad `Database` and offers what a console needs: `tables()` (names, columns, row counts), `page` and `select` (rows, optionally filtered by one column), `run` (several SQL statements), `insert`, `update`, `delete` (always by one key column, with bound parameters), `dump` (the whole project as SQL, tables then rows then indexes) and `restore`. Table and column names are quoted with `quote`; values are never put into SQL text except by `dump`, which escapes them. Table names are checked against the schema before use.

use rustclad::{Database, Rows, Value};
use std::path::Path;

pub struct ColumnInfo {
    pub name: String,
    pub type_name: String,
    pub not_null: bool,
    pub primary: bool,
}

pub struct TableInfo {
    pub name: String,
    pub columns: Vec<ColumnInfo>,
    pub rows: i64,
}

pub struct Studio {
    db: Database,
}

pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl Studio {
    pub fn open(path: &Path) -> Result<Studio, String> {
        Ok(Studio { db: Database::open(path)? })
    }

    pub fn memory() -> Studio {
        Studio { db: Database::memory() }
    }

    pub fn tables(&mut self) -> Vec<TableInfo> {
        let mut out = Vec::new();
        for name in self.db.tables() {
            let Some(table) = self.db.table(&name) else { continue };
            let columns = table
                .columns
                .iter()
                .map(|c| ColumnInfo {
                    name: c.name.clone(),
                    type_name: c.type_name.clone(),
                    not_null: c.not_null,
                    primary: table.primary.iter().any(|p| p.eq_ignore_ascii_case(&c.name)),
                })
                .collect();
            let rows = self.count(&name).unwrap_or(0);
            out.push(TableInfo { name, columns, rows });
        }
        out
    }

    pub fn count(&mut self, table: &str) -> Result<i64, String> {
        let r = self.db.execute(&format!("SELECT COUNT(*) FROM {}", quote(table)), &[])?;
        match r.rows.first().and_then(|row| row.first()) {
            Some(Value::Int(n)) => Ok(*n),
            _ => Ok(0),
        }
    }

    pub fn page(&mut self, table: &str, offset: usize, limit: usize) -> Result<Rows, String> {
        self.known(table)?;
        self.db.execute(&format!("SELECT * FROM {} LIMIT {} OFFSET {}", quote(table), limit, offset), &[])
    }

    pub fn select(
        &mut self,
        table: &str,
        filter: Option<(&str, Value)>,
        offset: usize,
        limit: usize,
    ) -> Result<Rows, String> {
        self.known(table)?;
        match filter {
            Some((column, value)) => self.db.execute(
                &format!(
                    "SELECT * FROM {} WHERE {} = $1 LIMIT {} OFFSET {}",
                    quote(table),
                    quote(column),
                    limit,
                    offset
                ),
                &[value],
            ),
            None => self.page(table, offset, limit),
        }
    }

    pub fn run(&mut self, sql: &str) -> Result<Vec<Rows>, String> {
        self.db.execute_all(sql, &[])
    }

    pub fn insert(&mut self, table: &str, values: &[(String, Value)]) -> Result<Rows, String> {
        self.known(table)?;
        if values.is_empty() {
            return self.db.execute(&format!("INSERT INTO {} DEFAULT VALUES", quote(table)), &[]);
        }
        let names: Vec<String> = values.iter().map(|(n, _)| quote(n)).collect();
        let marks: Vec<String> = (1..=values.len()).map(|i| format!("${i}")).collect();
        let params: Vec<Value> = values.iter().map(|(_, v)| v.clone()).collect();
        self.db.execute(
            &format!("INSERT INTO {} ({}) VALUES ({}) RETURNING *", quote(table), names.join(", "), marks.join(", ")),
            &params,
        )
    }

    pub fn delete(&mut self, table: &str, column: &str, value: Value) -> Result<u64, String> {
        self.known(table)?;
        Ok(self.db.execute(&format!("DELETE FROM {} WHERE {} = $1", quote(table), quote(column)), &[value])?.affected)
    }

    pub fn update(&mut self, table: &str, column: &str, key: Value, set: &[(String, Value)]) -> Result<u64, String> {
        self.known(table)?;
        let mut params: Vec<Value> = set.iter().map(|(_, v)| v.clone()).collect();
        let assigns: Vec<String> =
            set.iter().enumerate().map(|(i, (n, _))| format!("{} = ${}", quote(n), i + 1)).collect();
        params.push(key);
        Ok(self
            .db
            .execute(
                &format!(
                    "UPDATE {} SET {} WHERE {} = ${}",
                    quote(table),
                    assigns.join(", "),
                    quote(column),
                    params.len()
                ),
                &params,
            )?
            .affected)
    }

    pub fn dump(&mut self) -> Result<String, String> {
        let schema = self.db.schema_rows()?;
        let sql_of = |r: &Vec<Value>| r[4].as_text();
        let mut out = String::new();
        for row in schema.iter().filter(|r| r[0].as_text() == "table") {
            out.push_str(&sql_of(row));
            out.push_str(
                ";
",
            );
        }
        for row in schema.iter().filter(|r| r[0].as_text() == "table") {
            let name = row[1].as_text();
            let data = self.db.execute(&format!("SELECT * FROM {}", quote(&name)), &[])?;
            for values in &data.rows {
                let literals: Vec<String> = values.iter().map(literal).collect();
                out.push_str(&format!(
                    "INSERT INTO {} VALUES ({});
",
                    quote(&name),
                    literals.join(", ")
                ));
            }
        }
        for row in schema.iter().filter(|r| r[0].as_text() != "table" && !r[4].as_text().is_empty()) {
            out.push_str(&sql_of(row));
            out.push_str(
                ";
",
            );
        }
        Ok(out)
    }

    pub fn restore(&mut self, sql: &str) -> Result<usize, String> {
        Ok(self.db.execute_all(sql, &[])?.len())
    }

    fn known(&self, table: &str) -> Result<(), String> {
        self.db.table(table).map(|_| ()).ok_or_else(|| format!("no table named {table}"))
    }
}

fn literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Int(i) => i.to_string(),
        Value::Real(f) => format!("{f:?}"),
        Value::Text(t) => format!("'{}'", t.replace('\'', "''")),
        Value::Blob(b) => format!("X'{}'", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
    }
}
