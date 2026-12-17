//! The DuckDB session passes the shared suite, plus what only DuckDB has:
//! values printed in the driver as DuckDB prints them, one instance per
//! file, and the file-access switch.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use rt_core::{
    ConnectionConfig, ConnectionId, DbError, Endpoint, Engine, EnvTag, MEMORY, Product, SafeMode,
    SecretRef, TlsConfig, TypeCategory, Value,
};
use rt_driver::{ResultEvent, Session};
use rt_testutil::session_suite::{self, SuiteSql, collect};

const SQL: SuiteSql = SuiteSql {
    rows: |n| format!("SELECT range + 1 AS n FROM range({n})"),
    slow: "SELECT count(*) FROM range(100000000) a, range(100000000) b WHERE a.range * b.range = 7",
    syntax_error: "SELEC 1",
    cancel_may_complete: false,
};

fn config(path: &Path, safe_mode: SafeMode, deny_file_access: bool) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "test".into(),
        group: None,
        engine: Engine::DuckDb,
        env: EnvTag::Local,
        safe_mode,
        endpoint: Endpoint::File(path.to_path_buf()),
        user: None,
        database: None,
        secret: SecretRef::None,
        tls: TlsConfig::default(),
        ssh: None,
        startup_sql: None,
        keep_audit_values: false,
        deny_file_access,
        mongo: Default::default(),
    }
}

async fn session(db: &rt_testutil::TestDb, safe_mode: SafeMode) -> Box<dyn Session> {
    rt_driver::connect(&config(Path::new(&db.name), safe_mode, false), None, None)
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

fn affected(events: &[ResultEvent]) -> Option<u64> {
    match events.last() {
        Some(ResultEvent::Done { affected }) => *affected,
        other => panic!("last event is Done: {other:?}"),
    }
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(other.grid_text().unwrap().into_owned()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn passes_the_shared_suite() {
    let db = rt_testutil::duckdb();
    let s = session(&db, SafeMode::Off).await;
    assert_eq!(s.server().product, Product::DuckDb);
    assert!(s.server().version.major >= 1, "{:?}", s.server().version);
    session_suite::run_all(s, &SQL).await;
}

/// Every type's text is DuckDB's own `CAST(x AS VARCHAR)`: the edit guard
/// compares a loaded value against the column cast to text.
#[tokio::test(flavor = "multi_thread")]
async fn values_print_as_duckdb_casts_them() {
    let db = rt_testutil::duckdb();
    let mut s = session(&db, SafeMode::Off).await;
    let values = [
        "true",
        "NULL::INTEGER",
        "(-128)::TINYINT",
        "255::UTINYINT",
        "(-9223372036854775808)::BIGINT",
        "18446744073709551615::UBIGINT",
        "(-170141183460469231731687303715884105728)::HUGEINT",
        "340282366920938463463374607431768211455::UHUGEINT",
        "1.5::DOUBLE",
        "0.1::DOUBLE",
        "1e20::DOUBLE",
        "1.5e-7::DOUBLE",
        "(-0.0)::DOUBLE",
        "'nan'::DOUBLE",
        "'-inf'::DOUBLE",
        "123456789.123::DOUBLE",
        "1.5::FLOAT",
        "12.30::DECIMAL(12,2)",
        "(-0.05)::DECIMAL(4,3)",
        "123456789012345678901234567890.12345678::DECIMAL(38,8)",
        "'2024-02-29'::DATE",
        "'0045-03-15 (BC)'::DATE",
        "'infinity'::DATE",
        "'01:02:03.5'::TIME",
        "'23:59:59.999999'::TIME",
        "'2024-01-02 03:04:05.120'::TIMESTAMP",
        "'2024-01-02 03:04:05'::TIMESTAMP_S",
        "'2024-01-02 03:04:05.123'::TIMESTAMP_MS",
        "'2024-01-02 03:04:05.123456789'::TIMESTAMP_NS",
        "'1969-12-31 23:59:59.5'::TIMESTAMP",
        "'0010-01-01 (BC) 10:00:00'::TIMESTAMP",
        "'2024-01-02 03:04:05+00'::TIMESTAMPTZ",
        "'01:02:03+05:30'::TIMETZ",
        "'01:02:03.25-08'::TIMETZ",
        "'1 year 2 months 3 days 04:05:06.5'::INTERVAL",
        "'-1 day'::INTERVAL",
        "'-04:05:06'::INTERVAL",
        "INTERVAL 0 SECOND",
        "'a''b \\ c'",
        "''",
        "'\\x00\\xFFa\"b'::BLOB",
        "'550e8400-e29b-41d4-a716-446655440000'::UUID",
        "'101'::BIT",
        "'10110011010'::BIT",
        "123::BIGNUM",
        "(-98765432109876543210)::BIGNUM",
        "[1, 2, NULL]",
        "['a', 'b c', ' x', 'y ', 'it''s', '', 'null', 'a,b', NULL]",
        "[[1], []]",
        "{'a': 1, 'b x': 'y z', 'c': [1.5, NULL]}",
        "{'k': {'n': NULL}}",
        "MAP {'k': 1, 'j=': 2}",
        "[1, 2]::INTEGER[2]",
        "union_value(num := 2)",
        "['2024-01-02'::DATE]",
        "[1.5::DOUBLE, 1e20]",
        "['\\x00'::BLOB]",
        "{'t': '01:02:03'::TIME}",
    ];
    // With a TIMETZ column the result comes through lossless conversion;
    // without, plain Arrow: both print the same.
    let plain: Vec<&str> = values
        .iter()
        .copied()
        .filter(|v| !v.contains("TIMETZ"))
        .collect();
    let wrong = [
        mismatches(&mut s, &values).await,
        mismatches(&mut s, &plain).await,
    ]
    .concat();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The values whose text differs from DuckDB's cast.
async fn mismatches(s: &mut Box<dyn Session>, values: &[&str]) -> Vec<String> {
    let select = values
        .iter()
        .enumerate()
        .map(|(i, v)| format!("{v} AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let (r, events) = collect(s, &format!("SELECT {select}"), &[]).await;
    r.unwrap();
    let got = rows(&events).remove(0);
    let cast = values
        .iter()
        .map(|v| format!("CAST({v} AS VARCHAR)"))
        .collect::<Vec<_>>()
        .join(", ");
    let (r, events) = collect(s, &format!("SELECT {cast}"), &[]).await;
    r.unwrap();
    let want = rows(&events).remove(0);
    let mut wrong = Vec::new();
    for ((v, got), want) in values.iter().zip(&got).zip(&want) {
        let got = match got {
            // Binary values are sent as bytes; their text is the grid's.
            Value::Bytes(_) => continue,
            other => text(other),
        };
        if got != text(want) {
            wrong.push(format!("{v}: {got:?}, DuckDB {:?}", text(want)));
        }
    }
    wrong
}

#[tokio::test(flavor = "multi_thread")]
async fn columns_carry_their_type() {
    let db = rt_testutil::duckdb();
    let mut s = session(&db, SafeMode::Off).await;
    let (r, events) = collect(
        &mut s,
        "SELECT 1::INTEGER AS i, 2.5::DECIMAL(5,2) AS d, 'x' AS t, [1] AS l, \
         {'a': 1} AS s, '\\x01'::BLOB AS b, now() AS ts",
        &[],
    )
    .await;
    r.unwrap();
    let Some(ResultEvent::Columns(cols)) = events.first() else {
        panic!("{events:?}")
    };
    let types: Vec<(&str, TypeCategory)> = cols
        .iter()
        .map(|c| (c.ty.engine_name.as_str(), c.ty.category))
        .collect();
    assert_eq!(
        types,
        [
            ("INTEGER", TypeCategory::Numeric),
            ("DECIMAL(5,2)", TypeCategory::Numeric),
            ("VARCHAR", TypeCategory::Text),
            ("INTEGER[]", TypeCategory::Array),
            ("STRUCT(a INTEGER)", TypeCategory::Other),
            ("BLOB", TypeCategory::Binary),
            ("TIMESTAMP WITH TIME ZONE", TypeCategory::DateTime),
        ]
    );
    assert!(matches!(rows(&events)[0][5], Value::Bytes(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn parameters_are_bound_and_counts_are_rows() {
    let db = rt_testutil::duckdb();
    db.exec(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n DECIMAL(8,2), ts TIMESTAMP, ok BOOLEAN, \
         b BLOB, v VARCHAR)",
    )
    .unwrap();
    let mut s = session(&db, SafeMode::Off).await;
    let params = [
        Value::text("1"),
        Value::text("12.50"),
        Value::text("2024-01-02 03:04:05"),
        Value::text("true"),
        Value::Bytes(vec![0, 255].into()),
        Value::text("it's"),
    ];
    let (r, events) = collect(
        &mut s,
        "INSERT INTO t VALUES ($1, $2, $3, $4, $5, $6)",
        &params,
    )
    .await;
    r.unwrap();
    assert_eq!(affected(&events), Some(1));
    let (r, events) = collect(
        &mut s,
        "UPDATE t SET v = $1 WHERE id = $2 AND v = $1",
        &[Value::text("it's"), Value::text("1")],
    )
    .await;
    r.unwrap();
    assert_eq!(affected(&events), Some(1));
    let (r, events) = collect(
        &mut s,
        "UPDATE t SET v = 'z' WHERE id = 1 RETURNING id, v",
        &[],
    )
    .await;
    r.unwrap();
    assert_eq!(rows(&events), [[Value::text("1"), Value::text("z")]]);
    let (r, events) = collect(&mut s, "CREATE TABLE u (a INTEGER)", &[]).await;
    r.unwrap();
    assert_eq!(affected(&events), None);
    let (r, _) = collect(&mut s, "SELECT $1", &[]).await;
    assert!(r.is_err());
    assert_eq!(
        db.column("SELECT n FROM t").unwrap(),
        [Some("12.50".into())]
    );
}

/// Sessions on one file share an instance: one sees the other's writes.
#[tokio::test(flavor = "multi_thread")]
async fn sessions_on_one_file_share_it() {
    let db = rt_testutil::duckdb();
    let mut a = session(&db, SafeMode::Off).await;
    let mut b = session(&db, SafeMode::Off).await;
    collect(&mut a, "CREATE TABLE t AS SELECT 1 AS i", &[])
        .await
        .0
        .unwrap();
    let (r, events) = collect(&mut b, "SELECT i FROM t", &[]).await;
    r.unwrap();
    assert_eq!(rows(&events), [[Value::text("1")]]);
    // Opened read-only elsewhere while open read-write: refused, not a
    // second instance.
    let r = rt_driver::connect(
        &config(Path::new(&db.name), SafeMode::ReadOnly, false),
        None,
        None,
    )
    .await;
    assert!(matches!(r, Err(DbError::Connect(_))), "{:?}", r.err());
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_and_file_access() {
    let db = rt_testutil::duckdb();
    db.exec("CREATE TABLE t (i INTEGER)").unwrap();
    let mut mem = rt_driver::connect(&config(Path::new(MEMORY), SafeMode::Off, true), None, None)
        .await
        .unwrap();
    let (r, _) = collect(&mut mem, "SELECT * FROM read_csv('/etc/hosts')", &[]).await;
    assert!(matches!(r, Err(DbError::Permission(_))), "{r:?}");
    let (r, _) = collect(&mut mem, "SET enable_external_access = true", &[]).await;
    assert!(r.is_err(), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_refuses_writes() {
    let dir = std::env::temp_dir().join(format!("rt_duck_ro_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ro.duckdb");
    let missing = rt_driver::connect(
        &config(&dir.join("missing.duckdb"), SafeMode::Off, false),
        None,
        None,
    )
    .await;
    assert!(matches!(missing, Err(DbError::Connect(_))));
    // A file no one has open.
    drop(
        rt_driver::shared_connection(&path)
            .unwrap()
            .execute_batch("CREATE TABLE t (i INTEGER)"),
    );
    let mut s = rt_driver::connect(&config(&path, SafeMode::ReadOnly, false), None, None)
        .await
        .unwrap();
    let (r, _) = collect(&mut s, "INSERT INTO t VALUES (1)", &[]).await;
    assert!(matches!(r, Err(DbError::ReadOnly(_))), "{r:?}");
    let (r, _) = collect(&mut s, "SELECT count(*) FROM t", &[]).await;
    r.unwrap();
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_name_no_sql_and_point_at_the_token() {
    let db = rt_testutil::duckdb();
    db.exec("CREATE TABLE k (id INTEGER PRIMARY KEY)").unwrap();
    let mut s = session(&db, SafeMode::Off).await;
    let sql = "SELECT 'sécret value', * FROM k ORDER id";
    let (r, _) = collect(&mut s, sql, &[]).await;
    let Err(DbError::Syntax {
        message, position, ..
    }) = r
    else {
        panic!("{r:?}")
    };
    assert!(!message.contains("sécret"), "{message}");
    assert!(message.contains("\"id\""), "{message}");
    // 1-based character position of `id`, `é` counted once.
    let id = sql.chars().count() - 1;
    assert_eq!(position, u32::try_from(id).ok());
    let (r, _) = collect(&mut s, "INSERT INTO k VALUES (7), (7)", &[]).await;
    let Err(DbError::Constraint { message, .. }) = r else {
        panic!("{r:?}")
    };
    assert!(!message.contains('7'), "{message}");
    // After an error in a transaction, the code the service knows.
    collect(&mut s, "BEGIN", &[]).await.0.unwrap();
    let _ = collect(&mut s, "SELECT * FROM nope", &[]).await;
    let (r, _) = collect(&mut s, "SELECT 1", &[]).await;
    assert!(
        matches!(&r, Err(DbError::Other { code: Some(c), .. }) if c == "25P02"),
        "{r:?}"
    );
    collect(&mut s, "ROLLBACK", &[]).await.0.unwrap();
}

/// Explain and Explain Analyze read as plans from DuckDB's own output.
#[tokio::test(flavor = "multi_thread")]
async fn plans_read_from_explain() {
    let db = rt_testutil::duckdb();
    db.exec(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER); \
         CREATE TABLE b (k INTEGER, v VARCHAR); \
         INSERT INTO a SELECT range, range % 10 FROM range(1000); \
         INSERT INTO b SELECT range, 'x' FROM range(10)",
    )
    .unwrap();
    let mut s = session(&db, SafeMode::Off).await;
    let d = rt_sql::Dialect::for_server(s.server()).unwrap();
    let query = "SELECT a.id, b.v FROM a JOIN b ON a.k = b.k WHERE a.id > 5 ORDER BY a.id LIMIT 3";
    for (prefix, analyzed) in [(d.explain, false), (d.explain_analyze.unwrap(), true)] {
        let (r, events) = collect(&mut s, &format!("{prefix} {query}"), &[]).await;
        r.unwrap();
        let Some(ResultEvent::Columns(cols)) = events.first() else {
            panic!("{events:?}")
        };
        let names: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
        let plan = rt_sql::plan::parse(&names, &rows(&events)).expect("a plan");
        assert_eq!(plan.analyzed, analyzed);
        let tables: Vec<&str> = plan
            .steps
            .iter()
            .filter_map(|s| s.table.as_deref())
            .collect();
        assert!(tables.contains(&"a") && tables.contains(&"b"), "{plan:#?}");
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(s.kind(), rt_core::StepKind::Join(_))),
            "{plan:#?}"
        );
        if analyzed {
            assert!(plan.execution_ms.is_some(), "{plan:#?}");
            assert!(
                plan.steps.iter().any(|s| s.actual_rows.is_some()),
                "{plan:#?}"
            );
        } else {
            assert!(
                plan.steps.iter().any(|s| s.estimated_rows.is_some()),
                "{plan:#?}"
            );
        }
    }
}
