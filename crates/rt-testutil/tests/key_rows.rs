//! `rt_sql::write::key_predicate` finds exactly the row it was built
//! from, on each engine, for keys made of floats, timestamps with
//! microseconds and integers past 2^53, next to rows that differ by one
//! step in each. The rows are read as the app reads them, plain and through
//! a bound (filtered) page, and the predicate is built from those values
//! and the catalog's types. Servers whose `RT_TEST_*` URL is unset are
//! skipped.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rt_core::{CatalogData, CatalogRequest, RowKey, TableRef, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_sql::browse::table_query;
use rt_sql::filter::{Filter, Filters, Op};
use rt_sql::write::{KeyPart, value_query};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

async fn rows(s: &mut Box<dyn Session>, sql: &str, params: &[Value]) -> Vec<Vec<Value>> {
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

/// `(f, at, id, label)` rows of `keyed`; the timestamp is spelled for the
/// engine by `ts`.
fn keyed_rows(ts: fn(&str) -> String) -> String {
    let rows = [
        ("0.1", "2026-12-07 09:30:00.123456", "9007199254740992", "a"),
        ("0.1", "2026-12-07 09:30:00.123457", "9007199254740992", "b"),
        ("0.1", "2026-12-07 09:30:00.123456", "9007199254740993", "c"),
        ("0.30000000000000004", "2026-12-07 09:30:00", "1", "d"),
        ("0.3", "2026-12-07 09:30:00", "1", "e"),
        ("1e20", "2026-12-07 09:30:00", "1", "f"),
        ("2.5e-7", "2026-12-07 09:30:00", "1", "g"),
    ];
    let values: Vec<String> = rows
        .iter()
        .map(|(f, at, id, label)| format!("({f}, {}, {id}, '{label}')", ts(at)))
        .collect();
    format!(
        "INSERT INTO keyed (f, at, id, label) VALUES {}",
        values.join(", ")
    )
}

const REAL_ROWS: &str = "INSERT INTO keyed_real (r, label) VALUES \
    (0.1, 'a'), (1.1, 'b'), (1, 'c'), (1.0000001, 'd'), (3.4e38, 'e'), (-2.5e-7, 'f')";

async fn check(name: &str, db: TestDb, setup: &[String], tables: [TableRef; 2]) {
    let setup: Vec<&str> = setup.iter().map(String::as_str).collect();
    db.exec_statements(&setup).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = rt_sql::Dialect::for_server(s.server()).unwrap();
    for table in tables {
        let req = CatalogRequest::Table(table.clone());
        let mut results = Vec::new();
        for q in rt_sql::catalog::queries(&d, &req).unwrap() {
            results.push(rows(&mut s, &q.text, &q.params).await);
        }
        let Ok(CatalogData::Table(schema)) = rt_sql::catalog::parse(&d, &req, &results) else {
            panic!("{name}: no structure for {}", table.name);
        };
        let key: Vec<String> = RowKey::for_table(&schema).columns().unwrap().to_vec();
        assert!(
            key.len() == 3 || table.name == "keyed_real",
            "{name}: {key:?}"
        );
        let label = schema
            .columns
            .iter()
            .position(|c| c.name == "label")
            .unwrap();
        // The page as the app reads it, plain and with a filter (bound).
        let plain = table_query(&d, &table, &Filters::default(), &[], &key, 300, 0);
        let filtered = Filters {
            raw: None,
            any: false,
            items: vec![Filter {
                column: "label".into(),
                ty: schema.column("label").unwrap().ty.clone(),
                // A value, so the page is a bound (prepared) statement.
                op: Op::Ne,
                values: vec!["none of these".into()],
            }],
        };
        let bound = table_query(&d, &table, &filtered, &[], &key, 300, 0);
        let mut pages = Vec::new();
        for q in [plain, bound] {
            pages.push(rows(&mut s, &q.text, &q.params).await);
        }
        assert_eq!(pages[0], pages[1], "{name}: bound and plain pages differ");
        assert_eq!(pages[0].len(), if table.name == "keyed" { 7 } else { 6 });
        let at: Vec<usize> = key
            .iter()
            .map(|k| schema.columns.iter().position(|c| &c.name == k).unwrap())
            .collect();
        let shown_key = |row: &Vec<Value>| at.iter().map(|&i| row[i].clone()).collect::<Vec<_>>();
        let mut ambiguous = 0;
        for row in &pages[0] {
            let parts: Vec<KeyPart> = key
                .iter()
                .zip(&at)
                .map(|(k, &i)| KeyPart {
                    column: k,
                    ty: &schema.columns[i].ty,
                    value: &row[i],
                })
                .collect();
            let q = value_query(&d, &table, "label", &parts);
            let mut found = rows(&mut s, &q.text, &q.params).await;
            // Rows the server prints with the same key text (MySQL prints
            // FLOAT to 6 digits): the predicate finds all of them, and the
            // app refuses to pick one.
            let mut same: Vec<Vec<Value>> = pages[0]
                .iter()
                .filter(|r| shown_key(r) == shown_key(row))
                .map(|r| vec![r[label].clone()])
                .collect();
            if same.len() > 1 {
                ambiguous += 1;
            }
            found.sort_by_key(|r| format!("{r:?}"));
            same.sort_by_key(|r| format!("{r:?}"));
            assert_eq!(found, same, "{name}: {} for {row:?}", q.text);
        }
        // Only MySQL's single-precision FLOAT prints keys that collide.
        let lossy = table.name == "keyed_real" && name.starts_with("m");
        assert_eq!(ambiguous > 0, lossy, "{name}: {} ambiguous keys", ambiguous);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_key_finds_its_row_and_no_neighbour() {
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            let setup = vec![
                "CREATE TABLE keyed (f DOUBLE PRECISION, at TIMESTAMP WITH TIME ZONE, \
                 id BIGINT, label TEXT, PRIMARY KEY (f, at, id))"
                    .to_string(),
                keyed_rows(|t| format!("'{t}+13'")),
                "CREATE TABLE keyed_real (r REAL PRIMARY KEY, label TEXT)".to_string(),
                REAL_ROWS.to_string(),
            ];
            let t = |n: &str| TableRef::in_schema("public", n);
            check(
                &format!("postgres {v}"),
                db,
                &setup,
                [t("keyed"), t("keyed_real")],
            )
            .await;
        }
    }
    let mysql = [
        ("mysql 8.0", rt_testutil::mysql("8.0")),
        ("mysql 8.4", rt_testutil::mysql("8.4")),
        ("mariadb 11.4", rt_testutil::mariadb("11.4")),
    ];
    for (name, db) in mysql {
        let Some(db) = db else { continue };
        let setup = vec![
            "CREATE TABLE keyed (f DOUBLE, at DATETIME(6), id BIGINT, label VARCHAR(8), \
             PRIMARY KEY (f, at, id))"
                .to_string(),
            keyed_rows(|t| format!("'{t}'")),
            "CREATE TABLE keyed_real (r FLOAT PRIMARY KEY, label VARCHAR(8))".to_string(),
            REAL_ROWS.to_string(),
        ];
        let t = |n: &str| TableRef {
            database: Some(db.name().to_string()),
            schema: None,
            name: n.into(),
        };
        let tables = [t("keyed"), t("keyed_real")];
        check(name, db, &setup, tables).await;
    }
    let setup = vec![
        "CREATE TABLE keyed (f REAL, at TEXT, id INTEGER, label TEXT, PRIMARY KEY (f, at, id))"
            .to_string(),
        keyed_rows(|t| format!("'{t}'")),
        "CREATE TABLE keyed_real (r REAL PRIMARY KEY, label TEXT)".to_string(),
        REAL_ROWS.to_string(),
    ];
    let t = |n: &str| TableRef {
        database: Some("main".into()),
        schema: None,
        name: n.into(),
    };
    check(
        "sqlite",
        rt_testutil::sqlite(),
        &setup,
        [t("keyed"), t("keyed_real")],
    )
    .await;
    let setup = vec![
        "CREATE TABLE keyed (f DOUBLE, \"at\" TIMESTAMPTZ, id BIGINT, label VARCHAR, \
         PRIMARY KEY (f, \"at\", id))"
            .to_string(),
        keyed_rows(|t| format!("'{t}+13'")).replace("(f, at,", "(f, \"at\","),
        "CREATE TABLE keyed_real (r FLOAT PRIMARY KEY, label VARCHAR)".to_string(),
        REAL_ROWS.to_string(),
    ];
    let t = |n: &str| TableRef::in_schema("main", n);
    check(
        "duckdb",
        rt_testutil::duckdb(),
        &setup,
        [t("keyed"), t("keyed_real")],
    )
    .await;
}
