//! MySQL and MariaDB (a detected flavour: `Product::MariaDb`).

mod alter;
pub mod catalog;
mod dialect;
mod types;
pub mod users;

pub(crate) use dialect::dialect;
pub use types::{enum_labels, type_category};

/// The server's version text, read on connect: only it says MariaDB.
pub const SERVER_VERSION: &str = "SELECT VERSION()";

/// Stops the statement running on connection `id`, sent from another one.
pub fn kill_query(id: u32) -> String {
    format!("KILL QUERY {id}")
}
