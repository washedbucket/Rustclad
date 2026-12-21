//! The project registry: a text file `~/.rustclad/projects` (or `$RUSTCLAD_HOME/projects`) with one `name<TAB>path` per line. `add`, `remove`, `list` and `find` work on it; the `_in` variants take the file so they can be used elsewhere. Names cannot hold tabs or new lines; relative paths are stored absolute.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
}

pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn registry() -> PathBuf {
    std::env::var_os("RUSTCLAD_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".rustclad")).join("projects")
}

pub fn list_in(file: &Path) -> Vec<Project> {
    let Ok(text) = fs::read_to_string(file) else { return Vec::new() };
    text.lines()
        .filter_map(|line| {
            let (name, path) = line.split_once('\t')?;
            Some(Project { name: name.to_string(), path: PathBuf::from(path) })
        })
        .collect()
}

pub fn list() -> Vec<Project> {
    list_in(&registry())
}

pub fn add_in(file: &Path, name: &str, path: &Path) -> Result<Project, String> {
    if name.is_empty() || name.contains(['\t', '\n']) {
        return Err("a project name cannot be empty or hold tabs or new lines".into());
    }
    let mut all = list_in(file);
    if all.iter().any(|p| p.name == name) {
        return Err(format!("a project named {name} exists"));
    }
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(|e| e.to_string())?.join(path)
    };
    let project = Project { name: name.to_string(), path };
    all.push(project.clone());
    save(file, &all)?;
    Ok(project)
}

pub fn add(name: &str, path: &Path) -> Result<Project, String> {
    add_in(&registry(), name, path)
}

pub fn remove_in(file: &Path, name: &str) -> Result<(), String> {
    let mut all = list_in(file);
    let before = all.len();
    all.retain(|p| p.name != name);
    if all.len() == before {
        return Err(format!("no project named {name}"));
    }
    save(file, &all)
}

pub fn remove(name: &str) -> Result<(), String> {
    remove_in(&registry(), name)
}

pub fn find(name: &str) -> Result<Project, String> {
    list().into_iter().find(|p| p.name == name).ok_or_else(|| format!("no project named {name}"))
}

fn save(file: &Path, all: &[Project]) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text: String = all.iter().map(|p| format!("{}\t{}\n", p.name, p.path.display())).collect();
    fs::write(file, text).map_err(|e| e.to_string())
}
