//! `Job::Read`: the app says what it wants to read and the service builds
//! the statement. A page, a count, a value whole, a delete's reach and a
//! table's export, on SQLite (always there) and each configured server.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{ok, on_server};
use common::until_end;
use rt_core::{ColumnType, TableRef, TypeCategory, Value};
use rt_service::formats::{CsvOptions, Format};
use rt_service::{EventKind, EventRx, Exported, Job, JobId, KeyValue, Read, Rows};
use rt_sql::browse::SortKey;
use rt_sql::filter::{Filter, Filters, Op};
use rt_sql::relations::Link;

/// The rows a job sent, every value as text (`None` for NULL).
async fn rows(events: &EventRx, job: JobId) -> Vec<Vec<Option<String>>> {
    let kinds = until_end(events, job).await;
    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
    kinds
        .into_iter()
        .filter_map(|k| match k {
            EventKind::Rows(r) => Some(r),
            _ => None,
        })
        .flatten()
        .map(|r| r.iter().map(|v| v.as_text().map(str::to_string)).collect())
        .collect()
}

fn int() -> ColumnType {
    ColumnType {
        engine_name: "integer".into(),
        category: TypeCategory::Numeric,
    }
}

fn key(id: i64) -> Vec<KeyValue> {
    vec![KeyValue {
        column: "id".into(),
        ty: int(),
        value: Value::Text(id.to_string().into()),
    }]
}

fn text(s: &str) -> Option<String> {
    Some(s.to_string())
}

#[test]
fn reads_are_built_by_the_service() {
    type Named = fn(&rt_testutil::TestDb, &str) -> TableRef;
    let plain: Named = |_, n| TableRef {
        database: None,
        schema: None,
        name: n.into(),
    };
    let in_db: Named = |db, n| TableRef {
        database: Some(db.name().to_string()),
        schema: None,
        name: n.into(),
    };
    let main: Named = |_, n| TableRef::in_schema("main", n);
    let public: Named = |_, n| TableRef::in_schema("public", n);
    // The long note's type: one that holds more than a cell keeps.
    let servers: [(&str, Option<rt_testutil::TestDb>, Named, &str); 4] = [
        ("sqlite", Some(rt_testutil::sqlite()), plain, "TEXT"),
        ("duckdb", Some(rt_testutil::duckdb()), main, "TEXT"),
        ("pg17", rt_testutil::pg(17), public, "TEXT"),
        ("mysql 8.4", rt_testutil::mysql("8.4"), in_db, "LONGTEXT"),
    ];
    for (name, db, named, long_text) in servers {
        // A file database is made by its first use; connecting never makes one.
        if let Some(db) = &db {
            db.exec("SELECT 1").unwrap();
        }
        on_server(db, None, async |service, events, c, db| {
            let s = c.metadata;
            ok(
                service,
                events,
                s,
                "CREATE TABLE rd_p (id INT PRIMARY KEY, name VARCHAR(20))",
            )
            .await;
            ok(
                service,
                events,
                s,
                &format!(
                    "CREATE TABLE rd_c (id INT PRIMARY KEY, \
                     p_id INT REFERENCES rd_p (id), note {long_text})"
                ),
            )
            .await;
            ok(
                service,
                events,
                s,
                "INSERT INTO rd_p VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'b')",
            )
            .await;
            // One note longer than a cell keeps (`Value::CUT_OVER`).
            let long = "x".repeat(rt_core::CUT_OVER + 10);
            ok(
                service,
                events,
                s,
                &format!("INSERT INTO rd_c VALUES (1, 2, '{long}'), (2, 2, 'n'), (3, 4, NULL)"),
            )
            .await;
            let table = |n: &str| named(db, n);
            let filters = Filters {
                any: false,
                items: vec![Filter {
                    column: "name".into(),
                    ty: ColumnType {
                        engine_name: "varchar".into(),
                        category: TypeCategory::Text,
                    },
                    op: Op::Eq,
                    values: vec!["b".into()],
                }],
                raw: None,
            };
            let browsed = Rows {
                table: table("rd_p"),
                filters: filters.clone(),
                sort: vec![SortKey {
                    column: "id".into(),
                    descending: true,
                }],
                key: vec!["id".into()],
            };
            let page = Read::Page {
                rows: browsed.clone(),
                limit: 1,
                offset: 1,
            };
            let job = service.submit(s, Job::Read(page));
            assert_eq!(rows(events, job).await, [[text("2"), text("b")]], "{name}");

            let count = Read::Count {
                table: table("rd_p"),
                filters,
            };
            let job = service.submit(s, Job::Read(count));
            assert_eq!(rows(events, job).await, [[text("2")]], "{name}");

            // A value comes whole, where a page cuts it.
            let value = Read::Value {
                table: table("rd_c"),
                column: "note".into(),
                key: key(1),
            };
            let job = service.fetch(c.connection, value);
            assert_eq!(rows(events, job).await, [[Some(long.clone())]], "{name}");

            let reached = Read::Reached {
                links: vec![Link {
                    child: table("rd_c"),
                    columns: vec!["p_id".into()],
                    parent: table("rd_p"),
                    referenced: vec!["id".into()],
                }],
                keys: vec![key(2), key(4)],
            };
            let job = service.fetch(c.connection, reached);
            assert_eq!(rows(events, job).await, [[text("3")]], "{name}");

            let nothing = Read::Reached {
                links: vec![],
                keys: vec![key(1)],
            };
            let job = service.fetch(c.connection, nothing);
            let kinds = until_end(events, job).await;
            assert!(
                matches!(kinds.last(), Some(EventKind::Failed(_))),
                "{name}: {kinds:?}"
            );

            let path = std::env::temp_dir().join(format!(
                "rt-reads-{}-{}.csv",
                std::process::id(),
                name.replace(' ', "-")
            ));
            let csv = Format::Csv(CsvOptions::default());
            let job =
                service.export_from(c.connection, Exported::Table(browsed), path.clone(), csv);
            let kinds = until_end(events, job).await;
            assert_eq!(
                kinds.last(),
                Some(&EventKind::Finished),
                "{name}: {kinds:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "id,name\n4,b\n2,b\n",
                "{name}"
            );
            std::fs::remove_file(&path).unwrap();
        });
    }
}
