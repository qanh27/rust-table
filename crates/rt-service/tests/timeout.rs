//! M2-18: the query timeout. A user statement still running past it is
//! cancelled and fails `Timeout`; the session goes on. On fake sessions,
//! then a 60 s sleep with a 2 s timeout on each engine.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::real::{on_server, query, value};
use common::{on_sqlite, until_end, with_service};
use rt_core::{CatalogRequest, DbError};
use rt_service::{EventKind, EventRx, SessionId, SessionService};

async fn last(events: &EventRx, service: &SessionService, s: SessionId, sql: &str) -> EventKind {
    let job = service.submit(s, query(sql));
    until_end(events, job).await.pop().unwrap()
}

#[test]
fn a_statement_past_the_timeout_fails_and_the_session_goes_on() {
    with_service(async |service, events, _| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let s = c.metadata;
        // Off by default.
        assert_eq!(
            last(events, service, s, "SELECT rows 1").await,
            EventKind::Finished
        );
        service.set_query_timeout(Some(Duration::from_millis(100)));
        let started = Instant::now();
        assert_eq!(
            last(events, service, s, "SELECT sleep").await,
            EventKind::Failed(DbError::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        // A server that lets the statement finish when cancelled: still a timeout.
        assert_eq!(
            last(events, service, s, "SELECT sleep_completes").await,
            EventKind::Failed(DbError::Timeout)
        );
        // Quick statements and catalog reads are untouched.
        assert_eq!(
            last(events, service, s, "SELECT rows 1").await,
            EventKind::Finished
        );
        // Off again.
        service.set_query_timeout(None);
        let job = service.submit(s, query("SELECT sleep"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        service.cancel(job);
        assert_eq!(
            until_end(events, job).await.pop(),
            Some(EventKind::Failed(DbError::Cancelled))
        );
    });
}

#[test]
fn sixty_seconds_with_a_two_second_timeout_on_each_engine() {
    let check = async |service: &SessionService, events: &EventRx, s: SessionId, sleep: &str| {
        service.set_query_timeout(Some(Duration::from_secs(2)));
        let started = Instant::now();
        assert_eq!(
            last(events, service, s, sleep).await,
            EventKind::Failed(DbError::Timeout),
            "{sleep}"
        );
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(2) && took < Duration::from_secs(10),
            "{sleep}: {took:?}"
        );
        // Usable afterwards.
        let job = service.submit(s, query("SELECT 7"));
        assert_eq!(value(events, job).await.as_deref(), Some("7"));
    };
    on_server(rt_testutil::pg(17), None, async |service, events, c, _| {
        check(service, events, c.metadata, "SELECT pg_sleep(60)").await;
    });
    on_server(
        rt_testutil::mysql("8.4"),
        None,
        async |service, events, c, _| {
            check(service, events, c.metadata, "SELECT SLEEP(60)").await;
        },
    );
    on_server(
        rt_testutil::mariadb("11.4"),
        None,
        async |service, events, c, _| {
            check(service, events, c.metadata, "SELECT SLEEP(60)").await;
        },
    );
    on_sqlite(async |service, events, connection, _| {
        // No sleep in SQLite: a count that never ends.
        let s = service.open_session(connection);
        check(
            service,
            events,
            s,
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
             SELECT count(*) FROM c",
        )
        .await;
        // The catalog has no timeout.
        let job = service.load(
            connection,
            CatalogRequest::Objects {
                database: "main".into(),
            },
        );
        assert_eq!(
            until_end(events, job).await.pop(),
            Some(EventKind::Finished)
        );
    });
}
