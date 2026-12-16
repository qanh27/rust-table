//! SQLite (the bundled library, 3.54.1 with rusqlite 0.43).

mod alter;
pub mod catalog;
mod dialect;
mod types;

pub(crate) use dialect::dialect;
pub use types::type_category;

/// Prints a REAL (`?1`) as SQLite's own text conversion does; the driver uses
/// it for every REAL cell so the grid matches the engine.
pub const REAL_TEXT: &str = "SELECT CAST(?1 AS TEXT)";
