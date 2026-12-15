//! Runs `rt_sql`'s catalog queries through a real driver session (bound
//! parameters, binary rows) and prints the parsed result for snapshots.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use rt_core::{CatalogData, CatalogRequest, ObjectKind, RowKey, TableRef, Value};
use rt_driver::{ExecOutcome, Session};
use rt_sql::{Dialect, catalog};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

pub async fn session(db: &TestDb) -> Box<dyn Session> {
    let (cfg, secret) = db.config().unwrap();
    rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap()
}

/// Runs `request`'s queries in order and parses their rows.
pub async fn load(s: &mut Box<dyn Session>, request: &CatalogRequest) -> CatalogData {
    let d = Dialect::for_server(s.server());
    let mut results = Vec::new();
    for q in catalog::queries(&d, request).unwrap() {
        let (r, events) = collect(s, &q.text, &q.params).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{}: {events:?}", q.text);
        let rows: Vec<Vec<Value>> = events
            .into_iter()
            .filter_map(|e| match e {
                rt_driver::ResultEvent::Rows(b) => Some(b),
                _ => None,
            })
            .flatten()
            .collect();
        results.push(rows);
    }
    catalog::parse(&d, request, &results).unwrap()
}

/// The objects of the test database, and every table's schema with its row key.
pub async fn catalog_text(db: &TestDb) -> String {
    let mut s = session(db).await;
    let mut out = String::new();
    let CatalogData::Databases(databases) = load(&mut s, &CatalogRequest::Databases).await else {
        panic!()
    };
    assert!(databases.iter().any(|d| d == db.name()), "{databases:?}");
    let CatalogData::Objects(objects) = load(
        &mut s,
        &CatalogRequest::Objects {
            database: db.name().to_string(),
        },
    )
    .await
    else {
        panic!()
    };
    for o in objects {
        out += &format!(
            "\n== {:?}.{:?} {:?} (table {:?}, about {:?} rows)\n",
            o.schema.as_deref().unwrap_or("-"),
            o.name,
            o.kind,
            o.table,
            o.estimated_rows
        );
        if !matches!(
            o.kind,
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
        ) {
            continue;
        }
        // Postgres names the schema (the session is on the database);
        // MySQL names the database.
        let table = TableRef {
            database: o.schema.is_none().then(|| db.name().to_string()),
            schema: o.schema.clone(),
            name: o.name.clone(),
        };
        let CatalogData::Table(schema) = load(&mut s, &CatalogRequest::Table(table.clone())).await
        else {
            panic!()
        };
        out += &format!("row key: {:?}\n{schema:#?}\n", RowKey::for_table(&schema));
        // The DDL tab's text.
        let CatalogData::Ddl(server) = load(&mut s, &CatalogRequest::Ddl(table)).await else {
            panic!()
        };
        let d = Dialect::for_server(s.server());
        let ddl = rt_sql::ddl::text(&d, &schema, server).unwrap_or_else(|e| format!("({e})"));
        out += &format!("ddl:\n{ddl}\n");
    }
    out
}
