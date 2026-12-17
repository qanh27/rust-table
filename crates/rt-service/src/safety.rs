//! The one safety gate:
//! every job that may write is decided here, by what it is and the
//! connection's safe mode. The UI only renders the outcome
//! (`EventKind::ConfirmRequired`, or the job's `ReadOnly` failure).

use rt_core::{EnvTag, SafeMode};
use rt_sql::classify::StatementKind;

/// What is about to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gated {
    /// A statement typed by the user (editor, `Job::Query`). `analyze`: it
    /// shows a plan by running `kind` (`EXPLAIN ANALYZE`, MariaDB's
    /// `ANALYZE SELECT`). `outside`: it reaches outside the database
    /// (`classify::reaches_outside`: DuckDB's `COPY … TO`, `INSTALL`).
    /// `destroys`: it drops a collection, a database or indexes, or is an
    /// admin command (MongoDB's query tab, `rt_nosql::shell`).
    Statement {
        kind: StatementKind,
        analyze: bool,
        outside: bool,
        destroys: bool,
    },
    /// Edits, issued as one revision.
    Commit,
    /// Truncate or drop from the sidebar.
    TruncateDrop,
    /// A CSV import.
    Import,
}

/// What the gate says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run,
    /// Run inside a read-only transaction where the engine has one.
    RunReadOnly,
    /// Show the statements and wait for `confirm` or `reject`.
    Confirm,
    /// As `Confirm`, and the user types the object's name.
    ConfirmTyped,
    /// Never reaches the driver: fails with `DbError::ReadOnly`.
    Refuse,
}

/// Every kind and job is matched by name, with no catch-all: a new
/// `StatementKind` or `Gated` doesn't compile until its row is decided here.
pub fn decide(job: Gated, mode: SafeMode, env: EnvTag) -> Decision {
    use Decision::*;
    use SafeMode::{ConfirmWrites, Off, ReadOnly};
    match job {
        Gated::Statement {
            kind,
            analyze,
            outside,
            destroys,
        } => match kind {
            // BEGIN, COMMIT, SAVEPOINT write nothing themselves; what runs
            // inside the transaction is gated statement by statement.
            StatementKind::Transaction => Run,
            StatementKind::Read => match mode {
                ReadOnly => RunReadOnly,
                // Analyze runs the query to time it: asked, as a write is.
                ConfirmWrites if analyze => Confirm,
                Off | ConfirmWrites => Run,
            },
            StatementKind::Write | StatementKind::Ddl | StatementKind::Unknown => match mode {
                ReadOnly => Refuse,
                // EXPLAIN ANALYZE of a write runs it; a file written or an
                // extension loaded is asked about however writes are.
                Off | ConfirmWrites if analyze || outside || destroys => Confirm,
                Off => Run,
                ConfirmWrites => Confirm,
            },
        },
        Gated::Commit => match mode {
            ReadOnly => Refuse,
            Off | ConfirmWrites => Confirm,
        },
        Gated::TruncateDrop => match mode {
            ReadOnly => Refuse,
            ConfirmWrites if env == EnvTag::Production => ConfirmTyped,
            Off | ConfirmWrites => Confirm,
        },
        Gated::Import => match mode {
            ReadOnly => Refuse,
            Off => Run,
            ConfirmWrites => Confirm,
        },
    }
}

/// The refusal's text: the mode and what was refused.
pub(crate) fn refused(job: Gated) -> String {
    let what = match job {
        Gated::Statement { kind, .. } => match kind {
            StatementKind::Ddl => "a schema change",
            StatementKind::Unknown => "a statement that may write",
            // Reads and transaction control are never refused.
            StatementKind::Write | StatementKind::Read | StatementKind::Transaction => "a write",
        },
        Gated::Commit => "edits",
        Gated::TruncateDrop => "truncate or drop",
        Gated::Import => "an import",
    };
    format!("this connection is read-only; {what} isn't run")
}

#[cfg(test)]
mod tests {
    use super::Decision::*;
    use super::*;
    use rt_core::EnvTag::{Local, Production};
    use rt_core::SafeMode::{ConfirmWrites, Off, ReadOnly};

    fn statement(kind: StatementKind) -> Gated {
        Gated::Statement {
            kind,
            analyze: false,
            outside: false,
            destroys: false,
        }
    }

    /// The decision table, row by row: (job, Off, Confirm writes, Read-only).
    #[test]
    fn every_row_of_the_table() {
        let analyze_write = Gated::Statement {
            kind: StatementKind::Write,
            analyze: true,
            outside: false,
            destroys: false,
        };
        let analyze_read = Gated::Statement {
            kind: StatementKind::Read,
            analyze: true,
            outside: false,
            destroys: false,
        };
        let outside = |kind| Gated::Statement {
            kind,
            analyze: false,
            outside: true,
            destroys: false,
        };
        let destroys = |kind| Gated::Statement {
            kind,
            analyze: false,
            outside: false,
            destroys: true,
        };
        let rows = [
            (statement(StatementKind::Read), [Run, Run, RunReadOnly]),
            (analyze_read, [Run, Confirm, RunReadOnly]),
            (statement(StatementKind::Write), [Run, Confirm, Refuse]),
            (statement(StatementKind::Ddl), [Run, Confirm, Refuse]),
            (statement(StatementKind::Unknown), [Run, Confirm, Refuse]),
            (statement(StatementKind::Transaction), [Run, Run, Run]),
            (Gated::Commit, [Confirm, Confirm, Refuse]),
            (Gated::TruncateDrop, [Confirm, Confirm, Refuse]),
            (Gated::Import, [Run, Confirm, Refuse]),
            (analyze_write, [Confirm, Confirm, Refuse]),
            (outside(StatementKind::Write), [Confirm, Confirm, Refuse]),
            (outside(StatementKind::Unknown), [Confirm, Confirm, Refuse]),
            (destroys(StatementKind::Ddl), [Confirm, Confirm, Refuse]),
            (destroys(StatementKind::Unknown), [Confirm, Confirm, Refuse]),
        ];
        for (job, want) in rows {
            let got = [Off, ConfirmWrites, ReadOnly].map(|m| decide(job, m, Local));
            assert_eq!(got, want, "{job:?}");
        }
        // On Production, truncate and drop ask for the name.
        let got =
            [Off, ConfirmWrites, ReadOnly].map(|m| decide(Gated::TruncateDrop, m, Production));
        assert_eq!(got, [Confirm, ConfirmTyped, Refuse]);
        // Nothing else depends on the environment.
        for kind in [
            StatementKind::Read,
            StatementKind::Write,
            StatementKind::Unknown,
        ] {
            for m in [Off, ConfirmWrites, ReadOnly] {
                assert_eq!(
                    decide(statement(kind), m, Production),
                    decide(statement(kind), m, Local)
                );
            }
        }
    }

    #[test]
    fn a_refusal_says_what() {
        assert_eq!(
            refused(statement(StatementKind::Ddl)),
            "this connection is read-only; a schema change isn't run"
        );
    }
}
