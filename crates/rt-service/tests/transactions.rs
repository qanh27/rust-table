//! M2-21: `TxState` follows the user's transaction: once when it opens,
//! once when it ends, nothing for statements in between. Postgres doesn't
//! report the state (the service tracks it from `classify`); MySQL's
//! status flags and SQLite do.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{on_server, query};
use common::{on_sqlite, until_end, with_service};
use rt_service::{EventKind, EventRx, SessionId, SessionService};

/// The `TxState` each statement sent, in order.
async fn states(
    service: &SessionService,
    events: &EventRx,
    s: SessionId,
    statements: &[&str],
) -> Vec<Option<bool>> {
    let mut out = Vec::new();
    for sql in statements {
        let kinds = until_end(events, service.submit(s, query(sql))).await;
        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{sql}: {kinds:?}");
        let tx: Vec<bool> = kinds
            .iter()
            .filter_map(|k| match k {
                EventKind::TxState { open } => Some(*open),
                _ => None,
            })
            .collect();
        assert!(tx.len() <= 1, "{sql}: {kinds:?}");
        out.push(tx.first().copied());
    }
    out
}

const WANT: [Option<bool>; 5] = [Some(true), None, None, Some(false), None];

#[test]
fn on_fake_sessions() {
    with_service(async |service, events, _| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let got = states(
            service,
            events,
            c.metadata,
            &[
                "BEGIN",
                "UPDATE 1",
                "SELECT rows 1",
                "COMMIT",
                "SELECT rows 1",
            ],
        )
        .await;
        assert_eq!(got, WANT);
    });
}

#[test]
fn on_each_engine() {
    let run = async |service: &SessionService, events: &EventRx, s: SessionId, t: &str| {
        let statements = [
            "BEGIN".to_string(),
            format!("UPDATE {t} SET name = 'b'"),
            format!("SELECT name FROM {t}"),
            "ROLLBACK".to_string(),
            format!("SELECT name FROM {t}"),
        ];
        let statements: Vec<&str> = statements.iter().map(String::as_str).collect();
        assert_eq!(states(service, events, s, &statements).await, WANT, "{t}");
    };
    for db in [rt_testutil::pg(17), rt_testutil::mysql("8.4")] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            common::real::ok(service, events, s, "CREATE TABLE tx_t (name TEXT)").await;
            common::real::ok(service, events, s, "INSERT INTO tx_t VALUES ('a')").await;
            run(service, events, s, "tx_t").await;
        });
    }
    on_sqlite(async |service, events, connection, _| {
        let s = service.open_session(connection);
        common::real::ok(service, events, s, "INSERT INTO t (name) VALUES ('a')").await;
        run(service, events, s, "t").await;
    });
}

/// The row after each way a user transaction ends (review 2026-12-08):
/// ROLLBACK puts it back, COMMIT keeps it, and COMMIT after a failed
/// statement keeps it on MySQL and SQLite but is a rollback on Postgres,
/// which the job reports as `RolledBack` instead of success.
#[test]
fn what_each_ending_leaves() {
    let run = async |service: &SessionService,
                     events: &EventRx,
                     s: SessionId,
                     t: &str,
                     failed_rolls_back: bool| {
        let name = async || {
            common::real::value(
                events,
                service.submit(s, query(&format!("SELECT name FROM {t}"))),
            )
            .await
        };
        let send = async |sql: &str| until_end(events, service.submit(s, query(sql))).await;
        let ok = async |sql: &str| common::real::ok(service, events, s, sql).await;

        ok("BEGIN").await;
        ok(&format!("UPDATE {t} SET name = 'b'")).await;
        ok("ROLLBACK").await;
        assert_eq!(name().await.as_deref(), Some("a"), "{t}: ROLLBACK");

        ok("BEGIN").await;
        ok(&format!("UPDATE {t} SET name = 'c'")).await;
        ok("COMMIT").await;
        assert_eq!(name().await.as_deref(), Some("c"), "{t}: COMMIT");

        ok("BEGIN").await;
        ok(&format!("UPDATE {t} SET name = 'd'")).await;
        let failed = send("SELECT * FROM no_such_table").await;
        assert!(
            matches!(failed.last(), Some(EventKind::Failed(_))),
            "{t}: {failed:?}"
        );
        let commit = send("COMMIT").await;
        if failed_rolls_back {
            assert_eq!(
                commit.last(),
                Some(&EventKind::Failed(rt_core::DbError::RolledBack)),
                "{t}: {commit:?}"
            );
            assert!(
                commit.contains(&EventKind::TxState { open: false }),
                "{t}: the transaction ended: {commit:?}"
            );
            assert_eq!(name().await.as_deref(), Some("c"), "{t}: rolled back");
        } else {
            assert_eq!(commit.last(), Some(&EventKind::Finished), "{t}: {commit:?}");
            assert_eq!(name().await.as_deref(), Some("d"), "{t}: committed");
        }
        // A probe only runs inside a transaction: a plain COMMIT outside one
        // is the server's to answer.
        ok(&format!("UPDATE {t} SET name = 'a'")).await;
    };
    for (db, pg) in [
        (rt_testutil::pg(14), true),
        (rt_testutil::pg(17), true),
        (rt_testutil::mysql("8.0"), false),
        (rt_testutil::mysql("8.4"), false),
        (rt_testutil::mariadb("11.4"), false),
    ] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            common::real::ok(service, events, s, "CREATE TABLE tx_end (name TEXT)").await;
            common::real::ok(service, events, s, "INSERT INTO tx_end VALUES ('a')").await;
            run(service, events, s, "tx_end", pg).await;
        });
    }
    on_sqlite(async |service, events, connection, _| {
        let s = service.open_session(connection);
        common::real::ok(service, events, s, "INSERT INTO t (name) VALUES ('a')").await;
        run(service, events, s, "t", false).await;
    });
}

/// Review 2026-12-08: a script's last BEGIN or COMMIT is what it leaves,
/// not its first statement's: `UPDATE …; COMMIT` closes the transaction.
#[test]
fn a_script_ending_a_transaction_ends_it() {
    let run = async |service: &SessionService, events: &EventRx, s: SessionId, t: &str| {
        let statements = [
            format!("BEGIN; UPDATE {t} SET name = 'b'"),
            format!("UPDATE {t} SET name = 'c'; COMMIT"),
            format!("SELECT name FROM {t}"),
        ];
        let statements: Vec<&str> = statements.iter().map(String::as_str).collect();
        let got = states(service, events, s, &statements).await;
        assert_eq!(got, [Some(true), Some(false), None], "{t}");
    };
    for db in [rt_testutil::pg(17), rt_testutil::mysql("8.4")] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            common::real::ok(service, events, s, "CREATE TABLE tx_s (name TEXT)").await;
            common::real::ok(service, events, s, "INSERT INTO tx_s VALUES ('a')").await;
            run(service, events, s, "tx_s").await;
        });
    }
    // SQLite runs one statement a job, and its driver says the status.
}

/// MySQL and MariaDB commit an open transaction before DDL: the tab must
/// not still say one is open, so closing it asks nothing, and ROLLBACK
/// can't take back what came before (2026-12-09). Postgres DDL is
/// transactional: the transaction stays open. A MySQL DDL that doesn't
/// parse commits nothing, so the transaction stays open after it.
#[test]
fn ddl_ends_a_mysql_transaction() {
    for (db, commits) in [
        (rt_testutil::mysql("8.4"), true),
        (rt_testutil::mariadb("11.4"), true),
        (rt_testutil::pg(17), false),
    ] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            common::real::ok(service, events, s, "CREATE TABLE tx_d (name TEXT)").await;
            let opened = states(
                service,
                events,
                s,
                &["BEGIN", "INSERT INTO tx_d VALUES ('a')"],
            )
            .await;
            assert_eq!(opened, [Some(true), None]);
            // (On Postgres it would fail the transaction.)
            if commits {
                let typo = until_end(
                    events,
                    service.submit(s, query("CREATE TABEL tx_x (a INT)")),
                )
                .await;
                assert!(
                    !typo.iter().any(|k| matches!(k, EventKind::TxState { .. })),
                    "{typo:?}"
                );
            }
            let ddl = states(service, events, s, &["CREATE TABLE tx_d2 (a INT)"]).await;
            assert_eq!(ddl, [commits.then_some(false)], "commits: {commits}");
            if !commits {
                common::real::ok(service, events, s, "ROLLBACK").await;
            }
            let n = common::real::value(
                events,
                service.submit(s, query("SELECT count(*) FROM tx_d")),
            )
            .await;
            assert_eq!(n.as_deref(), Some(if commits { "1" } else { "0" }));
        });
    }
}

/// With `autocommit = 0`, MySQL opens a transaction at the first write,
/// with no BEGIN: the tab must say so, or closing it would throw the write
/// away without asking (2026-12-09).
#[test]
fn autocommit_off_opens_a_mysql_transaction() {
    for db in [rt_testutil::mysql("8.4"), rt_testutil::mariadb("11.4")] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            common::real::ok(service, events, s, "CREATE TABLE tx_a (name TEXT)").await;
            let got = states(
                service,
                events,
                s,
                &[
                    "SET autocommit = 0",
                    "INSERT INTO tx_a VALUES ('a')",
                    "COMMIT",
                    "INSERT INTO tx_a VALUES ('b')",
                    "SET autocommit = 1",
                ],
            )
            .await;
            assert_eq!(
                got,
                [None, Some(true), Some(false), Some(true), Some(false)]
            );
        });
    }
}
