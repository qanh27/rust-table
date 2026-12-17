//! On PG 14 and 17: `rt_sql`'s Postgres catalog queries run through
//! the real driver session (bound parameters, binary rows) and parse into
//! the schema model. One snapshot per fixture serves both versions; it was
//! reviewed against `psql -c '\d+ <table>'`.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use catalog_common::{catalog_text, relations_text, schema_text, session};
use rt_core::{CatalogRequest, TableRef};
use rt_driver::ExecOutcome;
use rt_sql::{Dialect, catalog};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

fn servers() -> Vec<(u32, TestDb)> {
    [14, 17]
        .into_iter()
        .filter_map(|v| rt_testutil::pg(v).map(|db| (v, db)))
        .collect()
}

/// PG 14's `pg_get_viewdef` qualifies a view's columns with their table
/// (`k_pk.id`); 16 and later leave them bare when unambiguous. The bodies
/// of `CREATE VIEW` lines are compared without that, so one snapshot serves
/// both versions.
fn as_pg17(version: u32, text: String) -> String {
    if version >= 16 {
        return text;
    }
    let mut in_view = false;
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with("CREATE VIEW") || line.starts_with("CREATE MATERIALIZED VIEW") {
            in_view = true;
        } else if line.starts_with("== ") || line.ends_with("):") || line.starts_with("enum ") {
            // A section, or the next definition's heading (`schema_text`).
            in_view = false;
        } else if in_view {
            out += &unqualified(line);
            out.push('\n');
            continue;
        }
        out += line;
        out.push('\n');
    }
    out
}

/// `line` without `table.` before a column name. Postgres before 16
/// prints a one-table view's columns qualified by the table; the
/// fixtures' join views use one-letter aliases, which every version keeps.
fn unqualified(line: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    for ch in line.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
        } else if ch == '.' && word.len() > 1 && !word.starts_with(|c: char| c.is_ascii_digit()) {
            word.clear();
        } else {
            out += &word;
            word.clear();
            out.push(ch);
        }
    }
    out + &word
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys() {
    for (v, db) in servers() {
        db.load_fixture("postgres/keys.sql").unwrap();
        insta::assert_snapshot!("keys", as_pg17(v, catalog_text(&db).await));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn types() {
    for (v, db) in servers() {
        db.load_fixture("postgres/types.sql").unwrap();
        insta::assert_snapshot!("types", as_pg17(v, catalog_text(&db).await));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_shapes() {
    for (v, db) in servers() {
        db.load_fixture("postgres/catalog.sql").unwrap();
        insta::assert_snapshot!("catalog_shapes", as_pg17(v, catalog_text(&db).await));
    }
}

/// The overview's reads: keys, indexes, view sources, definitions and id
/// columns, over both fixtures with keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relations() {
    for (v, db) in servers() {
        db.load_fixture("postgres/catalog.sql").unwrap();
        db.load_fixture("postgres/keys.sql").unwrap();
        insta::assert_snapshot!(
            "relations",
            as_pg17(v, relations_text(&db, db.name()).await)
        );
    }
}

/// Schema diff's read: every table at once, as each alone reads, and
/// the text of every view, routine and trigger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schema_model() {
    for (v, db) in servers() {
        db.load_fixture("postgres/catalog.sql").unwrap();
        db.load_fixture("postgres/keys.sql").unwrap();
        insta::assert_snapshot!(
            "schema_model",
            as_pg17(v, schema_text(&db, db.name(), Some("public")).await)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_table_is_an_error() {
    let Some(db) = rt_testutil::pg(17) else {
        return;
    };
    let mut s = session(&db).await;
    let d = Dialect::for_server(s.server()).unwrap();
    let request = CatalogRequest::Table(TableRef::new("nope"));
    let mut results = Vec::new();
    for q in catalog::queries(&d, &request).unwrap() {
        let (r, _) = collect(&mut s, &q.text, &q.params).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        results.push(vec![]);
    }
    assert!(catalog::parse(&d, &request, &results).is_err());
}

/// `read_all` (every statement sent before the first answer)
/// returns exactly what running them one by one does: every request, on
/// every table of every fixture, and for a missing table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_all_matches_one_by_one() {
    use rt_core::{CatalogData, ObjectKind, Value};
    for (_, db) in servers() {
        for fixture in ["keys", "types", "catalog"] {
            db.load_fixture(&format!("postgres/{fixture}.sql")).unwrap();
        }
        let mut s = session(&db).await;
        let d = Dialect::for_server(s.server()).unwrap();
        let CatalogData::Objects(objects) = catalog_common::load(
            &mut s,
            &CatalogRequest::Objects {
                database: db.name().to_string(),
            },
        )
        .await
        else {
            panic!()
        };
        let mut requests = vec![
            CatalogRequest::Databases,
            CatalogRequest::Table(TableRef::new("nope")),
        ];
        for o in objects.iter().filter(|o| {
            matches!(
                o.kind,
                ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
            )
        }) {
            let t = TableRef {
                database: None,
                schema: o.schema.clone(),
                name: o.name.clone(),
            };
            requests.push(CatalogRequest::Table(t.clone()));
            requests.push(CatalogRequest::Ddl(t));
        }
        assert!(requests.len() > 10, "{}", requests.len());
        for request in requests {
            let queries = catalog::queries(&d, &request).unwrap();
            let mut one_by_one: Vec<Vec<Vec<Value>>> = Vec::new();
            for q in &queries {
                let (r, events) = collect(&mut s, &q.text, &q.params).await;
                assert_eq!(r, Ok(ExecOutcome::Completed), "{}", q.text);
                one_by_one.push(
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
            let together = s
                .read_all(&queries)
                .await
                .unwrap_or_else(|| panic!("sent one by one: {request:?}"));
            let together: Vec<_> = together.into_iter().map(Result::unwrap).collect();
            assert_eq!(together, one_by_one, "{request:?}");
        }
    }
}

/// A unique index the user made (not a constraint) on a quoted, descending
/// column is the table's row key; an expression index isn't (index
/// parts are SQL, so the quoted name never matched).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_unique_index_on_a_quoted_descending_column_is_a_key() {
    use rt_core::{CatalogData, RowKey};
    for (_, db) in servers() {
        let mut s = session(&db).await;
        for sql in [
            "DROP TABLE IF EXISTS keyed_by_index",
            "CREATE TABLE keyed_by_index (\"Mixed Case\" int NOT NULL, code text NOT NULL)",
            "CREATE UNIQUE INDEX keyed_by_index_lower ON keyed_by_index (lower(code))",
            "CREATE UNIQUE INDEX keyed_by_index_mixed ON keyed_by_index (\"Mixed Case\" DESC)",
        ] {
            let (r, _) = collect(&mut s, sql, &[]).await;
            assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}");
        }
        let CatalogData::Table(schema) = catalog_common::load(
            &mut s,
            &CatalogRequest::Table(TableRef::new("keyed_by_index")),
        )
        .await
        else {
            panic!()
        };
        let keys: Vec<_> = schema.indexes.iter().map(|i| i.key.clone()).collect();
        assert_eq!(keys, [None, Some(vec!["Mixed Case".to_string()])]);
        assert_eq!(
            RowKey::for_table(&schema),
            RowKey::Columns(vec!["Mixed Case".into()])
        );
        let (r, _) = collect(&mut s, "DROP TABLE keyed_by_index", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
    }
}
