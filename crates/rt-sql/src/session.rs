//! Statements the service runs on a session for its own bookkeeping.

use crate::dialect::{DatabaseSwitch, Dialect};
use crate::quote::quote_ident;
use crate::tokens::TokenKind;

/// The first `n` words of `sql`, upper-cased, read as `classify` reads
/// them: comments skipped, MySQL's `/*! … */` read inside (review
/// 2026-12-15: mysqldump's `/*!40101 SET … */` counted rows here and was a
/// SET there).
fn leading_words(d: &Dialect, sql: &str, n: usize) -> Vec<String> {
    crate::classify::significant(d, sql)
        .into_iter()
        .take(n)
        .take_while(|t| t.kind == TokenKind::Word)
        .map(|t| t.text.to_ascii_uppercase())
        .collect()
}

/// What a statement does to the session's transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxEffect {
    /// BEGIN, START TRANSACTION.
    Begin,
    /// COMMIT, END; not `… AND CHAIN` (a new transaction starts at once).
    Commit,
    /// ROLLBACK, ABORT; not `ROLLBACK TO` (a savepoint) and not `… AND CHAIN`.
    Rollback,
}

/// Run before COMMIT where a failed transaction commits as a rollback
/// (`Dialect::failed_transaction`): it fails with that SQLSTATE when the
/// transaction has already failed.
pub fn failed_transaction_probe() -> &'static str {
    "SELECT 1"
}

/// The connection test's statement (M1-36): the same on every engine.
pub fn ping() -> &'static str {
    "SELECT 1"
}

/// The effect of a script on the transaction: its last statement that
/// opens or ends one (review 2026-12-08: `UPDATE …; COMMIT` ends it).
pub fn script_transaction_effect(d: &Dialect, sql: &str) -> Option<TxEffect> {
    crate::split::split(d, sql)
        .into_iter()
        .rev()
        .find_map(|s| transaction_effect(d, &sql[s.sql]))
}

/// The transaction effect of `sql`, for engines whose driver doesn't report
/// the status (Postgres): the service tracks it from this.
pub fn transaction_effect(d: &Dialect, sql: &str) -> Option<TxEffect> {
    use crate::classify::StatementKind::{Transaction, Write};
    // `classify` decides what a transaction statement is; this only says
    // which. One opened READ WRITE is a `Write` there (it is gated as one)
    // and still opens a transaction.
    let words = leading_words(d, sql, 5);
    let has = |w: &str| words.iter().any(|x| x == w);
    let opens = matches!(words.first().map(String::as_str), Some("BEGIN" | "START"));
    match crate::classify::classify(d, sql) {
        Transaction => {}
        Write if opens && has("READ") && has("WRITE") => {}
        _ => return None,
    }
    match words.first().map(String::as_str) {
        Some("BEGIN") => Some(TxEffect::Begin),
        Some("START") if words.get(1).is_some_and(|w| w == "TRANSACTION") => Some(TxEffect::Begin),
        // `AND NO CHAIN` is the plain end.
        Some(w @ ("COMMIT" | "END" | "ROLLBACK" | "ABORT"))
            if !has("TO") && !(has("CHAIN") && !has("NO")) =>
        {
            Some(if matches!(w, "COMMIT" | "END") {
                TxEffect::Commit
            } else {
                TxEffect::Rollback
            })
        }
        _ => None,
    }
}

/// Whether `sql` only reads (SELECT, VALUES, TABLE, SHOW, EXPLAIN, FETCH,
/// and WITH … SELECT): its row count is rows returned, not rows affected.
/// Postgres's `SELECT … INTO name` returns none: its count is the rows
/// put in the table it makes, as `CREATE TABLE … AS` (2026-12-09).
pub fn reads_only(d: &Dialect, sql: &str) -> bool {
    let first = leading_words(d, sql, 1);
    match first.first().map(String::as_str) {
        Some("VALUES" | "TABLE" | "SHOW" | "EXPLAIN" | "FETCH") => true,
        // A data-modifying WITH (`WITH x AS (DELETE …) …`) counts as a read
        // here: its rows are what it returns.
        Some("SELECT" | "WITH") => {
            crate::classify::classify(d, sql) != crate::classify::StatementKind::Ddl
        }
        _ => false,
    }
}

/// Whether `sql`'s affected count is a count of rows. A session setting
/// (`SET`, `USE`, `RESET`) changes none, though MySQL answers it with 0:
/// its Messages line reads "Done", as on Postgres (2026-12-09).
pub fn counts_rows(d: &Dialect, sql: &str) -> bool {
    let first = leading_words(d, sql, 1);
    !matches!(
        first.first().map(String::as_str),
        Some("SET" | "USE" | "RESET")
    )
}

/// Opens the transaction a change set's statements run in (M3-05).
pub fn begin_transaction() -> &'static str {
    "BEGIN"
}

/// Ends the user's open transaction: closing a tab asks which (M2-21).
pub fn end_transaction(commit: bool) -> &'static str {
    if commit { "COMMIT" } else { "ROLLBACK" }
}

/// A savepoint around one imported row, so a row the server refuses can
/// be skipped without ending the transaction (M4-06; Postgres aborts the
/// whole transaction on a failed statement otherwise). The same text on
/// every engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowSavepoint {
    Set,
    /// The row went in.
    Keep,
    /// The row failed: back to before it.
    Undo,
}

pub fn row_savepoint(step: RowSavepoint) -> &'static str {
    match step {
        RowSavepoint::Set => "SAVEPOINT rt_row",
        RowSavepoint::Keep => "RELEASE SAVEPOINT rt_row",
        RowSavepoint::Undo => "ROLLBACK TO SAVEPOINT rt_row",
    }
}

/// Ends the read-only transaction the safety gate wraps a read in
/// (`Dialect::begin_read_only`): it changed nothing, so roll it back.
pub fn end_read_only() -> &'static str {
    end_transaction(false)
}

/// `USE db`, where the engine switches databases with a statement; `None`
/// where it reconnects (Postgres) or has nothing to switch (SQLite).
pub fn use_database(d: &Dialect, database: &str) -> Option<String> {
    (d.database_switch == DatabaseSwitch::UseStatement)
        .then(|| format!("USE {}", quote_ident(d, database)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_core::{Product, ServerInfo, Version};

    fn dialect(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(8, 4, 0),
        })
    }

    #[test]
    fn executable_comments_read_as_classify_reads_them() {
        let d = dialect(Product::MySql);
        assert!(!counts_rows(&d, "/*!40101 SET NAMES utf8mb4 */"));
        assert!(reads_only(&d, "/*!50001 SELECT 1 */"));
        assert!(counts_rows(&d, "/*!50001 DELETE FROM t */"));
    }

    #[test]
    fn script_effects() {
        let d = dialect(Product::Postgres);
        for (sql, effect) in [
            ("UPDATE t SET a = 1; COMMIT", Some(TxEffect::Commit)),
            ("BEGIN; UPDATE t SET a = 1", Some(TxEffect::Begin)),
            ("COMMIT; BEGIN; SELECT 1", Some(TxEffect::Begin)),
            ("BEGIN; SELECT 'COMMIT'; ROLLBACK", Some(TxEffect::Rollback)),
            ("SELECT 1; SELECT 2", None),
        ] {
            assert_eq!(script_transaction_effect(&d, sql), effect, "{sql}");
        }
    }

    #[test]
    fn transaction_effects() {
        let d = dialect(Product::Postgres);
        for (sql, effect) in [
            ("BEGIN", Some(TxEffect::Begin)),
            ("begin isolation level serializable", Some(TxEffect::Begin)),
            ("/* x */ START TRANSACTION READ ONLY", Some(TxEffect::Begin)),
            ("COMMIT", Some(TxEffect::Commit)),
            ("end", Some(TxEffect::Commit)),
            ("ROLLBACK", Some(TxEffect::Rollback)),
            ("abort", Some(TxEffect::Rollback)),
            ("COMMIT AND NO CHAIN", Some(TxEffect::Commit)),
            ("BEGIN READ WRITE", Some(TxEffect::Begin)),
            ("COMMIT PREPARED 'gid'", None),
            ("ROLLBACK AND NO CHAIN", Some(TxEffect::Rollback)),
            ("ROLLBACK TO SAVEPOINT a", None),
            ("ROLLBACK TO a", None),
            ("COMMIT AND CHAIN", None),
            ("SAVEPOINT a", None),
            ("START replication", None),
            ("SELECT 'begin'", None),
            ("", None),
        ] {
            assert_eq!(transaction_effect(&d, sql), effect, "{sql}");
        }
        let m = dialect(Product::MySql);
        assert_eq!(transaction_effect(&m, "BEGIN WORK"), Some(TxEffect::Begin));
        assert_eq!(
            transaction_effect(&m, "ROLLBACK WORK"),
            Some(TxEffect::Rollback)
        );
    }

    #[test]
    fn settings_count_no_rows() {
        let d = dialect(Product::MySql);
        for sql in [
            "SET autocommit = 0",
            "set @v = 1",
            "USE shop",
            "/* x */ SET NAMES utf8mb4",
        ] {
            assert!(!counts_rows(&d, sql), "{sql}");
        }
        for sql in [
            "UPDATE t SET a = 1",
            "INSERT INTO t SET a = 1",
            "CALL p()",
            "",
        ] {
            assert!(counts_rows(&d, sql), "{sql}");
        }
    }

    #[test]
    fn read_only_statements() {
        let d = dialect(Product::Postgres);
        for sql in [
            "select 1",
            "  -- c\nVALUES (1)",
            "TABLE t",
            "SHOW search_path",
            "FETCH ALL FROM c",
            "WITH a AS (SELECT 1) SELECT * FROM a",
        ] {
            assert!(reads_only(&d, sql), "{sql}");
        }
        for sql in [
            "INSERT INTO t VALUES (1) RETURNING id",
            "UPDATE t SET x = 1",
            "CREATE TABLE t ()",
            "SELECT 1 AS a INTO t",
            "WITH a AS (SELECT 1) SELECT * INTO t FROM a",
            "",
        ] {
            assert!(!reads_only(&d, sql), "{sql}");
        }
    }

    #[test]
    fn use_database_quotes_and_only_where_it_applies() {
        assert_eq!(
            use_database(&dialect(Product::MySql), "a`b").as_deref(),
            Some("USE `a``b`")
        );
        assert_eq!(
            use_database(&dialect(Product::MariaDb), "shop").as_deref(),
            Some("USE `shop`")
        );
        assert_eq!(use_database(&dialect(Product::Postgres), "shop"), None);
        assert_eq!(use_database(&dialect(Product::Sqlite), "main"), None);
    }
}
