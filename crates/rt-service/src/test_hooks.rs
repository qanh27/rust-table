//! Test-only hooks, built with the `test-hooks` feature (M3-15).

use std::sync::atomic::{AtomicBool, Ordering};

use rt_sql::classify::StatementKind;

static MISS: AtomicBool = AtomicBool::new(false);

/// While on, the safety gate sees every editor statement as transaction
/// control, which it always runs, unwrapped: a write the classifier
/// missed. Process-wide, so a test that turns it on runs in a test binary
/// of its own.
pub fn miss_writes(on: bool) {
    MISS.store(on, Ordering::SeqCst);
}

pub(crate) fn classified(kind: StatementKind) -> StatementKind {
    if MISS.load(Ordering::SeqCst) {
        StatementKind::Transaction
    } else {
        kind
    }
}

/// The statement that makes the gate itself panic, outside the job's own
/// task: the worker must outlive it (review 2026-12-08).
pub const PANIC_IN_GATE: &str = "SELECT 'test hook: panic in the gate'";

#[allow(clippy::panic)]
pub(crate) fn gate(sql: &str) {
    if sql == PANIC_IN_GATE {
        panic!("test hook: the gate panicked");
    }
}
