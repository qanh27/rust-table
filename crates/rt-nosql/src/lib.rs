//! Every MongoDB command rust-table sends, as rt-sql is for SQL: browsing
//! a collection (a page, its count, one field whole), the filter bar as a
//! query document, and the catalog (databases, collections, the fields a
//! sample of documents holds, indexes) read back into the app's types,
//! a revision's edits as `update`, `delete` and `insert` commands, and the
//! query tab's shell calls (`db.orders.find(…)`) as commands.
//!
//! A command is a database command (`find`, `count`, `aggregate`…), run by
//! the driver with `runCommand`; values from the user go into its document
//! as typed values, never into text.

pub mod browse;
pub mod catalog;
pub mod filter;
pub mod shell;
pub mod write;

/// Documents sampled to find a collection's fields.
pub const SAMPLE: i64 = 1_000;
