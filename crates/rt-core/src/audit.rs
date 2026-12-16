//! The audit log's entry: one change the app made to a database, from any
//! path, with its statements and how it ended. Reads are never recorded.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{ConnectionId, EnvTag, SafeMode, TableRef, Value};

/// Statements kept per entry; the rest are counted (`more`).
pub const AUDIT_STATEMENTS: usize = 1_000;

/// What started a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSource {
    /// The grid's pending lines, issued as a revision.
    Revision,
    /// A statement from a SQL tab that writes, changes the schema, or ends
    /// a transaction.
    Sql,
    Truncate,
    Drop,
    /// A CSV import.
    Import,
}

impl AuditSource {
    pub const ALL: [AuditSource; 5] = [
        AuditSource::Revision,
        AuditSource::Sql,
        AuditSource::Truncate,
        AuditSource::Drop,
        AuditSource::Import,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AuditSource::Revision => "Revision",
            AuditSource::Sql => "SQL editor",
            AuditSource::Truncate => "Truncate",
            AuditSource::Drop => "Drop",
            AuditSource::Import => "Import",
        }
    }

    /// The stored name (`snake_case`, as serde writes it).
    pub fn key(self) -> &'static str {
        match self {
            AuditSource::Revision => "revision",
            AuditSource::Sql => "sql",
            AuditSource::Truncate => "truncate",
            AuditSource::Drop => "drop",
            AuditSource::Import => "import",
        }
    }
}

/// How a change ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Committed,
    /// Ran inside a transaction the user opened: it stands once they
    /// commit (a later entry: the COMMIT or ROLLBACK).
    InTransaction,
    /// Stopped by the error, and rolled back where it was a transaction.
    Failed(String),
    Cancelled,
}

impl AuditOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            AuditOutcome::Committed => "Committed",
            AuditOutcome::InTransaction => "In a transaction",
            AuditOutcome::Failed(_) => "Failed",
            AuditOutcome::Cancelled => "Cancelled",
        }
    }

    /// The stored name.
    pub fn key(&self) -> &'static str {
        match self {
            AuditOutcome::Committed => "committed",
            AuditOutcome::InTransaction => "in_transaction",
            AuditOutcome::Failed(_) => "failed",
            AuditOutcome::Cancelled => "cancelled",
        }
    }
}

/// One statement a change ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditStatement {
    /// As sent: placeholders where values were bound.
    pub sql: String,
    pub affected: Option<u64>,
    pub error: Option<String>,
    /// The bound values, when the connection keeps them; cut over 4 KB.
    pub values: Option<Vec<Value>>,
}

/// One change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub started: SystemTime,
    pub ended: SystemTime,
    pub connection: ConnectionId,
    /// The connection's name and environment when it ran.
    pub connection_name: String,
    pub env: EnvTag,
    /// "PostgreSQL 17.2".
    pub server: String,
    pub database: Option<String>,
    /// The database user, and the user on this Mac.
    pub db_user: Option<String>,
    pub os_user: String,
    pub source: AuditSource,
    /// The table it changed, where there is one.
    pub table: Option<TableRef>,
    pub statements: Vec<AuditStatement>,
    /// Statements past [`AUDIT_STATEMENTS`], counted only.
    pub more: u64,
    pub outcome: AuditOutcome,
    pub safe_mode: SafeMode,
    /// The user was asked and said yes (the review sheet).
    pub confirmed: bool,
    /// Values were kept (the connection's `keep_audit_values`).
    pub values_kept: bool,
    /// The statements that put the old values back (a revision, values
    /// kept), to open in a SQL tab; never run by the log.
    pub undo: Vec<String>,
}

impl AuditEntry {
    /// Rows changed, over the statements that said.
    pub fn rows(&self) -> u64 {
        self.statements.iter().filter_map(|s| s.affected).sum()
    }
}
