//! Declares the core modules (`json`, `mcp`, `project`, `rest`, `studio`) and re-exports `Studio`, `TableInfo` and `ColumnInfo`. The core has no user interface and no outside crates besides Rustclad and the JSON library.

pub mod json;
pub mod mcp;
pub mod project;
pub mod rest;
pub mod studio;

pub use studio::{ColumnInfo, Studio, TableInfo};
