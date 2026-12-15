//! M1-32 on PG 14 and 17: `rt_sql::ddl::create_table` for every table of a
//! fixture, run in a fresh database, gives the same catalog back.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use catalog_common::{load, session};
use rt_core::{CatalogData, CatalogRequest, ObjectKind, TableRef, TableSchema};
use rt_driver::{ExecOutcome, Session};
use rt_sql::{Dialect, ddl, quote_ident};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

/// Every table's schema, in catalog order.
async fn tables(s: &mut Box<dyn Session>, db: &TestDb, skip: &[&str]) -> Vec<TableSchema> {
    let request = CatalogRequest::Objects {
        database: db.name().to_string(),
    };
    let CatalogData::Objects(objects) = load(s, &request).await else {
        panic!()
    };
    let mut out = Vec::new();
    for o in objects {
        if o.kind != ObjectKind::Table || skip.contains(&o.name.as_str()) {
            continue;
        }
        let table = TableRef {
            database: None,
            schema: o.schema,
            name: o.name,
        };
        let CatalogData::Table(schema) = load(s, &CatalogRequest::Table(table)).await else {
            panic!()
        };
        out.push((*schema).clone());
    }
    out
}

async fn exec(s: &mut Box<dyn Session>, sql: &str) {
    let (r, events) = collect(s, sql, &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}: {events:?}");
}

/// Loads `fixture`, recreates its tables from generated DDL in a fresh
/// database (types and schemas first, referenced tables before referencing
/// ones), and compares the two catalogs table by table.
async fn round_trip(version: u32, fixture: &str, skip: &[&str]) {
    let (Some(source), Some(fresh)) = (rt_testutil::pg(version), rt_testutil::pg(version)) else {
        return;
    };
    source.load_fixture(fixture).unwrap();
    let mut s = session(&source).await;
    let d = Dialect::for_server(s.server());
    let original = tables(&mut s, &source, skip).await;
    assert!(!original.is_empty());

    let mut f = session(&fresh).await;
    let script = std::fs::read_to_string(rt_testutil::fixtures_dir().join(fixture)).unwrap();
    for line in script.lines().filter(|l| l.starts_with("CREATE TYPE")) {
        exec(&mut f, line.trim_end_matches(';')).await;
    }
    let mut schemas: Vec<&str> = original
        .iter()
        .filter_map(|t| t.table.schema.as_deref())
        .filter(|s| *s != "public")
        .collect();
    schemas.dedup();
    for schema in schemas {
        exec(
            &mut f,
            &format!("CREATE SCHEMA {}", quote_ident(&d, schema)),
        )
        .await;
    }
    let mut pending: Vec<&TableSchema> = original.iter().collect();
    let mut created: Vec<TableRef> = Vec::new();
    while !pending.is_empty() {
        let before = pending.len();
        let mut i = 0;
        while i < pending.len() {
            let t = pending[i];
            let ready = t
                .foreign_keys
                .iter()
                .all(|fk| fk.references == t.table || created.contains(&fk.references));
            if !ready {
                i += 1;
                continue;
            }
            for stmt in ddl::create_table(&d, t).unwrap() {
                exec(&mut f, &stmt).await;
            }
            created.push(t.table.clone());
            pending.remove(i);
        }
        assert!(
            pending.len() < before,
            "foreign keys in a cycle: {pending:?}"
        );
    }

    let recreated = tables(&mut f, &fresh, skip).await;
    assert_eq!(recreated.len(), original.len());
    for (a, b) in original.iter().zip(&recreated) {
        // `create_table` leaves triggers out: each needs its function.
        let a = TableSchema {
            triggers: vec![],
            ..a.clone()
        };
        assert_eq!(&a, b, "PG {version}: {}", a.table.name);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys_round_trip() {
    for v in [14, 17] {
        round_trip(v, "postgres/keys.sql", &[]).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn types_round_trip() {
    for v in [14, 17] {
        round_trip(v, "postgres/types.sql", &[]).await;
    }
}

/// Foreign keys, checks, indexes and comments; partitioning isn't in the
/// model, so the partitioned table and its partition are left out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_shapes_round_trip() {
    for v in [14, 17] {
        round_trip(v, "postgres/catalog.sql", &["events", "events_2026"]).await;
    }
}

/// Review 2026-12-08: an EXCLUDE constraint is in the generated DDL and
/// comes back the same; an invalid unique index (a failed `CREATE UNIQUE
/// INDEX CONCURRENTLY`) is neither listed nor a key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exclusions_and_invalid_indexes() {
    for version in [14, 17] {
        let (Some(source), Some(fresh)) = (rt_testutil::pg(version), rt_testutil::pg(version))
        else {
            continue;
        };
        let mut s = session(&source).await;
        let d = Dialect::for_server(s.server());
        exec(
            &mut s,
            "CREATE TABLE rt_x (id int PRIMARY KEY, v int, r int4range, \
             CONSTRAINT rt_x_no_overlap EXCLUDE USING gist (r WITH &&))",
        )
        .await;
        exec(
            &mut s,
            "INSERT INTO rt_x VALUES (1, 5, '[1,2)'), (2, 5, '[3,4)')",
        )
        .await;
        let (r, _) = collect(
            &mut s,
            "CREATE UNIQUE INDEX CONCURRENTLY rt_x_v ON rt_x (v)",
            &[],
        )
        .await;
        assert!(r.is_err(), "PG {version}: duplicates make it fail");
        let table = TableRef {
            database: None,
            schema: Some("public".into()),
            name: "rt_x".into(),
        };
        let CatalogData::Table(schema) = load(&mut s, &CatalogRequest::Table(table)).await else {
            panic!()
        };
        assert_eq!(schema.exclusions.len(), 1, "PG {version}: {schema:?}");
        assert!(
            schema.exclusions[0]
                .expression
                .starts_with("EXCLUDE USING gist"),
            "{:?}",
            schema.exclusions
        );
        assert!(
            !schema.indexes.iter().any(|i| i.name == "rt_x_v")
                && !schema.unique_keys.iter().any(|u| u.columns == ["v"]),
            "PG {version}: the invalid index: {schema:?}"
        );
        let mut f = session(&fresh).await;
        for stmt in ddl::create_table(&d, &schema).unwrap() {
            exec(&mut f, &stmt).await;
        }
        let again = tables(&mut f, &fresh, &[]).await;
        assert_eq!(again[0].exclusions, schema.exclusions, "PG {version}");
    }
}
