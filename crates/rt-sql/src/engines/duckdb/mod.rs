//! DuckDB (the bundled library, 2.0.1 with duckdb-rs 1.20001): a
//! connection's databases are the attached files, each with schemas.

mod alter;
pub mod catalog;
mod dialect;
mod origins;
mod types;

pub use dialect::FAILED_TRANSACTION;
pub(crate) use dialect::dialect;
pub use origins::{ORIGINS, parse_origins};
pub use types::{enum_labels, type_category};

/// Around a statement whose result has a `TIME WITH TIME ZONE` column:
/// Arrow's time drops the offset, so the driver has DuckDB send such
/// values (and UUID, HUGEINT, BIT, BIGNUM) as their own bytes instead, and
/// BOOLEAN as a number. Inside a list or struct a TIMETZ still loses it.
pub const LOSSLESS_ON: &str = "SET arrow_lossless_conversion = true";
pub const LOSSLESS_OFF: &str = "RESET arrow_lossless_conversion";

/// Settings a session can't take back once the database is open (DuckDB
/// refuses to turn external access on again): what the file-access switch
/// and the safety gate rely on.
pub const ACCESS_SETTINGS: &[&str] = &[
    "enable_external_access",
    "allowed_directories",
    "allowed_paths",
    "allow_unsigned_extensions",
    "allow_community_extensions",
    "autoinstall_known_extensions",
    "autoload_known_extensions",
    "autoinstall_extension_repository",
    "custom_extension_repository",
    "extension_directory",
    "lock_configuration",
];
