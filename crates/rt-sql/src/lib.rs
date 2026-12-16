//! All SQL rust-table sends to a user database is built here.

pub mod browse;
pub mod catalog;
pub mod classify;
pub mod complete;
pub mod ddl;
pub mod dialect;
pub mod engines;
pub mod filter;
pub mod format;
pub mod plan;
pub mod quote;
pub mod relations;
pub mod schema_diff;
pub mod session;
pub mod split;
pub mod tokens;
pub mod write;

pub use catalog::Sql;
pub use dialect::{DatabaseSwitch, Dialect, Lexical, LiteralStyle, Placeholder, Returning};
pub use quote::{bytes_literal, quote_ident, quote_literal, quote_table};
pub use split::{StatementSpan, split, statement_at};
