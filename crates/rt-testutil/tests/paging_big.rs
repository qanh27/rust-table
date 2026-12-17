//! A timing check: the first page of a 10-million-row table, and a
//! page far in, through the real driver with `rt_sql::browse::table_query`.
//! Slow to set up (it fills the table), so it is ignored by default:
//! `cargo test -p rt-testutil --test paging_big -- --ignored --nocapture`.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use rt_core::{TableRef, Value};
use rt_driver::{ExecOutcome, ResultEvent};
use rt_sql::browse::{PAGE_SIZE, table_query};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

const ROWS: u64 = 10_000_000;

async fn check(name: &str, db: &TestDb, table: TableRef) {
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = rt_sql::Dialect::for_server(s.server()).unwrap();
    let key = ["id".to_string()];
    for page in [0, 10_000] {
        let sql = table_query(
            &d,
            &table,
            &Default::default(),
            &[],
            &key,
            PAGE_SIZE,
            page * PAGE_SIZE,
        );
        let started = Instant::now();
        let (r, events) = collect(&mut s, &sql.text, &sql.params).await;
        let took = started.elapsed();
        assert_eq!(r, Ok(ExecOutcome::Completed), "{events:?}");
        let rows: Vec<Vec<Value>> = events
            .into_iter()
            .filter_map(|e| match e {
                ResultEvent::Rows(b) => Some(b),
                _ => None,
            })
            .flatten()
            .collect();
        let first = page * PAGE_SIZE + 1;
        assert_eq!(rows.len() as u64, PAGE_SIZE);
        assert_eq!(rows[0][0], Value::text(&first.to_string()), "page {page}");
        assert_eq!(
            rows[rows.len() - 1][0],
            Value::text(&(first + PAGE_SIZE - 1).to_string())
        );
        println!(
            "{name}: page {} of a {ROWS}-row table in {took:?}",
            page + 1
        );
        if page == 0 {
            assert!(
                took < Duration::from_millis(300),
                "{name}: first page took {took:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fills a 10-million-row table"]
async fn ten_million_rows() {
    if let Some(db) = rt_testutil::pg(17) {
        db.exec(&format!(
            "CREATE UNLOGGED TABLE big (id bigint PRIMARY KEY, label text);
             INSERT INTO big SELECT g, 'row ' || g FROM generate_series(1, {ROWS}) g;
             ANALYZE big;"
        ))
        .unwrap();
        check("postgres 17", &db, TableRef::in_schema("public", "big")).await;
    }
    let db = rt_testutil::sqlite();
    db.exec(&format!(
        "CREATE TABLE big (id INTEGER PRIMARY KEY, label TEXT);
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {ROWS})
         INSERT INTO big SELECT x, 'row ' || x FROM n;"
    ))
    .unwrap();
    check("sqlite", &db, TableRef::new("big")).await;
}
