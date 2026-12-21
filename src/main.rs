//! `rustclad FILE` runs SQL from standard input against FILE and prints the results;
//! `rustclad FILE --serve [ADDR] [--mysql [ADDR]]` serves FILE over the PostgreSQL protocol (default 127.0.0.1:5432)
//! and, with `--mysql`, the MySQL and MariaDB protocol (default 127.0.0.1:3306).
//! FILE `:memory:` is a database in memory.

use rustclad::{Database, Value};
use std::io::Read;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(file) = args.first() else {
        eprintln!("usage: rustclad FILE [--serve [ADDR]]   (SQL is read from standard input)");
        std::process::exit(2);
    };
    let path = (file != ":memory:").then(|| PathBuf::from(file));
    if args.get(1).map(String::as_str) == Some("--serve") {
        let addr = args.get(2).filter(|a| !a.starts_with("--")).map_or("127.0.0.1:5432", String::as_str);
        let mysql =
            args.iter().position(|a| a == "--mysql").map(|i| args.get(i + 1).map_or("127.0.0.1:3306", String::as_str));
        if let Err(e) = rustclad::server::serve_both(path, addr, mysql) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    let mut db = match &path {
        Some(p) => Database::open(p).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        }),
        None => Database::memory(),
    };
    let mut sql = String::new();
    if std::io::stdin().read_to_string(&mut sql).is_err() {
        eprintln!("standard input is not text");
        std::process::exit(1);
    }
    match db.execute_all(&sql, &[]) {
        Ok(results) => {
            for r in results {
                if r.columns.is_empty() {
                    println!("{}", r.tag);
                    continue;
                }
                println!("{}", r.columns.join("|"));
                for row in r.rows {
                    println!(
                        "{}",
                        row.iter()
                            .map(|v| if let Value::Null = v { String::new() } else { v.as_text() })
                            .collect::<Vec<_>>()
                            .join("|")
                    );
                }
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
