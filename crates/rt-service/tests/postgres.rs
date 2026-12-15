//! The service on a real Postgres (M1-04's done-when for M1-35 and M1-12).
//! Skips when `RT_TEST_PG17` is unset.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{on_server, query, value};
use common::{names, until_end};
use rt_core::{DbError, Value};
use rt_service::{EventKind, EventRx, SessionService};

fn on_pg(
    startup_sql: Option<&str>,
    test: impl AsyncFnOnce(&SessionService, &EventRx, rt_service::Connecting, &rt_testutil::TestDb),
) {
    on_server(rt_testutil::pg(17), startup_sql, test);
}

#[test]
fn startup_sql_runs_once_per_session_on_postgres() {
    on_pg(
        Some("CREATE TEMP TABLE started (n int); INSERT INTO started VALUES (1);"),
        async |service, events, c, _| {
            let tab = service.open_session(c.connection);
            for s in [c.metadata, tab, tab] {
                let job = service.submit(s, query("SELECT count(*) FROM started"));
                assert_eq!(value(events, job).await.as_deref(), Some("1"));
            }
        },
    );
}

/// Kills the session's backend from outside, as a restart or an idle timeout would.
async fn kill(
    service: &SessionService,
    events: &EventRx,
    session: rt_service::SessionId,
    db: &rt_testutil::TestDb,
) {
    let pid = value(
        events,
        service.submit(session, query("SELECT pg_backend_pid()")),
    )
    .await
    .unwrap();
    db.exec(&format!("SELECT pg_terminate_backend({pid})"))
        .unwrap();
    // The server's FATAL reaches the client before our next query.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}

#[test]
fn a_killed_backend_is_reported_and_the_next_job_reconnects() {
    on_pg(
        Some("SET application_name = 'rt-reconnect'"),
        async |service, events, c, db| {
            kill(service, events, c.metadata, db).await;
            let lost = service.submit(c.metadata, query("SELECT 1"));
            assert_eq!(
                until_end(events, lost).await,
                [
                    EventKind::Started,
                    EventKind::Disconnected {
                        in_transaction: false
                    },
                    EventKind::Failed(DbError::ConnectionLost)
                ]
            );
            let job = service.submit(
                c.metadata,
                query("SELECT current_setting('application_name')"),
            );
            let kinds = until_end(events, job).await;
            assert_eq!(
                names(&kinds),
                [
                    "Started",
                    "Connected",
                    "ResultStarted",
                    "Rows",
                    "ResultDone",
                    "Finished"
                ]
            );
            assert!(
                kinds.contains(&EventKind::Rows(vec![vec![Value::text("rt-reconnect")]])),
                "startup SQL ran again"
            );
        },
    );
}

#[test]
fn a_killed_backend_inside_a_transaction_says_so() {
    on_pg(None, async |service, events, c, db| {
        let tab = service.open_session(c.connection);
        for sql in ["BEGIN", "CREATE TEMP TABLE x (n int)"] {
            assert_eq!(
                until_end(events, service.submit(tab, query(sql)))
                    .await
                    .last(),
                Some(&EventKind::Finished)
            );
        }
        kill(service, events, tab, db).await;
        let lost = service.submit(tab, query("SELECT 1"));
        assert!(
            until_end(events, lost)
                .await
                .contains(&EventKind::Disconnected {
                    in_transaction: true
                })
        );
        // The new session starts outside any transaction: the temp table from
        // the lost one is gone, nothing was replayed.
        let next = service.submit(tab, query("SELECT to_regclass('pg_temp.x')::text"));
        assert_eq!(value(events, next).await, None);
        // After a commit the transaction is over.
        for sql in ["BEGIN", "COMMIT"] {
            until_end(events, service.submit(tab, query(sql))).await;
        }
        kill(service, events, tab, db).await;
        let lost = service.submit(tab, query("SELECT 1"));
        assert!(
            until_end(events, lost)
                .await
                .contains(&EventKind::Disconnected {
                    in_transaction: false
                })
        );
    });
}

/// Review 2026-12-08: `standard_conforming_strings = off` (a startup or
/// server default) is undone at open, so a backslash in `'…'` is plain
/// text, as the splitter and classifier read it.
#[test]
fn the_session_reads_sql_as_the_splitter_does() {
    on_pg(
        Some("SET standard_conforming_strings = off"),
        async |service, events, c, _| {
            let job = service.submit(c.metadata, query("SHOW standard_conforming_strings"));
            assert_eq!(value(events, job).await.as_deref(), Some("on"));
            let job = service.submit(c.metadata, query(r"SELECT 'a\'"));
            assert_eq!(value(events, job).await.as_deref(), Some(r"a\"));
        },
    );
}

/// Review 2026-12-08: inside a transaction, a statement that can't be
/// described fails with its own error, not "current transaction is
/// aborted" (which its failed description caused).
#[test]
fn a_failed_statement_in_a_transaction_says_why() {
    on_pg(None, async |service, events, c, _| {
        let s = c.metadata;
        let kinds = until_end(events, service.submit(s, query("BEGIN"))).await;
        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
        let job = service.submit(s, query("SELECT * FROM rt_no_such_table"));
        let kinds = until_end(events, job).await;
        let Some(EventKind::Failed(e)) = kinds.last() else {
            panic!("{kinds:?}");
        };
        let text = format!("{e:?}");
        assert!(
            text.contains("42P01") && text.contains("rt_no_such_table"),
            "{text}"
        );
        until_end(events, service.submit(s, query("ROLLBACK"))).await;
    });
}

/// `SELECT … INTO name` makes a table: the sidebar reads the schema again,
/// as after `CREATE TABLE` (2026-12-09).
#[test]
fn select_into_a_new_table_changes_the_schema() {
    on_pg(None, async |service, events, c, db| {
        let tab = service.open_session(c.connection);
        let job = service.submit(tab, query("SELECT 1 AS a INTO rt_into_probe"));
        let kinds = until_end(events, job).await;
        db.exec("DROP TABLE IF EXISTS rt_into_probe").unwrap();
        assert!(names(&kinds).contains(&"SchemaChanged"), "{kinds:?}");
        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
        // Its count is the rows it put in the table, as CREATE TABLE … AS.
        assert!(
            kinds.contains(&EventKind::ResultDone { affected: Some(1) }),
            "{kinds:?}"
        );
    });
}
