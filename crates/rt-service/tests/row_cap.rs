//! M2-09: the row cap. A capped job sends `cap` rows, then `Paused` and
//! nothing more until `more`; a cancel while paused drops the rest and the
//! session goes on; the query timeout doesn't run out while paused. On
//! SQLite, Postgres 17, MySQL 8.4 and MariaDB 11.4.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::real::{on_server, query, value};
use common::{next, on_sqlite, until_end};
use rt_core::DbError;
use rt_service::{EventKind, EventRx, JobId, SessionId, SessionService};

/// 100,000 rows, the same SQL on every engine.
const ROWS: &str = "WITH d(n) AS (SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 \
     UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 \
     UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) \
     SELECT a.n + 10 * b.n + 100 * c.n + 1000 * e.n + 10000 * f.n AS x \
     FROM d a, d b, d c, d e, d f";
const TOTAL: u64 = 100_000;

/// The job's rows up to its next pause or end, and that event.
async fn rows_until_stop(events: &EventRx, job: JobId) -> (u64, EventKind) {
    let mut rows = 0;
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        match e.kind {
            EventKind::Rows(r) => rows += r.len() as u64,
            k @ (EventKind::Paused { .. } | EventKind::Finished | EventKind::Failed(_)) => {
                return (rows, k);
            }
            _ => {}
        }
    }
}

/// Nothing from `job` for `wait`.
async fn quiet(events: &EventRx, job: JobId, wait: Duration) {
    let end = Instant::now() + wait;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(left, events.recv()).await {
            Ok(Ok(e)) => assert_ne!(e.job, job, "while paused: {:?}", e.kind),
            _ => return,
        }
    }
}

async fn check(service: &SessionService, events: &EventRx, s: SessionId, what: &str) {
    // Pauses at the cap, exactly.
    let job = service.submit_capped(s, query(ROWS), 1_000);
    assert_eq!(
        rows_until_stop(events, job).await,
        (1_000, EventKind::Paused { rows: 1_000 }),
        "{what}"
    );
    quiet(events, job, Duration::from_millis(300)).await;
    // Load more: the next 500.
    service.more(job, 500);
    assert_eq!(
        rows_until_stop(events, job).await,
        (500, EventKind::Paused { rows: 1_500 }),
        "{what}"
    );
    // Load all: the rest, then the end.
    service.more(job, u64::MAX);
    assert_eq!(
        rows_until_stop(events, job).await,
        (TOTAL - 1_500, EventKind::Finished),
        "{what}"
    );

    // A cancel while paused drops the rest promptly; the session goes on.
    let job = service.submit_capped(s, query(ROWS), 1_000);
    assert_eq!(
        rows_until_stop(events, job).await.1,
        EventKind::Paused { rows: 1_000 },
        "{what}"
    );
    let started = Instant::now();
    service.cancel(job);
    assert_eq!(
        until_end(events, job).await.pop(),
        Some(EventKind::Failed(DbError::Cancelled)),
        "{what}"
    );
    assert!(started.elapsed() < Duration::from_secs(5), "{what}");
    let job = service.submit(s, query("SELECT 7"));
    assert_eq!(value(events, job).await.as_deref(), Some("7"), "{what}");

    // Paused past the query timeout: not timed out.
    service.set_query_timeout(Some(Duration::from_millis(300)));
    let job = service.submit_capped(s, query(ROWS), 1_000);
    assert_eq!(
        rows_until_stop(events, job).await.1,
        EventKind::Paused { rows: 1_000 },
        "{what}"
    );
    quiet(events, job, Duration::from_millis(800)).await;
    service.more(job, u64::MAX);
    assert_eq!(
        rows_until_stop(events, job).await,
        (TOTAL - 1_000, EventKind::Finished),
        "{what}"
    );
    service.set_query_timeout(None);

    // Closing the session drops a paused job.
    if what == "SQLite" {
        let job = service.submit_capped(s, query(ROWS), 1_000);
        assert_eq!(
            rows_until_stop(events, job).await.1,
            EventKind::Paused { rows: 1_000 },
            "{what}"
        );
        service.close_session(s);
        assert_eq!(
            until_end(events, job).await.pop(),
            Some(EventKind::Failed(DbError::Cancelled)),
            "{what}"
        );
        return;
    }

    // Uncapped: everything, no pause.
    let job = service.submit(s, query(ROWS));
    assert_eq!(
        rows_until_stop(events, job).await,
        (TOTAL, EventKind::Finished),
        "{what}"
    );
}

#[test]
fn a_capped_query_pauses_resumes_and_cancels_on_each_engine() {
    on_sqlite(async |service, events, connection, _| {
        let s = service.open_session(connection);
        check(service, events, s, "SQLite").await;
    });
    on_server(rt_testutil::pg(17), None, async |service, events, c, _| {
        check(service, events, c.metadata, "Postgres").await;
    });
    on_server(
        rt_testutil::mysql("8.4"),
        None,
        async |service, events, c, _| {
            check(service, events, c.metadata, "MySQL").await;
        },
    );
    on_server(
        rt_testutil::mariadb("11.4"),
        None,
        async |service, events, c, _| {
            check(service, events, c.metadata, "MariaDB").await;
        },
    );
}
