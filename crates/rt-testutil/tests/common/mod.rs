//! Helpers shared by the integration tests that read rows and table
//! structure through a real session (`filters`, `change_sets`, `inserts`).
// Each test crate uses some of these.
#![allow(dead_code, clippy::unwrap_used)]

use rt_core::{CatalogData, CatalogRequest, TableRef, TableSchema, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_sql::Dialect;
use rt_testutil::session_suite::collect;

/// The rows `sql` returns; it must complete.
pub async fn rows(s: &mut Box<dyn Session>, sql: &str, params: &[Value]) -> Vec<Vec<Value>> {
    let (r, events) = collect(s, sql, params).await;
    assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}: {events:?}");
    events
        .into_iter()
        .filter_map(|e| match e {
            ResultEvent::Rows(b) => Some(b),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The table's structure as the app reads it (the catalog).
pub async fn table_schema(s: &mut Box<dyn Session>, d: &Dialect, table: &TableRef) -> TableSchema {
    let req = CatalogRequest::Table(table.clone());
    let mut results = Vec::new();
    for q in rt_sql::catalog::queries(d, &req).unwrap() {
        results.push(rows(s, &q.text, &q.params).await);
    }
    match rt_sql::catalog::parse(d, &req, &results) {
        Ok(CatalogData::Table(schema)) => (*schema).clone(),
        other => panic!("no table structure: {other:?}"),
    }
}
