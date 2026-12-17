//! Sorted pages, as `rt_sql::browse::table_query` builds them, equal a
//! hand-written `ORDER BY` on each engine, NULLs included. Each sort is read
//! in pages of 4, so the key's tie-break is what keeps pages from
//! overlapping. Filtered (a bound value, a raw condition) they still equal
//! the hand-written query: their WHERE goes into the key-first page's
//! subquery. Servers whose `RT_TEST_*` URL is unset are skipped.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use rt_core::{TableRef, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_sql::browse::{SortKey, table_query};
use rt_sql::filter::{Filter, Filters, Op, RawWhere};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

const SETUP: &[&str] = &[
    "CREATE TABLE sorted (id INT PRIMARY KEY, grp INT, label VARCHAR(20))",
    "INSERT INTO sorted VALUES \
     (1, 2, 'b'), (2, NULL, 'a'), (3, 1, NULL), (4, 2, 'a'), (5, NULL, NULL), \
     (6, 1, 'c'), (7, 3, 'b'), (8, 2, NULL), (9, NULL, 'c'), (10, 1, 'a')",
];

async fn ids(s: &mut Box<dyn Session>, sql: &str, params: &[Value]) -> Vec<String> {
    let (r, events) = collect(s, sql, params).await;
    assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}: {events:?}");
    events
        .into_iter()
        .filter_map(|e| match e {
            ResultEvent::Rows(b) => Some(b),
            _ => None,
        })
        .flatten()
        .map(|row| match &row[0] {
            Value::Null => "NULL".to_string(),
            v => v.as_text().unwrap_or("?").to_string(),
        })
        .collect()
}

async fn check(name: &str, db: TestDb, nulls_first: bool) {
    db.exec_statements(SETUP).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = rt_sql::Dialect::for_server(s.server()).unwrap();
    let t = TableRef::new("sorted");
    let key = ["id".to_string()];
    let by = |column: &str, descending| SortKey {
        column: column.into(),
        descending,
    };
    let cases = [
        (vec![by("grp", false)], "grp, id"),
        (vec![by("grp", true)], "grp DESC, id"),
        (
            vec![by("label", false), by("grp", true)],
            "label, grp DESC, id",
        ),
        (vec![by("grp", false), by("id", true)], "grp, id DESC"),
    ];
    for (sort, hand) in cases {
        let mut paged = Vec::new();
        for page in 0..3 {
            let sql = table_query(&d, &t, &Default::default(), &sort, &key, 4, page * 4);
            paged.extend(ids(&mut s, &sql.text, &sql.params).await);
        }
        let want = ids(
            &mut s,
            &format!("SELECT * FROM sorted ORDER BY {hand}"),
            &[],
        )
        .await;
        assert_eq!(paged, want, "{name}: ORDER BY {hand}");
    }
    // Filtered: a bound value, then a raw condition, sorted off the key.
    let grp = common::table_schema(&mut s, &d, &t)
        .await
        .column("grp")
        .unwrap()
        .ty
        .clone();
    let bound = Filters {
        any: false,
        raw: None,
        items: vec![Filter {
            column: "grp".into(),
            ty: grp,
            op: Op::Ne,
            values: vec!["3".into()],
        }],
    };
    let raw = Filters {
        raw: RawWhere::new(&d, &t, "label IS NOT NULL OR grp = 1").unwrap(),
        ..Filters::default()
    };
    for (filters, hand) in [(bound, "grp <> 3"), (raw, "label IS NOT NULL OR grp = 1")] {
        let sort = [by("label", true), by("grp", false)];
        let mut paged = Vec::new();
        for page in 0..3 {
            let sql = table_query(&d, &t, &filters, &sort, &key, 3, page * 3);
            paged.extend(ids(&mut s, &sql.text, &sql.params).await);
        }
        let order = "label DESC, grp, id";
        let want = ids(
            &mut s,
            &format!("SELECT * FROM sorted WHERE {hand} ORDER BY {order}"),
            &[],
        )
        .await;
        assert!(!want.is_empty() && want.len() < 10, "{name}: {want:?}");
        assert_eq!(paged, want, "{name}: WHERE {hand} ORDER BY {order}");
    }
    // Where the NULLs went: the server's own choice, which the grid keeps.
    let sql = table_query(
        &d,
        &t,
        &Default::default(),
        &[by("grp", false)],
        &key,
        300,
        0,
    );
    let first = ids(&mut s, &sql.text, &sql.params).await[0].clone();
    let want = if nulls_first { "2" } else { "3" };
    assert_eq!(first, want, "{name}: NULLs first = {nulls_first}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sorted_pages_match_a_hand_written_order_by() {
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            check(&format!("postgres {v}"), db, false).await;
        }
    }
    for v in ["8.0", "8.4"] {
        if let Some(db) = rt_testutil::mysql(v) {
            check(&format!("mysql {v}"), db, true).await;
        }
    }
    if let Some(db) = rt_testutil::mariadb("11.4") {
        check("mariadb 11.4", db, true).await;
    }
    check("sqlite", rt_testutil::sqlite(), true).await;
    check("duckdb", rt_testutil::duckdb(), false).await;
}
