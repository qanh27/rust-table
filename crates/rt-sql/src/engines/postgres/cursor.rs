//! A bound query's rows as text. The extended protocol (the only one that
//! binds parameters) returns binary values, which the driver can print only
//! for a few types (`docs/driver-notes.md`). So the driver binds the values
//! into a cursor and reads it with the simple protocol, which returns the
//! server's own text output for every type.
//!
//! `WITH HOLD`, because the driver can't tell whether a transaction is open
//! and a plain cursor needs one. Outside a transaction a held cursor keeps
//! its whole result when the `DECLARE` commits; the page queries this is for
//! are 300 rows.

use crate::{Dialect, quote_ident};

/// Declares `name` over `sql` (a `SELECT` or `VALUES`, with its `$n`).
pub fn declare(d: &Dialect, name: &str, sql: &str) -> String {
    format!(
        "DECLARE {} NO SCROLL CURSOR WITH HOLD FOR {sql}",
        quote_ident(d, name)
    )
}

pub fn fetch_all(d: &Dialect, name: &str) -> String {
    format!("FETCH ALL FROM {}", quote_ident(d, name))
}

pub fn close(d: &Dialect, name: &str) -> String {
    format!("CLOSE {}", quote_ident(d, name))
}
