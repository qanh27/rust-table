//! `rt_sql`'s DuckDB catalog queries run through the driver session and
//! parse into the schema model. Reviewed against `duckdb_columns()`,
//! `duckdb_constraints()` and `duckdb_indexes()` for the fixture.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use catalog_common::{catalog_text, load, relations_text, schema_text, session};
use rt_core::{CatalogData, CatalogRequest, TableRef};
use rt_testutil::TestDb;

fn fixture() -> TestDb {
    let db = rt_testutil::duckdb();
    db.load_fixture("duckdb/catalog.sql").unwrap();
    db
}

/// The test file's name, which differs per run, as `<db>`.
fn named(db: &TestDb, text: String) -> String {
    text.replace(&db.database(), "<db>")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_shapes() {
    let db = fixture();
    insta::assert_snapshot!(named(&db, catalog_text(&db).await));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relations() {
    let db = fixture();
    insta::assert_snapshot!(named(&db, relations_text(&db, &db.database()).await));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schema_model() {
    let db = fixture();
    let main = schema_text(&db, &db.database(), Some("main")).await;
    let extra = schema_text(&db, &db.database(), Some("extra")).await;
    insta::assert_snapshot!(named(&db, format!("{main}\n{extra}")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_table_is_an_error() {
    let db = fixture();
    let mut s = session(&db).await;
    let d = rt_sql::Dialect::for_server(s.server()).unwrap();
    let request = CatalogRequest::Table(TableRef::new("nope"));
    let mut results = Vec::new();
    for q in rt_sql::catalog::queries(&d, &request).unwrap() {
        let (r, events) = rt_testutil::session_suite::collect(&mut s, &q.text, &q.params).await;
        r.unwrap();
        results.push(
            events
                .into_iter()
                .filter_map(|e| match e {
                    rt_driver::ResultEvent::Rows(b) => Some(b),
                    _ => None,
                })
                .flatten()
                .collect(),
        );
    }
    assert!(rt_sql::catalog::parse(&d, &request, &results).is_err());
    // A table that is there reads.
    let CatalogData::Table(t) = load(&mut s, &CatalogRequest::Table(TableRef::new("pair"))).await
    else {
        panic!()
    };
    assert_eq!(t.columns.len(), 3);
}
