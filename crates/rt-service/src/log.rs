//! The query log: every statement the service sends, the app's own included
//! (flagged `internal`), newest last. Bound parameters are never kept: the
//! log shows the SQL text, which holds placeholders where values were bound.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use rt_core::DbError;

use crate::events::{ConnectionHandle, JobId};

/// Entries kept; older ones are dropped.
const KEEP: usize = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Increases by one per entry, for `SessionService::log_since`.
    pub seq: u64,
    pub connection: ConnectionHandle,
    pub job: JobId,
    pub sql: String,
    /// Sent by the app (catalog, startup SQL, `USE`), not typed by the user.
    pub internal: bool,
    pub started: SystemTime,
    pub duration: Duration,
    /// Rows returned, over all results.
    pub rows: u64,
    /// Rows affected, if the statement reported any.
    pub affected: Option<u64>,
    pub error: Option<DbError>,
}

#[derive(Default)]
pub(crate) struct QueryLog {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next: u64,
    entries: VecDeque<LogEntry>,
}

impl QueryLog {
    pub fn record(&self, mut entry: LogEntry) {
        let mut inner = self.lock();
        inner.next += 1;
        entry.seq = inner.next;
        if inner.entries.len() == KEEP {
            inner.entries.pop_front();
        }
        inner.entries.push_back(entry);
    }

    /// `job`'s entries of the user's statements (not the app's own),
    /// oldest first.
    pub fn of_job(&self, job: JobId) -> Vec<LogEntry> {
        self.lock()
            .entries
            .iter()
            .filter(|e| e.job == job && !e.internal)
            .cloned()
            .collect()
    }

    /// Entries with `seq > after`, oldest first.
    pub fn since(&self, after: u64) -> Vec<LogEntry> {
        self.lock()
            .entries
            .iter()
            .filter(|e| e.seq > after)
            .cloned()
            .collect()
    }

    /// A poisoned lock means a panic elsewhere; the log itself is still sound.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_and_numbers_them() {
        let log = QueryLog::default();
        for n in 0..KEEP + 2 {
            log.record(LogEntry {
                seq: 0,
                connection: ConnectionHandle(1),
                job: JobId(n as u64),
                sql: String::new(),
                internal: false,
                started: SystemTime::UNIX_EPOCH,
                duration: Duration::ZERO,
                rows: 0,
                affected: None,
                error: None,
            });
        }
        let all = log.since(0);
        assert_eq!(all.len(), KEEP);
        assert_eq!(all.first().map(|e| (e.seq, e.job)), Some((3, JobId(2))));
        assert_eq!(log.since(KEEP as u64).len(), 2);
    }
}
