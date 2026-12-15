//! M1-10: the job core against fake sessions.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::{names, next, until_end, with_service};
use rt_core::{DbError, Value};
use rt_service::{Event, EventKind, EventRx, Job, JobId, SessionId, SessionService};

fn query(sql: &str) -> Job {
    Job::Query {
        sql: sql.into(),
        params: vec![],
    }
}

/// An open session: a connection's metadata session, once its `Connect` job
/// has finished (so the next events are the test's own).
async fn session(service: &SessionService, events: &EventRx) -> SessionId {
    let c = service.connect(common::config());
    assert_eq!(
        until_end(events, c.job).await.last(),
        Some(&EventKind::Finished)
    );
    c.metadata
}

fn shape(kinds: &[EventKind]) -> Vec<String> {
    kinds
        .iter()
        .map(|k| match k {
            EventKind::Rows(r) => format!("Rows({})", r.len()),
            EventKind::ResultStarted(c) => format!("ResultStarted({})", c.len()),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_jobs_events_arrive_in_order() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        let job = service.submit(s, query("SELECT rows 2500"));
        assert_eq!(
            shape(&until_end(events, job).await),
            [
                "Started",
                "ResultStarted(1)",
                "Rows(1000)",
                "Rows(1000)",
                "Rows(500)",
                "ResultDone { affected: None }",
                "Finished"
            ]
        );
        let job = service.submit(s, query("UPDATE 3"));
        assert_eq!(
            shape(&until_end(events, job).await),
            ["Started", "ResultDone { affected: Some(3) }", "Finished"]
        );
    });
}

#[test]
fn cancel_stops_a_running_job() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        let job = service.submit(s, query("SELECT sleep"));
        assert_eq!(next(events).await.kind, EventKind::Started);
        let start = std::time::Instant::now();
        service.cancel(job);
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Failed(DbError::Cancelled)]
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        // The session is still there.
        let job = service.submit(s, query("SELECT rows 1"));
        assert_eq!(
            until_end(events, job).await.last(),
            Some(&EventKind::Finished)
        );
    });
}

#[test]
fn a_cancelled_queued_job_never_starts() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        let running = service.submit(s, query("SELECT sleep"));
        let queued = service.submit(s, query("UPDATE 1"));
        assert_eq!(
            next(events).await,
            Event {
                job: running,
                kind: EventKind::Started
            }
        );
        service.cancel(queued);
        service.cancel(running);
        let mut finals = Vec::new();
        while finals.len() < 2 {
            let e = next(events).await;
            assert_ne!(
                e,
                Event {
                    job: queued,
                    kind: EventKind::Started
                },
                "the cancelled job started"
            );
            if matches!(e.kind, EventKind::Failed(_) | EventKind::Finished) {
                finals.push(e);
            }
        }
        assert_eq!(
            finals,
            [
                Event {
                    job: running,
                    kind: EventKind::Failed(DbError::Cancelled)
                },
                Event {
                    job: queued,
                    kind: EventKind::Failed(DbError::Cancelled)
                },
            ]
        );
    });
}

#[test]
fn jobs_on_one_session_run_in_order_and_sessions_run_concurrently() {
    with_service(async |service, events, _| {
        let slow = session(service, events).await;
        let fast = session(service, events).await;
        let sleeping = service.submit(slow, query("SELECT sleep"));
        let behind = service.submit(slow, query("UPDATE 1"));
        let a = service.submit(fast, query("UPDATE 1"));
        let b = service.submit(fast, query("UPDATE 2"));
        let c = service.submit(fast, query("UPDATE 3"));
        let mut finished = Vec::new();
        while finished.len() < 3 {
            let e = next(events).await;
            assert_ne!(
                e.job, behind,
                "a job ran before the one queued ahead of it ended"
            );
            if e.kind == EventKind::Finished {
                finished.push(e.job);
            }
        }
        // The other session's jobs finished, in order, while `sleeping` still runs.
        assert_eq!(finished, [a, b, c]);
        service.cancel(sleeping);
        assert_eq!(
            until_end(events, sleeping).await.last(),
            Some(&EventKind::Failed(DbError::Cancelled))
        );
        assert_eq!(
            until_end(events, behind).await.last(),
            Some(&EventKind::Finished)
        );
    });
}

#[test]
fn a_panic_fails_its_job_and_not_the_service() {
    with_service(async |service, events, _| {
        let broken = session(service, events).await;
        let other = session(service, events).await;
        let job = service.submit(broken, query("SELECT panic"));
        let kinds = until_end(events, job).await;
        assert!(
            matches!(kinds.as_slice(), [.., EventKind::Disconnected { in_transaction: false }, EventKind::Failed(DbError::Other { message, .. })] if message.contains("panicked")),
            "{kinds:?}"
        );
        // Other sessions carry on; the broken one opens a new session.
        let ok = service.submit(other, query("SELECT rows 1"));
        assert_eq!(
            until_end(events, ok).await.last(),
            Some(&EventKind::Finished)
        );
        let again = service.submit(broken, query("UPDATE 1"));
        assert_eq!(
            names(&until_end(events, again).await),
            ["Started", "Connected", "ResultDone", "Finished"]
        );
    });
}

#[test]
fn unknown_and_detached_sessions_fail_jobs() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        service.close_session(s);
        let job = service.submit(s, query("SELECT rows 1"));
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Failed(DbError::ConnectionLost)]
        );
        let job = service.submit(s, query("SELECT rows 1"));
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Failed(DbError::ConnectionLost)]
        );
        // Cancelling something finished or unknown does nothing.
        service.cancel(job);
        service.cancel(JobId(9_999));
    });
}

#[test]
fn errors_and_params_pass_through() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        let job = service.submit(
            s,
            Job::Query {
                sql: "SELEC 1".into(),
                params: vec![Value::text("x")],
            },
        );
        let kinds = until_end(events, job).await;
        assert!(
            matches!(
                kinds.as_slice(),
                [
                    EventKind::Started,
                    EventKind::Failed(DbError::Syntax { .. })
                ]
            ),
            "{kinds:?}"
        );
    });
}

#[test]
fn a_cancelled_job_that_completes_is_still_cancelled() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        let job = service.submit(s, query("SELECT sleep_completes"));
        assert_eq!(next(events).await.kind, EventKind::Started);
        service.cancel(job);
        assert_eq!(
            until_end(events, job).await.last(),
            Some(&EventKind::Failed(DbError::Cancelled))
        );
    });
}

#[test]
fn a_cancel_the_server_missed_is_sent_again() {
    with_service(async |service, events, _| {
        let s = session(service, events).await;
        let job = service.submit(s, query("SELECT late_sleep"));
        assert_eq!(next(events).await.kind, EventKind::Started);
        let start = std::time::Instant::now();
        service.cancel(job);
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Failed(DbError::Cancelled)]
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    });
}
