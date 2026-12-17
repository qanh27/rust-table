//! The SQLite session passes the shared suite, plus what only SQLite has.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use rt_core::{
    ColumnOrigin, ConnectionConfig, ConnectionId, DbError, Endpoint, Engine, EnvTag, Product,
    SafeMode, SecretRef, TableRef, TlsConfig, TypeCategory, Value,
};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_testutil::session_suite::{self, SuiteSql, collect};

const SQL: SuiteSql = SuiteSql {
    rows: |n| {
        format!(
            "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < {n}) SELECT n FROM s"
        )
    },
    slow: "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 10000000000) SELECT count(*) FROM s",
    syntax_error: "SELEC 1",
    cancel_may_complete: false,
};

fn config(path: &Path, safe_mode: SafeMode) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "test".into(),
        group: None,
        engine: Engine::Sqlite,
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
        deny_file_access: false,
        mongo: Default::default(),
    }
}

async fn session(db: &rt_testutil::TestDb, safe_mode: SafeMode) -> Box<dyn Session> {
    rt_driver::connect(&config(Path::new(&db.name), safe_mode), None, None)
        .await
        .unwrap()
}

fn keys_db() -> rt_testutil::TestDb {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/keys.sql").unwrap();
    db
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

#[tokio::test(flavor = "multi_thread")]
async fn passes_the_shared_suite() {
    let db = keys_db();
    let s = session(&db, SafeMode::Off).await;
    assert_eq!(s.server().product, Product::Sqlite);
    assert_eq!(s.server().version.major, 3);
    session_suite::run_all(s, &SQL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_safe_mode_refuses_writes() {
    let db = keys_db();
    let mut s = session(&db, SafeMode::ReadOnly).await;
    let (r, events) = collect(&mut s, "SELECT count(*) FROM k_pk", &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    assert_eq!(rows(&events), vec![vec![Value::text("2")]]);
    let (r, _) = collect(&mut s, "DELETE FROM k_pk", &[]).await;
    assert!(matches!(r, Err(DbError::ReadOnly(_))), "{r:?}");
    assert_eq!(
        db.column("SELECT count(*) FROM k_pk").unwrap(),
        vec![Some("2".into())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_errors() {
    let missing = std::env::temp_dir().join("rt_test_does_not_exist.sqlite");
    let r = rt_driver::connect(&config(&missing, SafeMode::Off), None, None).await;
    assert!(
        matches!(r, Err(DbError::Connect(_))),
        "missing file is not created: {:?}",
        r.err()
    );
    assert!(!missing.exists());

    let not_db = std::env::temp_dir().join(format!("rt_test_not_db_{}.sqlite", std::process::id()));
    std::fs::write(
        &not_db,
        b"this is not a database, just some text that is long enough",
    )
    .unwrap();
    let r = rt_driver::connect(&config(&not_db, SafeMode::Off), None, None).await;
    let _ = std::fs::remove_file(&not_db);
    assert!(matches!(r, Err(DbError::Connect(_))), "{:?}", r.err());
}

#[tokio::test(flavor = "multi_thread")]
async fn transaction_status() {
    let db = keys_db();
    let mut s = session(&db, SafeMode::Off).await;
    assert_eq!(s.in_transaction(), Some(false));
    let (r, events) = collect(&mut s, "BEGIN", &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    assert_eq!(affected(&events), None);
    assert_eq!(s.in_transaction(), Some(true));
    collect(&mut s, "DELETE FROM k_none", &[]).await.0.unwrap();
    collect(&mut s, "ROLLBACK", &[]).await.0.unwrap();
    assert_eq!(s.in_transaction(), Some(false));
    assert_eq!(
        db.column("SELECT count(*) FROM k_none").unwrap(),
        vec![Some("2".into())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn columns_carry_declared_type_and_origin() {
    let db = keys_db();
    let mut s = session(&db, SafeMode::Off).await;
    let (_, events) = collect(
        &mut s,
        "SELECT id, name AS n, id + 1 AS computed FROM k_pk ORDER BY id",
        &[],
    )
    .await;
    let ResultEvent::Columns(cols) = &events[0] else {
        panic!("{events:?}")
    };
    assert_eq!(
        cols.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["id", "n", "computed"]
    );
    assert_eq!(cols[0].ty.engine_name, "INTEGER");
    assert_eq!(cols[0].ty.category, TypeCategory::Numeric);
    assert_eq!(
        cols[1].origin,
        Some(ColumnOrigin::Named {
            table: TableRef {
                database: Some("main".into()),
                schema: None,
                name: "k_pk".into()
            },
            column: "name".into(),
        })
    );
    assert_eq!(cols[2].origin, None);
    assert_eq!(cols[2].ty.engine_name, "");
    assert_eq!(
        rows(&events),
        vec![
            vec![Value::text("1"), Value::text("a"), Value::text("2")],
            vec![Value::text("2"), Value::text("b"), Value::text("3")],
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn parameters_are_bound() {
    let db = keys_db();
    let mut s = session(&db, SafeMode::Off).await;
    let (r, events) = collect(
        &mut s,
        "SELECT ?1, ?2, typeof(?2), hex(?3), ?1 = 'it''s'",
        &[
            Value::text("it's"),
            Value::Null,
            Value::Bytes(vec![0, 255].into()),
        ],
    )
    .await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    assert_eq!(
        rows(&events),
        vec![vec![
            Value::text("it's"),
            Value::Null,
            Value::text("null"),
            Value::text("00FF"),
            Value::text("1")
        ]]
    );
    let (r, _) = collect(&mut s, "SELECT ?1, ?2", &[Value::text("only one")]).await;
    assert!(matches!(r, Err(DbError::Other { .. })), "{r:?}");
    let (r, _) = collect(
        &mut s,
        "SELECT ?",
        &[Value::Truncated {
            prefix: "x".into(),
            total_len: 9,
        }],
    )
    .await;
    assert!(r.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn affected_counts_only_the_statement_itself() {
    let db = keys_db();
    let mut s = session(&db, SafeMode::Off).await;
    // k_pk_touch updates k_pk again for each row: those changes are not counted.
    let (r, events) = collect(&mut s, "UPDATE k_pk SET name = name", &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    assert_eq!(affected(&events), Some(2));
    // DDL right after: not the stale 2.
    let (_, events) = collect(&mut s, "CREATE TABLE t_new (x)", &[]).await;
    assert_eq!(affected(&events), Some(0));
    let (_, events) = collect(&mut s, "UPDATE k_pk SET name = 'z' WHERE id = 99", &[]).await;
    assert_eq!(affected(&events), Some(0));
    let (_, events) = collect(&mut s, "SELECT 1", &[]).await;
    assert_eq!(affected(&events), None);
    let (r, events) = collect(
        &mut s,
        "INSERT INTO k_none VALUES ('r', 7) RETURNING n, v",
        &[],
    )
    .await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    assert_eq!(
        rows(&events),
        vec![vec![Value::text("7"), Value::text("r")]]
    );
    assert_eq!(affected(&events), Some(1));
    let (r, _) = collect(
        &mut s,
        "INSERT INTO k_unique_notnull VALUES ('A', 'dup')",
        &[],
    )
    .await;
    assert!(matches!(r, Err(DbError::Constraint { .. })), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn attached_databases() {
    let db = keys_db();
    let other = rt_testutil::sqlite();
    other
        .exec("CREATE TABLE far (v TEXT); INSERT INTO far VALUES ('away');")
        .unwrap();
    let mut s = session(&db, SafeMode::Off).await;
    collect(
        &mut s,
        "ATTACH DATABASE ?1 AS \"other db\"",
        &[Value::text(&other.name)],
    )
    .await
    .0
    .unwrap();
    let (_, events) = collect(&mut s, "SELECT v FROM \"other db\".far", &[]).await;
    let ResultEvent::Columns(cols) = &events[0] else {
        panic!("{events:?}")
    };
    assert!(
        matches!(&cols[0].origin, Some(ColumnOrigin::Named { table, .. }) if table.database.as_deref() == Some("other db"))
    );
    assert_eq!(rows(&events), vec![vec![Value::text("away")]]);
    collect(&mut s, "DETACH DATABASE \"other db\"", &[])
        .await
        .0
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_name_no_sql_and_point_at_the_token() {
    let db = keys_db();
    let mut s = session(&db, SafeMode::Off).await;
    let (r, _) = collect(&mut s, "SELECT 'sécret value', * FORM k_pk", &[]).await;
    let Err(DbError::Syntax {
        message,
        code,
        position,
    }) = r
    else {
        panic!("{r:?}")
    };
    assert!(!message.contains("sécret"), "{message}");
    assert!(message.contains("FORM"), "{message}");
    // 1-based character position of `FORM`: `é` is 2 bytes, so a byte offset would say 27.
    assert_eq!(position, Some(26));
    assert_eq!(code.as_deref(), Some("SQLITE_ERROR"));
    // Incomplete: SQLite gives no offset; the end, as Postgres says.
    let (r, _) = collect(&mut s, "SELECT 'é' +  ", &[]).await;
    assert!(
        matches!(
            r,
            Err(DbError::Syntax {
                position: Some(13),
                ..
            })
        ),
        "{r:?}"
    );
    let (r, _) = collect(&mut s, "SELECT * FROM no_such_table", &[]).await;
    assert!(
        matches!(&r, Err(DbError::Other { message, .. }) if message.contains("no such table")),
        "{r:?}"
    );
}
