//! On a real SQLite: the catalog queries from `rt_sql::engines::sqlite::catalog`
//! run on the fixtures and their rows parse into the schema model. Snapshots are
//! reviewed against `sqlite3 <db> .schema`.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use catalog_common::{relations_text, schema_text};
use rt_core::{Product, RowKey, ServerInfo, TableRef, Value, Version};
use rt_sql::engines::sqlite::catalog;
use rt_sql::{Dialect, Sql};
use rt_testutil::TestDb;

fn dialect() -> Dialect {
    Dialect::for_server(&ServerInfo {
        product: Product::Sqlite,
        version: Version::new(3, 54, 1),
    })
    .unwrap()
}

/// Every cell as the SQLite session will give it: text, bytes or NULL.
fn rows(conn: &rusqlite::Connection, sql: &Sql) -> Vec<Vec<Value>> {
    let mut stmt = conn.prepare(&sql.text).unwrap();
    let params: Vec<&str> = sql.params.iter().map(|p| p.as_text().unwrap()).collect();
    let n = stmt.column_count();
    stmt.query_map(rusqlite::params_from_iter(params), |row| {
        (0..n)
            .map(|i| {
                Ok(match row.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(v) => Value::text(&v.to_string()),
                    rusqlite::types::ValueRef::Real(v) => Value::text(&v.to_string()),
                    rusqlite::types::ValueRef::Text(t) => Value::text(&String::from_utf8_lossy(t)),
                    rusqlite::types::ValueRef::Blob(b) => Value::Bytes(b.into()),
                })
            })
            .collect()
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn open(db: &TestDb) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(&db.name).unwrap();
    conn.execute_batch(
        "ATTACH ':memory:' AS \"aux db\"; CREATE TABLE \"aux db\".t (x INT PRIMARY KEY);",
    )
    .unwrap();
    conn
}

/// Objects of `main`, and every table's schema with its row key.
fn catalog_text(conn: &rusqlite::Connection) -> String {
    let d = dialect();
    let mut out = String::new();
    let databases = rt_sql::catalog::parse_databases(&rows(conn, &catalog::databases())).unwrap();
    out += &format!("databases: {databases:?}\n");
    for database in &databases {
        let objects = catalog::parse_objects(&rows(conn, &catalog::objects(&d, database))).unwrap();
        for o in objects {
            out += &format!(
                "\n== {database}: {:?} {:?} (table {:?})\n",
                o.kind, o.name, o.table
            );
            if o.kind == rt_core::ObjectKind::Trigger {
                continue;
            }
            let table = TableRef {
                database: Some(database.clone()),
                schema: None,
                name: o.name.clone(),
            };
            let results: Vec<_> = catalog::table_schema(&d, &table)
                .iter()
                .map(|q| rows(conn, q))
                .collect();
            let schema = catalog::parse_table_schema(&d, &table, &results).unwrap();
            out += &format!("row key: {:?}\n{schema:#?}\n", RowKey::for_table(&schema));
            let ddl = catalog::parse_ddl(&rows(conn, &catalog::ddl(&d, &table))).unwrap();
            out += &format!("ddl:\n{}\n", ddl.unwrap_or_default());
        }
    }
    out
}

#[test]
fn keys() {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/keys.sql").unwrap();
    insta::assert_snapshot!(catalog_text(&open(&db)));
}

#[test]
fn types() {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/types.sql").unwrap();
    insta::assert_snapshot!(catalog_text(&open(&db)));
}

#[test]
fn catalog_shapes() {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/catalog.sql").unwrap();
    insta::assert_snapshot!(catalog_text(&open(&db)));
}

#[test]
fn missing_table_is_an_error() {
    let db = rt_testutil::sqlite();
    let conn = open(&db);
    let table = TableRef::new("nope");
    let results: Vec<_> = catalog::table_schema(&dialect(), &table)
        .iter()
        .map(|q| rows(&conn, q))
        .collect();
    assert!(catalog::parse_table_schema(&dialect(), &table, &results).is_err());
    let ddl = rows(&conn, &catalog::ddl(&dialect(), &table));
    assert!(catalog::parse_ddl(&ddl).is_err());
}

/// The overview's reads: keys, indexes, view sources, definitions and id
/// columns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relations() {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/catalog.sql").unwrap();
    insta::assert_snapshot!("relations", relations_text(&db, "main").await);
}

/// Schema diff's read: every table at once, as each alone reads, and
/// each table's, view's and trigger's stored text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schema_model() {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/catalog.sql").unwrap();
    insta::assert_snapshot!("schema_model", schema_text(&db, "main", None).await);
}
