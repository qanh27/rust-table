//! The service on real MySQL and MariaDB (M1-05's done-when for M1-35, and
//! M1-12's reconnect). Skips when `RT_TEST_MYSQL84` / `RT_TEST_MARIADB114`
//! are unset.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{ok, on_server, query, value};
use common::{names, until_end};
use rt_core::DbError;
use rt_service::{EventKind, EventRx, Job, SessionId, SessionService};
use rt_testutil::TestDb;

fn servers() -> [fn() -> Option<TestDb>; 2] {
    [
        || rt_testutil::mysql("8.4"),
        || rt_testutil::mariadb("11.4"),
    ]
}

#[test]
fn startup_sql_runs_once_per_session_on_mysql() {
    for db in servers() {
        on_server(
            db(),
            Some("SET @started = COALESCE(@started, 0) + 1; SET @also = 'yes'"),
            async |service, events, c, _| {
                let tab = service.open_session(c.connection);
                for s in [c.metadata, tab, tab] {
                    let job = service.submit(s, query("SELECT CONCAT(@started, @also)"));
                    assert_eq!(value(events, job).await.as_deref(), Some("1yes"));
                }
            },
        );
    }
}

#[test]
fn use_database_switches_with_a_statement() {
    for db in servers() {
        let Some(other) = db() else { continue };
        on_server(db(), None, async |service, events, c, first| {
            let job = service.submit(c.metadata, Job::UseDatabase(other.name().to_string()));
            assert_eq!(
                names(&until_end(events, job).await),
                ["Started", "ResultDone", "Finished"]
            );
            let job = service.submit(c.metadata, query("SELECT DATABASE()"));
            assert_eq!(value(events, job).await.as_deref(), Some(other.name()));
            // Another tab still starts on the connection's database.
            let tab = service.open_session(c.connection);
            let job = service.submit(tab, query("SELECT DATABASE()"));
            assert_eq!(value(events, job).await.as_deref(), Some(first.name()));
        });
    }
}

/// Kills the session's connection from outside, as a restart or
/// `wait_timeout` would.
async fn kill(service: &SessionService, events: &EventRx, session: SessionId, db: &TestDb) {
    let id = value(
        events,
        service.submit(session, query("SELECT CONNECTION_ID()")),
    )
    .await
    .unwrap();
    db.exec(&format!("KILL {id}")).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}

#[test]
fn a_killed_connection_is_reported_and_the_next_job_reconnects() {
    for db in servers() {
        on_server(db(), None, async |service, events, c, db| {
            let tab = service.open_session(c.connection);
            ok(service, events, tab, "CREATE TABLE t (n INT)").await;
            ok(service, events, tab, "START TRANSACTION").await;
            ok(service, events, tab, "INSERT INTO t VALUES (1)").await;
            kill(service, events, tab, db).await;
            let kinds = until_end(events, service.submit(tab, query("SELECT 1"))).await;
            assert_eq!(
                kinds,
                [
                    EventKind::Started,
                    EventKind::Disconnected {
                        in_transaction: true
                    },
                    EventKind::Failed(DbError::ConnectionLost)
                ]
            );
            // The uncommitted insert is gone; the new session isn't in a transaction.
            let job = service.submit(tab, query("SELECT COUNT(*) FROM t"));
            assert_eq!(value(events, job).await.as_deref(), Some("0"));
            kill(service, events, tab, db).await;
            let kinds = until_end(events, service.submit(tab, query("SELECT 1"))).await;
            assert!(
                kinds.contains(&EventKind::Disconnected {
                    in_transaction: false
                }),
                "{kinds:?}"
            );
        });
    }
}

/// Review 2026-12-08: a startup (or server) `sql_mode` that changes how
/// SQL is read is undone at open, so `'a\'b'` is one string, as the
/// splitter and classifier read it.
#[test]
fn the_session_reads_sql_as_the_splitter_does() {
    for db in servers() {
        on_server(
            db(),
            Some("SET SESSION sql_mode = 'ANSI,NO_BACKSLASH_ESCAPES,STRICT_ALL_TABLES'"),
            async |service, events, c, _| {
                let job = service.submit(c.metadata, query("SELECT @@SESSION.sql_mode"));
                let mode = value(events, job).await.unwrap_or_default();
                assert!(!mode.contains("ANSI_QUOTES"), "{mode}");
                assert!(!mode.split(',').any(|m| m == "ANSI"), "{mode}");
                assert!(!mode.contains("NO_BACKSLASH_ESCAPES"), "{mode}");
                assert!(
                    mode.contains("STRICT_ALL_TABLES"),
                    "the rest is kept: {mode}"
                );
                assert!(mode.contains("PIPES_AS_CONCAT"), "the rest is kept: {mode}");
                let job = service.submit(c.metadata, query(r"SELECT 'a\'b'"));
                assert_eq!(value(events, job).await.as_deref(), Some("a'b"));
            },
        );
    }
}

/// A session setting changes no rows: no count, so Messages reads "Done"
/// as on Postgres; a write that matched nothing still says 0 (2026-12-09).
#[test]
fn settings_report_no_row_count() {
    for db in [rt_testutil::mysql("8.4"), rt_testutil::mariadb("11.4")] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            ok(service, events, s, "CREATE TABLE st (a INT)").await;
            for (sql, affected) in [
                ("SET autocommit = 1", None),
                ("SET @v = 1", None),
                ("UPDATE st SET a = 2 WHERE a = 1", Some(0)),
            ] {
                let kinds = until_end(events, service.submit(s, query(sql))).await;
                assert!(
                    kinds.contains(&EventKind::ResultDone { affected }),
                    "{sql}: {kinds:?}"
                );
            }
        });
    }
}

/// A procedure's result set streams as a result, then its own count: the
/// SQL tab shows the rows (2026-12-09).
#[test]
fn a_procedures_rows_stream() {
    for db in [rt_testutil::mysql("8.4"), rt_testutil::mariadb("11.4")] {
        on_server(db, None, async |service, events, c, _| {
            let s = c.metadata;
            ok(
                service,
                events,
                s,
                "CREATE PROCEDURE rt_two() SELECT 1 AS a UNION ALL SELECT 2",
            )
            .await;
            let kinds = until_end(events, service.submit(s, query("CALL rt_two()"))).await;
            let rows: usize = kinds
                .iter()
                .map(|k| match k {
                    EventKind::Rows(b) => b.len(),
                    _ => 0,
                })
                .sum();
            assert!(
                kinds
                    .iter()
                    .any(|k| matches!(k, EventKind::ResultStarted(_))),
                "{kinds:?}"
            );
            assert_eq!(rows, 2, "{kinds:?}");
            assert!(
                kinds.iter().any(|k| matches!(k, EventKind::Finished)),
                "{kinds:?}"
            );
        });
    }
}

/// MariaDB's compound statement, as the SQL tab splits a script: the block
/// runs as one statement and its rows come back (2026-12-09).
#[test]
fn an_anonymous_block_runs_whole() {
    on_server(
        rt_testutil::mariadb("11.4"),
        None,
        async |service, events, c, _| {
            let s = c.metadata;
            let d = rt_sql::Dialect::for_server(&rt_core::ServerInfo {
                product: rt_core::Product::MariaDb,
                version: rt_core::Version::new(11, 4, 0),
            });
            let script = "BEGIN NOT ATOMIC DECLARE i INT DEFAULT 2; IF i = 2 THEN SELECT i AS a; END IF; END;\nSELECT 4";
            let parts: Vec<&str> = rt_sql::split::split(&d, script)
                .into_iter()
                .map(|p| &script[p.sql])
                .collect();
            assert_eq!(parts.len(), 2, "{parts:?}");
            let kinds = until_end(events, service.submit(s, query(parts[0]))).await;
            assert!(
                kinds.contains(&EventKind::Rows(vec![vec![rt_core::Value::text("2")]])),
                "{kinds:?}"
            );
            assert!(kinds.contains(&EventKind::Finished), "{kinds:?}");
        },
    );
}
