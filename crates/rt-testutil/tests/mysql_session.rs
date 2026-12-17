//! The MySQL/MariaDB session on MySQL 8.0, 8.4 and MariaDB 11.4: the
//! shared suite, then what is specific (product detection, wire types and
//! origins, text values, bound writes, error classes). Skips when the
//! `RT_TEST_MYSQL*` / `RT_TEST_MARIADB*` variables are unset.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rt_core::{ColumnOrigin, DbError, Product, TypeCategory, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_testutil::TestDb;
use rt_testutil::session_suite::{SuiteSql, collect, run_all};

/// Up to 10^9 rows from three copies of a 1,000-row CTE (the recursion
/// limit is 1,000), cut by `LIMIT`.
const SUITE: SuiteSql = SuiteSql {
    rows: |n| {
        format!(
            "WITH RECURSIVE d AS (SELECT 0 AS n UNION ALL SELECT n + 1 FROM d WHERE n < 999) \
             SELECT a.n * 1000000 + b.n * 1000 + c.n AS g FROM d a, d b, d c LIMIT {n}"
        )
    },
    slow: "SELECT SLEEP(30)",
    syntax_error: "SELEC 1",
    cancel_may_complete: true,
};

fn servers() -> Vec<(Product, &'static str, TestDb)> {
    let mut all = Vec::new();
    for v in ["8.0", "8.4"] {
        all.extend(rt_testutil::mysql(v).map(|db| (Product::MySql, v, db)));
    }
    all.extend(rt_testutil::mariadb("11.4").map(|db| (Product::MariaDb, "11.4", db)));
    all
}

async fn session(db: &TestDb) -> Box<dyn Session> {
    let (cfg, secret) = db.config().unwrap();
    rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap()
}

fn rows(events: &[ResultEvent]) -> Vec<Vec<Value>> {
    events
        .iter()
        .filter_map(|e| match e {
            ResultEvent::Rows(b) => Some(b.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_suite_and_product() {
    for (product, version, db) in servers() {
        let s = session(&db).await;
        assert_eq!(s.server().product, product, "{version}");
        let v = s.server().version;
        assert_eq!(format!("{}.{}", v.major, v.minor), version);
        run_all(s, &SUITE).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn types_origins_and_text_values() {
    for (product, version, db) in servers() {
        db.load_fixture("mysql/types.sql").unwrap();
        let mut s = session(&db).await;
        let (r, events) = collect(
            &mut s,
            "SELECT id, c_bool, c_ubigint, c_decimal, c_varchar, c_binary, c_blob, c_text, \
             c_enum, c_datetime, c_json, id + 1 AS computed FROM types_my t ORDER BY id",
            &[],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{version}: {events:?}");
        let ResultEvent::Columns(cols) = &events[0] else {
            panic!("{events:?}")
        };
        let shape: Vec<_> = cols
            .iter()
            .map(|c| (c.ty.engine_name.as_str(), c.ty.category))
            .collect();
        // MariaDB sends JSON as a text blob; the catalog corrects it.
        let json = match product {
            Product::MariaDb => ("text", TypeCategory::Text),
            _ => ("json", TypeCategory::Json),
        };
        assert_eq!(
            shape,
            [
                ("int", TypeCategory::Numeric),
                ("tinyint(1)", TypeCategory::Bool),
                ("bigint unsigned", TypeCategory::Numeric),
                ("decimal", TypeCategory::Numeric),
                ("varchar", TypeCategory::Text),
                ("varbinary", TypeCategory::Binary),
                ("blob", TypeCategory::Binary),
                ("text", TypeCategory::Text),
                ("enum", TypeCategory::Enum),
                ("datetime", TypeCategory::DateTime),
                json,
                ("bigint", TypeCategory::Numeric),
            ],
            "{version}"
        );
        match &cols[2].origin {
            Some(ColumnOrigin::Named { table, column }) => {
                assert_eq!(
                    (table.name.as_str(), column.as_str()),
                    ("types_my", "c_ubigint")
                );
                assert_eq!(table.database.as_deref(), Some(db.name()));
            }
            other => panic!("{version}: {other:?}"),
        }
        assert_eq!(cols[11].origin, None, "a computed column has no origin");
        let all = rows(&events);
        let typical = &all[1];
        assert_eq!(typical[5], Value::Bytes(vec![0, 255].into()), "{version}");
        assert_eq!(typical[9].as_text(), Some("2026-12-06 11:30:00.000000"));
        let extremes = &all[2];
        assert_eq!(extremes[2].as_text(), Some("18446744073709551615"));
        assert_eq!(
            extremes[3].as_text(),
            Some("12345678901234567890123456789012345.123456789012345678901234567890")
        );
        assert_eq!(extremes[7].as_text(), Some("emoji 😀 rtl שלום tab\there"));
        assert_eq!(all[3][9].as_text(), Some("0000-00-00 00:00:00.000000"));
        assert!(all[0][1..11].iter().all(Value::is_null), "NULLs stay NULL");
        assert_eq!(events.last(), Some(&ResultEvent::Done { affected: None }));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_and_multiple_results() {
    for (_, version, db) in servers() {
        db.exec(
            "CREATE TABLE w (id INT PRIMARY KEY, d DECIMAL(65,30), at DATETIME(6), b VARBINARY(4))",
        )
        .unwrap();
        let mut s = session(&db).await;
        let (r, events) = collect(
            &mut s,
            "INSERT INTO w VALUES (?, ?, ?, ?)",
            &[
                Value::text("1"),
                Value::text("12345678901234567890.5"),
                Value::Null,
                Value::Bytes(vec![0, 255].into()),
            ],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{version}");
        assert_eq!(events, [ResultEvent::Done { affected: Some(1) }]);
        // Matched, not changed: setting a value it already has still counts.
        let (_, events) = collect(&mut s, "UPDATE w SET d = d WHERE id = 1", &[]).await;
        assert_eq!(
            events,
            [ResultEvent::Done { affected: Some(1) }],
            "{version}"
        );
        assert_eq!(
            db.column("SELECT CONCAT_WS('|', d, HEX(b)) FROM w")
                .unwrap(),
            [Some(
                "12345678901234567890.500000000000000000000000000000|00FF".to_string()
            )]
        );
        // A procedure returns several results, each ending in `Done`; the
        // CALL's own trailing status packet carries nothing to show.
        db.exec("CREATE PROCEDURE two() BEGIN SELECT 1 AS a; SELECT 'x' AS b, 2 AS c; END")
            .unwrap();
        let (r, events) = collect(&mut s, "CALL two()", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{version}");
        let shape: Vec<_> = events
            .iter()
            .map(|e| match e {
                ResultEvent::Columns(c) => format!("cols {}", c.len()),
                ResultEvent::Rows(r) => format!("rows {}", r.len()),
                ResultEvent::Done { affected } => format!("done {affected:?}"),
                ResultEvent::Notice(_) => "notice".into(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "cols 1",
                "rows 1",
                "done None",
                "cols 2",
                "rows 1",
                "done None"
            ],
            "{version}"
        );
    }
}

/// Reads with parameters come back binary-encoded; printed, every value
/// equals the text protocol's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parameterised_reads_match_the_text_path() {
    for (_, version, db) in servers() {
        db.load_fixture("mysql/types.sql").unwrap();
        let mut s = session(&db).await;
        // Zero dates need the fixture's lax mode for the comparison to read them.
        let (r, _) = collect(&mut s, "SET SESSION sql_mode = ''", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        let (r, text) = collect(
            &mut s,
            "SELECT * FROM types_my WHERE id >= 1 ORDER BY id",
            &[],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{text:?}");
        let (r, binary) = collect(
            &mut s,
            "SELECT * FROM types_my WHERE id >= ? ORDER BY id",
            &[Value::text("1")],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{binary:?}");
        assert_eq!(binary.first(), text.first(), "{version}: same columns");
        let (text, binary) = (rows(&text), rows(&binary));
        assert_eq!(text.len(), 4);
        for (t, b) in text.iter().zip(&binary) {
            for (i, (t, b)) in t.iter().zip(b).enumerate() {
                assert_eq!(b, t, "{version}: row {:?} column {i}", t);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn errors_are_classified() {
    for (_, version, db) in servers() {
        db.exec("CREATE TABLE k (id INT PRIMARY KEY)").unwrap();
        db.exec("INSERT INTO k VALUES (424242)").unwrap();
        let mut s = session(&db).await;
        let (r, _) = collect(&mut s, "INSERT INTO k VALUES (424242)", &[]).await;
        assert!(
            matches!(r, Err(DbError::Constraint { .. })),
            "{version}: {r:?}"
        );
        let (r, _) = collect(&mut s, "SELECT * FORM k", &[]).await;
        assert!(
            matches!(
                r,
                Err(DbError::Syntax { ref code, position: Some(10), .. }) if code.as_deref() == Some("1064")
            ),
            "{version}: {r:?}"
        );
        // Bound, on line 2: `FORM` is taken as an alias, so `k` is wrong.
        let (r, _) = collect(
            &mut s,
            "SELECT ?\nFORM k",
            &[rt_core::Value::Text("1".into())],
        )
        .await;
        assert!(
            matches!(
                r,
                Err(DbError::Syntax {
                    position: Some(15),
                    ..
                })
            ),
            "{version}: {r:?}"
        );
        let (r, _) = collect(&mut s, "SELECT nope FROM k", &[]).await;
        assert!(
            matches!(r, Err(DbError::Other { code: Some(ref c), .. }) if c.starts_with("1054")),
            "{version}: {r:?}"
        );
        // SQLSTATE 23000 is shared by errors that aren't constraint violations.
        let (r, _) = collect(&mut s, "SELECT id FROM k, k AS k2", &[]).await;
        assert!(
            matches!(r, Err(DbError::Other { code: Some(ref c), .. }) if c.starts_with("1052")),
            "{version}: {r:?}"
        );
        // The session survives errors.
        let (r, events) = collect(&mut s, "SELECT COUNT(*) FROM k", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        assert_eq!(rows(&events), [[Value::text("1")]]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_password_and_unknown_database() {
    for (_, version, db) in servers() {
        let (mut cfg, secret) = db.config().unwrap();
        let wrong = rt_core::Secret::new("wrong");
        let r = rt_driver::connect(&cfg, Some(&wrong), None).await.err();
        assert_eq!(r, Some(DbError::Auth), "{version}");
        cfg.database = Some("no_such_db".into());
        let r = rt_driver::connect(&cfg, secret.as_ref(), None).await.err();
        assert!(
            matches!(r, Some(DbError::Connect(ref m)) if m.contains("no_such_db")),
            "{version}: {r:?}"
        );
    }
}

/// Dropping a 10M-row result mid-read returns in under a second
/// (`KILL QUERY`, then the rest is one error packet, not 10M rows drained).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_huge_result_is_fast() {
    for (_, version, db) in servers() {
        let mut s = session(&db).await;
        let (tx, rx) = rt_driver::result_channel();
        let query = (SUITE.rows)(10_000_000);
        let task = tokio::spawn(async move {
            let r = s
                .execute(&rt_core::Statement::sql(&query, Vec::new()), &tx)
                .await;
            (s, r)
        });
        while !matches!(rx.recv().await, Ok(ResultEvent::Rows(_))) {}
        let started = std::time::Instant::now();
        drop(rx);
        let (mut s, r) = task.await.unwrap();
        let took = started.elapsed();
        assert_eq!(r, Ok(ExecOutcome::Abandoned));
        assert!(
            took < std::time::Duration::from_secs(1),
            "{version}: {took:?}"
        );
        let (r, events) = collect(&mut s, "SELECT 1", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{version}");
        assert_eq!(rows(&events), [[Value::text("1")]]);
        eprintln!("{version}: dropped in {took:?}");
    }
}
