//! Postgres.

mod alter;
pub mod catalog;
pub mod cursor;
mod dialect;
mod types;
pub mod users;

pub(crate) use dialect::dialect;
pub use types::type_category;

/// The server's version as one number (`170002`), read on connect.
pub const SERVER_VERSION: &str = "SHOW server_version_num";
