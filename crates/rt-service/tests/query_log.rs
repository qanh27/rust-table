//! M1-13: the query log.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{config, on_sqlite_with, pin, until_end, with_service};
use rt_core::{CatalogRequest, DbError, Product, TableRef, Value};
use rt_service::{Job, LogEntry};

/// (sql, internal, rows, failed) of each entry: the parts a test can predict.
fn brief(entries: &[LogEntry]) -> Vec<(&str, bool, u64, bool)> {
    entries
        .iter()
        .map(|e| (e.sql.as_str(), e.internal, e.rows, e.error.is_some()))
        .collect()
}

#[test]
fn an_open_table_flow_is_logged_with_its_catalog_queries() {
    on_sqlite_with(
        Some("PRAGMA foreign_keys = ON"),
        async |service, events, c, db| {
            db.exec("INSERT INTO t VALUES (1, 'a'), (2, 'b')").unwrap();
            let after_connect = service.log_since(0);
            assert_eq!(
                brief(&after_connect),
                [("PRAGMA foreign_keys = ON", true, 0, false)]
            );
            let seen = after_connect.last().map_or(0, |e| e.seq);
            // Opening a table: its structure, then its rows in a tab.
            until_end(
                events,
                service.load(c, CatalogRequest::Table(TableRef::new("t"))),
            )
            .await;
            let tab = service.open_session(c);
            let job = service.submit(
                tab,
                Job::Query {
                    sql: "SELECT * FROM t WHERE name <> ?".into(),
                    params: vec![Value::text("secret-value")],
                },
            );
            until_end(events, job).await;
            let failing = service.submit(
                tab,
                Job::Query {
                    sql: "SELECT nope FROM t".into(),
                    params: vec![],
                },
            );
            until_end(events, failing).await;
            let entries = service.log_since(seen);
            // The table's structure: four pragmas, then its triggers.
            let catalog: Vec<_> = entries.iter().take(5).collect();
            assert!(
                catalog.iter().all(|e| e.internal
                    && (e.sql.contains("pragma_") || e.sql.contains("sqlite_master"))
                    && e.error.is_none()),
                "{entries:#?}"
            );
            assert_eq!(catalog[1].rows, 2, "two columns from pragma_table_xinfo");
            assert_eq!(
                brief(&entries[5..]),
                [
                    ("PRAGMA foreign_keys = ON", true, 0, false), // the tab's startup SQL
                    ("SELECT * FROM t WHERE name <> ?", false, 2, false),
                    ("SELECT nope FROM t", false, 0, true),
                ]
            );
            assert!(entries.iter().all(|e| e.connection == c));
            assert_eq!(entries[6].job, job);
            assert!(matches!(
                entries[7].error,
                Some(DbError::Other { .. } | DbError::Syntax { .. })
            ));
            // Bound values are never kept.
            assert!(!format!("{entries:?}").contains("secret-value"));
            // Numbered in order.
            assert!(entries.windows(2).all(|w| w[1].seq == w[0].seq + 1));
        },
    );
}

#[test]
fn use_statements_are_internal_and_affected_rows_are_kept() {
    with_service(async |service, events, fakes| {
        *fakes.product.lock().unwrap() = Some(Product::MySql);
        let c = service.connect(config());
        until_end(events, c.job).await;
        until_end(
            events,
            service.submit(c.metadata, Job::UseDatabase("shop".into())),
        )
        .await;
        until_end(
            events,
            service.submit(
                c.metadata,
                Job::Query {
                    sql: "UPDATE 3".into(),
                    params: vec![],
                },
            ),
        )
        .await;
        let entries = service.log_since(0);
        assert_eq!(
            brief(&entries),
            [
                (pin(Product::MySql).as_str(), true, 0, false),
                ("USE `shop`", true, 0, false),
                ("UPDATE 3", false, 0, false)
            ]
        );
        assert_eq!(entries[2].affected, Some(3));
        assert_eq!(service.log_since(entries[2].seq), []);
    });
}
