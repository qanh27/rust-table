//! Schema diff on real servers: two databases from fixtures, the target
//! and the source; the script that makes the target match runs on it, as
//! the SQL editor would run it, and a second diff then finds nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use std::collections::BTreeSet;

use catalog_common::{load, session};
use rt_core::{CatalogData, CatalogRequest, SchemaModel};
use rt_driver::ExecOutcome;
use rt_sql::Dialect;
use rt_sql::schema_diff::{Change, Options, Rename, diff, script};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

async fn model(db: &TestDb, database: &str, schema: Option<&str>) -> SchemaModel {
    let mut s = session(db).await;
    let CatalogData::Schema(m) = load(
        &mut s,
        &CatalogRequest::Schema {
            database: database.to_string(),
            schema: schema.map(str::to_string),
        },
    )
    .await
    else {
        panic!()
    };
    (*m).clone()
}

/// Runs `text` statement by statement, as Run all does.
async fn run(db: &TestDb, text: &str) {
    let mut s = session(db).await;
    let d = Dialect::for_server(s.server()).unwrap();
    for span in rt_sql::split(&d, text) {
        let sql = &text[span.sql];
        let (r, events) = collect(&mut s, sql, &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}: {events:?}\n\n{text}");
    }
}

/// Diffs, runs the script on the target with every change picked, and
/// diffs again: the script, for a snapshot.
async fn round_trip(
    source: &TestDb,
    target: &TestDb,
    databases: (&str, &str),
    schema: Option<&str>,
    renames: BTreeSet<Rename>,
) -> String {
    let a = model(source, databases.0, schema).await;
    let b = model(target, databases.1, schema).await;
    let d = Dialect::for_server(session(target).await.server()).unwrap();
    let o = Options {
        ignore_whitespace: true,
        ignore_comments: false,
        renames,
    };
    let found = diff(&d, &a, &b, &o).unwrap();
    let all: Vec<&Change> = found.changes.iter().collect();
    let text = script(&d, &all, &a, &b, &["Schema diff test".to_string()]).unwrap();
    run(target, &text).await;
    let after = model(target, databases.1, schema).await;
    let again = diff(
        &d,
        &a,
        &after,
        &Options {
            renames: BTreeSet::new(),
            ..o
        },
    )
    .unwrap();
    let left: Vec<String> = again.changes.iter().map(|c| c.step.title()).collect();
    assert!(left.is_empty(), "left: {left:?}\n\n{text}");
    text
}

fn rename(table: &str, from: &str, to: &str) -> BTreeSet<Rename> {
    BTreeSet::from([Rename {
        table: table.into(),
        from: from.into(),
        to: to.into(),
    }])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres() {
    for v in [14, 17] {
        let (Some(source), Some(target)) = (rt_testutil::pg(v), rt_testutil::pg(v)) else {
            return;
        };
        source.load_fixture("postgres/diff_source.sql").unwrap();
        target.load_fixture("postgres/diff_target.sql").unwrap();
        let text = round_trip(
            &source,
            &target,
            (source.name(), target.name()),
            Some("public"),
            rename("customers", "name", "full_name"),
        )
        .await;
        // The renamed column kept its value.
        run(
            &target,
            "SELECT full_name FROM customers WHERE full_name = 'Ann'",
        )
        .await;
        if v == 17 {
            insta::assert_snapshot!("postgres", text);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql() {
    let mut servers = Vec::new();
    for v in ["8.0", "8.4"] {
        servers.push(("mysql", rt_testutil::mysql(v), rt_testutil::mysql(v)));
    }
    servers.push((
        "mariadb",
        rt_testutil::mariadb("11.4"),
        rt_testutil::mariadb("11.4"),
    ));
    for (flavour, source, target) in servers {
        let (Some(source), Some(target)) = (source, target) else {
            continue;
        };
        source.load_fixture("mysql/diff_source.sql").unwrap();
        target.load_fixture("mysql/diff_target.sql").unwrap();
        let text = round_trip(
            &source,
            &target,
            (source.name(), target.name()),
            None,
            rename("customers", "name", "full_name"),
        )
        .await;
        run(
            &target,
            "SELECT full_name FROM customers WHERE full_name = 'Ann'",
        )
        .await;
        insta::assert_snapshot!(
            flavour,
            text.replace(source.name(), "<source>")
                .replace(target.name(), "<target>")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite() {
    let (source, target) = (rt_testutil::sqlite(), rt_testutil::sqlite());
    source.load_fixture("sqlite/diff_source.sql").unwrap();
    target.load_fixture("sqlite/diff_target.sql").unwrap();
    let text = round_trip(&source, &target, ("main", "main"), None, BTreeSet::new()).await;
    // Rebuilt tables kept their rows.
    run(&target, "SELECT name FROM customers WHERE phone = '555'").await;
    insta::assert_snapshot!("sqlite", text);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duckdb() {
    let (source, target) = (rt_testutil::duckdb(), rt_testutil::duckdb());
    source.load_fixture("duckdb/diff_source.sql").unwrap();
    target.load_fixture("duckdb/diff_target.sql").unwrap();
    let text = round_trip(
        &source,
        &target,
        (&source.database(), &target.database()),
        Some("main"),
        BTreeSet::new(),
    )
    .await;
    // Rebuilt tables kept their rows.
    let rows = target
        .column("SELECT name FROM customers WHERE email = 'none'")
        .unwrap();
    assert_eq!(rows, [Some("Ann".to_string())]);
    insta::assert_snapshot!("duckdb", text);
}
