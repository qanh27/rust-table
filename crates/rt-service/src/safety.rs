//! The one safety gate (`docs/planning/03-architecture.md`, Safety gate):
//! every job that may write is decided here, by what it is and the
//! connection's safe mode. The UI only renders the outcome
//! (`EventKind::ConfirmRequired`, or the job's `ReadOnly` failure).

use rt_core::{EnvTag, SafeMode};
use rt_sql::classify::StatementKind;

/// What is about to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gated {
    /// A statement typed by the user (editor, `Job::Query`). `explain`: it is
    /// `EXPLAIN`, so a non-read kind means `EXPLAIN ANALYZE` of a write.
    Statement { kind: StatementKind, explain: bool },
    /// Edits, issued as one revision (M3).
    Commit,
    /// Truncate or drop from the sidebar (M3).
    TruncateDrop,
    /// A CSV import (M4).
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

pub fn decide(job: Gated, mode: SafeMode, env: EnvTag) -> Decision {
    use Decision::*;
    use SafeMode::{ConfirmWrites, Off, ReadOnly};
    match (job, mode) {
        // BEGIN, COMMIT, SAVEPOINT write nothing themselves; what runs
        // inside the transaction is gated statement by statement.
        (
            Gated::Statement {
                kind: StatementKind::Transaction,
                ..
            },
            _,
        ) => Run,
        (
            Gated::Statement {
                kind: StatementKind::Read,
                ..
            },
            ReadOnly,
        ) => RunReadOnly,
        (
            Gated::Statement {
                kind: StatementKind::Read,
                ..
            },
            _,
        ) => Run,
        (_, ReadOnly) => Refuse,
        (Gated::Statement { explain: true, .. }, _) => Confirm,
        (Gated::Statement { .. }, Off) => Run,
        (Gated::Statement { .. }, ConfirmWrites) => Confirm,
        (Gated::Commit, _) => Confirm,
        (Gated::TruncateDrop, ConfirmWrites) if env == EnvTag::Production => ConfirmTyped,
        (Gated::TruncateDrop, _) => Confirm,
        (Gated::Import, Off) => Run,
        (Gated::Import, ConfirmWrites) => Confirm,
    }
}

/// The refusal's text: the mode and what was refused.
pub(crate) fn refused(job: Gated) -> String {
    let what = match job {
        Gated::Statement {
            kind: StatementKind::Ddl,
            ..
        } => "a schema change",
        Gated::Statement {
            kind: StatementKind::Unknown,
            ..
        } => "a statement that may write",
        Gated::Statement { .. } => "a write",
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
            explain: false,
        }
    }

    /// The decision table, row by row: (job, Off, Confirm writes, Read-only).
    #[test]
    fn every_row_of_the_table() {
        let explain_write = Gated::Statement {
            kind: StatementKind::Write,
            explain: true,
        };
        let explain_read = Gated::Statement {
            kind: StatementKind::Read,
            explain: true,
        };
        let rows = [
            (statement(StatementKind::Read), [Run, Run, RunReadOnly]),
            (explain_read, [Run, Run, RunReadOnly]),
            (statement(StatementKind::Write), [Run, Confirm, Refuse]),
            (statement(StatementKind::Ddl), [Run, Confirm, Refuse]),
            (statement(StatementKind::Unknown), [Run, Confirm, Refuse]),
            (statement(StatementKind::Transaction), [Run, Run, Run]),
            (Gated::Commit, [Confirm, Confirm, Refuse]),
            (Gated::TruncateDrop, [Confirm, Confirm, Refuse]),
            (Gated::Import, [Run, Confirm, Refuse]),
            (explain_write, [Confirm, Confirm, Refuse]),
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
