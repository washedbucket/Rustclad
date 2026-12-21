//! The commands: `new`, `projects`, `rm`, `tables`, `query`, `dump`, `restore`, `serve` and `mcp`. A project name or a `.rcl` file path both work. `cascade rustclad ...` calls the same `run`.
//!
//! `mcp` without a name serves the project named in `RUSTCLAD_PROJECT`, which is how the agent plugins start it.

use rustclad_core::{Studio, json, mcp, project, rest};
use std::path::PathBuf;

const HELP: &str = "rustclad new NAME [FILE]      add a project (FILE defaults to NAME.rcl)
rustclad projects            list projects
rustclad rm NAME             forget a project (the file stays)
rustclad tables NAME         tables, columns and row counts
rustclad-cli query NAME SQL      run SQL, print JSON
rustclad-cli serve NAME|FILE [ADDR]   REST API (default 127.0.0.1:3000); RUSTCLAD_KEY sets the api key
rustclad dump NAME           the project as SQL
rustclad restore NAME FILE   run a SQL file
rustclad-cli mcp NAME            MCP server on standard input and output";

fn open(name: &str) -> Result<Studio, String> {
    match project::find(name) {
        Ok(p) => Studio::open(&p.path),
        Err(e) if name.ends_with(".rcl") || std::path::Path::new(name).is_file() => {
            let _ = e;
            Studio::open(std::path::Path::new(name))
        }
        Err(e) => Err(e),
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or_else(|| HELP.to_string());
    match arg(0)? {
        "new" => {
            let name = arg(1)?;
            let file = args.get(2).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("{name}.rcl")));
            let p = project::add(name, &file)?;
            Studio::open(&p.path)?;
            println!("{} {}", p.name, p.path.display());
        }
        "projects" => {
            for p in project::list() {
                println!("{}\t{}", p.name, p.path.display());
            }
        }
        "rm" => project::remove(arg(1)?)?,
        "tables" => {
            for t in open(arg(1)?)?.tables() {
                let cols: Vec<String> = t
                    .columns
                    .iter()
                    .map(|c| format!("{} {}{}", c.name, c.type_name, if c.primary { " pk" } else { "" }))
                    .collect();
                println!("{} ({} rows): {}", t.name, t.rows, cols.join(", "));
            }
        }
        "query" => {
            let results = open(arg(1)?)?.run(arg(2)?)?;
            println!("{}", serde_json::Value::Array(results.iter().map(json::result).collect()));
        }
        "serve" => {
            let studio = open(arg(1)?)?;
            let addr = args.get(2).map_or("127.0.0.1:3000", String::as_str);
            rest::serve(studio, addr, std::env::var("RUSTCLAD_KEY").ok())?;
        }
        "dump" => print!("{}", open(arg(1)?)?.dump()?),
        "restore" => {
            let text = std::fs::read_to_string(arg(2)?).map_err(|e| e.to_string())?;
            println!("{} statements", open(arg(1)?)?.restore(&text)?);
        }
        "mcp" => {
            let name = arg(1).map(str::to_string).or_else(|e| std::env::var("RUSTCLAD_PROJECT").map_err(|_| e))?;
            mcp::serve(open(&name)?).map_err(|e| e.to_string())?
        }
        _ => return Err(HELP.to_string()),
    }
    Ok(())
}
