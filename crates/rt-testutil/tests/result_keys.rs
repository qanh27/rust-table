//! Which query results are editable, decided from the columns'
//! origins as each engine reports them (Postgres's resolved through the
//! catalog) and the table's row key.

#![allow(clippy::unwrap_used)]

use rt_core::{
    CatalogData, CatalogRequest, ColumnMeta, ColumnOrigin, ReadOnlyReason, TableRef, result_key,
    result_origins,
};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_sql::Dialect;
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

mod common;

const SETUP: [&str; 5] = [
    "CREATE TABLE rk_t (id INT PRIMARY KEY, name VARCHAR(20), n INT)",
    "CREATE TABLE rk_u (id INT PRIMARY KEY, t_id INT)",
    "CREATE VIEW rk_v AS SELECT id, name FROM rk_t",
    "CREATE TABLE rk_nokey (a INT, b INT)",
    "INSERT INTO rk_t VALUES (1, 'a', 2)",
];

/// (query, the key's positions in the result, or why it is read-only).
fn cases() -> Vec<(&'static str, Result<Vec<usize>, ReadOnlyReason>)> {
    use ReadOnlyReason::*;
    vec![
        ("SELECT name, id FROM rk_t", Ok(vec![1])),
        (
            "SELECT id AS ident, name AS label FROM rk_t WHERE n > 0",
            Ok(vec![0]),
        ),
        ("SELECT name, n FROM rk_t", Err(KeyNotSelected)),
        (
            "SELECT t.id, u.id FROM rk_t t JOIN rk_u u ON u.t_id = t.id",
            Err(Join),
        ),
        ("SELECT id, n + 1 FROM rk_t", Err(Expression)),
        ("SELECT id, name FROM rk_v", Err(View)),
        ("SELECT a, b FROM rk_nokey", Err(NoKey)),
        // Origins alone would allow these: SQLite names a union's columns
        // after its first table, and a self-join's all come from one table.
        (
            "SELECT id, name FROM rk_t UNION SELECT id, name FROM rk_t",
            Err(SetOperation),
        ),
        ("SELECT a.id, b.name FROM rk_t a, rk_t b", Err(Join)),
        (
            "WITH x AS (SELECT id, name FROM rk_t) SELECT id, name FROM x",
            Err(Derived),
        ),
        (
            "SELECT id, name FROM rk_t WHERE id IN (SELECT t_id FROM rk_u JOIN rk_t ON true)",
            Ok(vec![0]),
        ),
    ]
}

async fn columns(s: &mut Box<dyn Session>, sql: &str) -> Vec<ColumnMeta> {
    let (r, events) = collect(s, sql, &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}");
    events
        .into_iter()
        .find_map(|e| match e {
            ResultEvent::Columns(c) => Some(c.to_vec()),
            _ => None,
        })
        .unwrap()
}

/// The verdict for `sql`, as the app reaches it.
async fn verdict(
    s: &mut Box<dyn Session>,
    d: &Dialect,
    sql: &str,
) -> Result<Vec<usize>, ReadOnlyReason> {
    let meta = columns(s, sql).await;
    let mut oids: Vec<u32> = meta
        .iter()
        .filter_map(|c| match c.origin {
            Some(ColumnOrigin::PgAttribute { table_oid, .. }) => Some(table_oid),
            _ => None,
        })
        .collect();
    oids.sort_unstable();
    oids.dedup();
    let resolved = if oids.is_empty() {
        Vec::new()
    } else {
        let req = CatalogRequest::Origins(oids);
        let mut results = Vec::new();
        for q in rt_sql::catalog::queries(d, &req).unwrap() {
            results.push(common::rows(s, &q.text, &q.params).await);
        }
        match rt_sql::catalog::parse(d, &req, &results).unwrap() {
            CatalogData::Origins(o) => o,
            other => panic!("{other:?}"),
        }
    };
    let origins = result_origins(&meta, &resolved);
    let table: TableRef = rt_sql::write::result_table(d, sql, &origins)?.clone();
    let schema = common::table_schema(s, d, &table).await;
    result_key(&origins, &schema).map(|k| k.key)
}

async fn check(name: &str, db: TestDb) {
    db.exec(&SETUP.join(";\n")).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = Dialect::for_server(s.server()).unwrap();
    for (sql, want) in cases() {
        assert_eq!(verdict(&mut s, &d, sql).await, want, "{name}: {sql}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editable_results_per_engine() {
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            check(&format!("postgres {v}"), db).await;
        }
    }
    for (name, db) in [
        ("mysql 8.0", rt_testutil::mysql("8.0")),
        ("mysql 8.4", rt_testutil::mysql("8.4")),
        ("mariadb 11.4", rt_testutil::mariadb("11.4")),
    ] {
        if let Some(db) = db {
            check(name, db).await;
        }
    }
    check("sqlite", rt_testutil::sqlite()).await;
    check("duckdb", rt_testutil::duckdb()).await;
}
