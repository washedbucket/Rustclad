//! Rustclad: an embedded SQL database in one file, written from scratch.
//!
//! Storage is SQLite-like: B+trees in 4 KiB pages, one per table (keyed by rowid) and per index, with a rollback
//! journal for atomic commits. The SQL takes the common forms of SQLite, MariaDB and PostgreSQL (quoting, upserts
//! in all three spellings, `RETURNING`, `LIMIT a, b`, `$1` and `?` parameters, `::` casts), and [`server`] speaks
//! the PostgreSQL wire protocol so existing clients can connect.
//!
//! ```text
//! let mut db = rustclad::Database::memory();
//! db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)", &[]).unwrap();
//! db.execute("INSERT INTO t (name) VALUES ($1)", &["a".into()]).unwrap();
//! assert_eq!(db.execute("SELECT name FROM t", &[]).unwrap().rows[0][0], "a".into());
//! ```

pub(crate) use rustclad_engine::db;
pub use rustclad_engine::sqlitefile;
pub use rustclad_server::server;
pub use rustclad_value::value;

pub use db::{Database, Rows};
pub use value::Value;
