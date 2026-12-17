//! Reconnect after a lost connection, on the fake. The real "kill the
//! backend" twin runs on Postgres (`pg_terminate_backend`).

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{config, names, pin, until_end, with_service};
use rt_core::Product;
use rt_core::{ConnectionConfig, DbError};
use rt_service::{EventKind, Job};

fn query(sql: &str) -> Job {
    Job::Query {
        sql: sql.into(),
        params: vec![],
    }
}

#[test]
fn the_next_job_reconnects_after_a_lost_connection() {
    with_service(async |service, events, fakes| {
        let c = service.connect(ConnectionConfig {
            startup_sql: Some("SET a = 1".into()),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        until_end(events, c.job).await;
        let lost = service.submit(c.metadata, query("SELECT die"));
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
        let next = service.submit(c.metadata, query("UPDATE 2"));
        assert_eq!(
            names(&until_end(events, next).await),
            ["Started", "Connected", "ResultDone", "Finished"]
        );
        assert_eq!(
            fakes
                .sessions_opened
                .load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        // The new session ran the startup SQL again.
        assert_eq!(
            *fakes.log.lock().unwrap(),
            [
                "SET a = 1",
                pin(Product::Postgres).as_str(),
                "SELECT die",
                "SET a = 1",
                pin(Product::Postgres).as_str(),
                "UPDATE 2"
            ]
        );
    });
}

#[test]
fn a_lost_transaction_is_reported_and_not_replayed() {
    with_service(async |service, events, fakes| {
        let c = service.connect(config());
        until_end(events, c.job).await;
        for sql in ["BEGIN", "UPDATE 1"] {
            until_end(events, service.submit(c.metadata, query(sql))).await;
        }
        let lost = service.submit(c.metadata, query("SELECT die"));
        assert!(
            until_end(events, lost)
                .await
                .contains(&EventKind::Disconnected {
                    in_transaction: true
                })
        );
        let next = service.submit(c.metadata, query("UPDATE 2"));
        assert_eq!(
            until_end(events, next).await.last(),
            Some(&EventKind::Finished)
        );
        // Nothing from the lost transaction was sent again.
        assert_eq!(
            *fakes.log.lock().unwrap(),
            [
                pin(Product::Postgres).as_str(),
                "BEGIN",
                "UPDATE 1",
                "SELECT die",
                pin(Product::Postgres).as_str(),
                "UPDATE 2"
            ]
        );
    });
}

#[test]
/// (A failed reopen is retried by the next job: `sessions.rs`.)
fn only_a_lost_connection_closes_the_session() {
    with_service(async |service, events, _| {
        let c = service.connect(config());
        until_end(events, c.job).await;
        until_end(events, service.submit(c.metadata, query("SELECT die"))).await;
        let reopened = service.submit(c.metadata, query("UPDATE 1"));
        assert_eq!(
            names(&until_end(events, reopened).await),
            ["Started", "Connected", "ResultDone", "Finished"]
        );
        // An ordinary error doesn't close the session.
        let bad = service.submit(c.metadata, query("SELEC x"));
        assert!(!names(&until_end(events, bad).await).contains(&"Disconnected"));
        let after = service.submit(c.metadata, query("UPDATE 1"));
        assert_eq!(
            names(&until_end(events, after).await),
            ["Started", "ResultDone", "Finished"]
        );
    });
}
