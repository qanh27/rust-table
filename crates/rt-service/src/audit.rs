//! The audit log's source: one entry per change a job made (a revision, a
//! write from a SQL tab, truncate, drop, import), recorded by the worker
//! when the job ends, from the query log's lines for that job. Kept here
//! until the app takes them (`SessionService::audit_since`) and stores
//! them. Values only where the connection keeps them.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use rt_core::{
    AUDIT_STATEMENTS, AuditEntry, AuditOutcome, AuditSource, AuditStatement, CUT_KEEP, ChangeSet,
    Column, ConnectionConfig, DbError, TableRef, Value,
};
use rt_sql::Dialect;

use crate::log::LogEntry;

/// Entries held until the app takes them; older ones are dropped.
const KEEP: usize = 1_000;

#[derive(Default)]
pub(crate) struct AuditLog {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next: u64,
    entries: VecDeque<(u64, AuditEntry)>,
}

impl AuditLog {
    pub fn record(&self, entry: AuditEntry) {
        let mut inner = self.lock();
        inner.next += 1;
        let seq = inner.next;
        if inner.entries.len() == KEEP {
            inner.entries.pop_front();
        }
        inner.entries.push_back((seq, entry));
    }

    /// Entries with a number past `after`, oldest first, with their numbers.
    pub fn since(&self, after: u64) -> Vec<(u64, AuditEntry)> {
        self.lock()
            .entries
            .iter()
            .filter(|(seq, _)| *seq > after)
            .cloned()
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the worker knows about a change before it runs.
pub(crate) struct Pending {
    pub source: AuditSource,
    pub table: Option<TableRef>,
    pub started: SystemTime,
    pub confirmed: bool,
    /// Bound values by statement text, in the order sent (values kept).
    pub values: Vec<(String, Vec<Value>)>,
    /// A revision's change set, for its undo (values kept).
    pub revision: Option<(Vec<Column>, ChangeSet)>,
    /// For the undo SQL; `None` on a document session (no undo).
    pub dialect: Option<Dialect>,
    /// "PostgreSQL 17.2".
    pub server: String,
}

impl Pending {
    pub fn new(
        source: AuditSource,
        table: Option<TableRef>,
        confirmed: bool,
        dialect: Option<Dialect>,
        server: String,
    ) -> Pending {
        Pending {
            source,
            table,
            started: SystemTime::now(),
            confirmed,
            values: Vec::new(),
            revision: None,
            dialect,
            server,
        }
    }
}

/// A value as the log keeps it: text and bytes over [`CUT_KEEP`] cut.
fn kept(v: &Value) -> Value {
    match v {
        Value::Text(t) if t.len() > CUT_KEEP => {
            let mut end = CUT_KEEP;
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            Value::Truncated {
                prefix: t[..end].into(),
                total_len: u32::try_from(t.chars().count()).unwrap_or(u32::MAX),
            }
        }
        Value::Bytes(b) if b.len() > CUT_KEEP => Value::Truncated {
            prefix: "".into(),
            total_len: u32::try_from(b.len()).unwrap_or(u32::MAX),
        },
        v => v.clone(),
    }
}

/// The finished entry: `lines` are the query log's for this job.
pub(crate) fn entry(
    p: Pending,
    cfg: &ConnectionConfig,
    d: Option<&Dialect>,
    lines: &[LogEntry],
    result: &Result<(), DbError>,
    in_transaction: bool,
    inserted: &[Vec<Value>],
) -> AuditEntry {
    let keep = cfg.keep_audit_values;
    let mut values = p.values.into_iter().collect::<VecDeque<_>>();
    let mut statements = Vec::new();
    for line in lines.iter().take(AUDIT_STATEMENTS) {
        // The values sent with this text, the first not yet matched.
        let bound = keep
            .then(|| {
                let at = values.iter().position(|(sql, _)| *sql == line.sql)?;
                values.remove(at).map(|(_, v)| v.iter().map(kept).collect())
            })
            .flatten();
        statements.push(AuditStatement {
            sql: line.sql.clone(),
            affected: line.affected,
            error: line.error.as_ref().map(ToString::to_string),
            values: bound,
        });
    }
    let outcome = match result {
        Ok(()) if in_transaction && p.source == AuditSource::Sql => AuditOutcome::InTransaction,
        Ok(()) => AuditOutcome::Committed,
        Err(DbError::Cancelled) => AuditOutcome::Cancelled,
        Err(e) => AuditOutcome::Failed(e.to_string()),
    };
    let undo = match (&p.revision, &p.table, &outcome, d) {
        (Some((columns, changes)), Some(table), AuditOutcome::Committed, Some(d)) if keep => {
            rt_sql::write::undo_sql(d, table, columns, changes, inserted).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    AuditEntry {
        started: p.started,
        ended: SystemTime::now(),
        connection: cfg.id,
        connection_name: cfg.name.clone(),
        env: cfg.env,
        server: p.server,
        database: cfg.database.clone(),
        db_user: cfg.user.clone(),
        os_user: std::env::var("USER").unwrap_or_default(),
        source: p.source,
        table: p.table,
        statements,
        more: lines.len().saturating_sub(AUDIT_STATEMENTS) as u64,
        outcome,
        safe_mode: cfg.safe_mode,
        confirmed: p.confirmed,
        values_kept: keep,
        undo,
    }
}
