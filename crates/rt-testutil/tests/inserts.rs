//! The one INSERT builder on each engine. New rows of a change set
//! read back with what the server filled in (an identity, column
//! defaults), by `RETURNING` or by the read-back query; literal inserts (export,
//! copy as INSERT) run as written and store exactly their values.

#![allow(clippy::unwrap_used)]

use rt_core::{ChangeSet, TableRef, Value};
use rt_driver::{ExecOutcome, Session};
use rt_sql::Dialect;
use rt_sql::write::{ReadBack, ValueMode, change_set_sql, insert};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

mod common;

fn t(s: &str) -> Value {
    Value::text(s)
}

/// Runs `sql`, which must complete; its rows.
async fn exec(s: &mut Box<dyn Session>, sql: &rt_sql::Sql) -> Vec<Vec<Value>> {
    common::rows(s, &sql.text, &sql.params).await
}

async fn check(name: &str, db: TestDb, create: &str, table: TableRef) {
    db.exec(create).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = Dialect::for_server(s.server()).unwrap();
    let schema = common::table_schema(&mut s, &d, &table).await;
    let columns = schema.columns;
    // DuckDB has no identity: a sequence's default fills it, as a serial's.
    assert!(
        columns[0].identity.is_some() || columns[0].default.is_some(),
        "{name}: the server fills id"
    );

    // (id, n DEFAULT 7, label DEFAULT 'none', data)
    let mut c = ChangeSet::new(vec![0]);
    let labelled = c.insert();
    c.edit_new(labelled, 2, Some(t("x"))).unwrap();
    c.insert();
    let keyed = c.insert();
    c.edit_new(keyed, 0, Some(t("50"))).unwrap();
    c.edit_new(keyed, 1, Some(Value::Null)).unwrap();
    let statements = change_set_sql(&d, &table, &columns, &c, true).unwrap();

    let (r, _) = collect(&mut s, rt_sql::session::begin_transaction(), &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    let mut back = Vec::new();
    for st in &statements {
        let returned = exec(&mut s, &st.sql).await;
        match st.read_back.as_ref().unwrap() {
            ReadBack::Returning => back.extend(returned),
            ReadBack::Query(q) => back.extend(exec(&mut s, q).await),
            ReadBack::Unknown => panic!("{name}: {} can't be read back", st.sql.text),
        }
    }
    let (r, _) = collect(&mut s, rt_sql::session::end_transaction(true), &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));

    assert_eq!(back.len(), 3, "{name}: one row each: {back:?}");
    let ids: Vec<&Value> = back.iter().map(|r| &r[0]).collect();
    assert!(
        ids[..2]
            .iter()
            .all(|v| v.as_text().is_some_and(|t| t != "50")),
        "{name}: generated ids: {back:?}"
    );
    assert_eq!(back[0][1..], [t("7"), t("x"), Value::Null], "{name}");
    assert_eq!(back[1][1..], [t("7"), t("none"), Value::Null], "{name}");
    assert_eq!(
        back[2],
        [t("50"), Value::Null, t("none"), Value::Null],
        "{name}"
    );
    let stored = common::rows(&mut s, "SELECT * FROM rt_ins ORDER BY id", &[]).await;
    let mut want = back.clone();
    want.sort_by_key(|r| r[0].as_text().and_then(|t| t.parse::<i64>().ok()));
    assert_eq!(stored, want, "{name}: read back is what's stored");

    // Literals, several rows: what export and copy as INSERT write.
    let rows = vec![
        vec![
            t("60"),
            t("-1"),
            t("it's a\\b \u{0}?"),
            Value::Bytes(vec![0, 0x27, 0x5c, 0xff].into()),
        ],
        vec![t("61"), Value::Null, t("naïve 'quoted' %_"), Value::Null],
    ];
    let rows = if d.server.product == rt_core::Product::Postgres {
        // Postgres text can't hold NUL.
        rows.into_iter()
            .map(|mut r| {
                r[2] = t(&r[2].as_text().unwrap().replace('\u{0}', ""));
                r
            })
            .collect()
    } else {
        rows
    };
    let all: Vec<&rt_core::Column> = columns.iter().collect();
    let sql = insert(&d, &table, &all, &rows, ValueMode::Literals).unwrap();
    assert!(sql.params.is_empty());
    exec(&mut s, &sql).await;
    let stored = common::rows(
        &mut s,
        "SELECT * FROM rt_ins WHERE id >= 60 ORDER BY id",
        &[],
    )
    .await;
    // Postgres sends every value as text: bytea reads back as `\x…`.
    let want: Vec<Vec<Value>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|v| match v {
                    Value::Bytes(b) if d.server.product == rt_core::Product::Postgres => {
                        let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                        t(&format!("\\x{hex}"))
                    }
                    v => v.clone(),
                })
                .collect()
        })
        .collect();
    assert_eq!(stored, want, "{name}: literals store exactly their values");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inserted_rows_read_back_with_server_defaults() {
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            check(
                &format!("postgres {v}"),
                db,
                "CREATE TABLE rt_ins (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                 n INT DEFAULT 7, label VARCHAR(40) DEFAULT 'none', data BYTEA)",
                TableRef::in_schema("public", "rt_ins"),
            )
            .await;
        }
    }
    for (name, db) in [
        ("mysql 8.0", rt_testutil::mysql("8.0")),
        ("mysql 8.4", rt_testutil::mysql("8.4")),
        ("mariadb 11.4", rt_testutil::mariadb("11.4")),
    ] {
        let Some(db) = db else { continue };
        let table = TableRef {
            database: Some(db.name().to_string()),
            schema: None,
            name: "rt_ins".into(),
        };
        check(
            name,
            db,
            "CREATE TABLE rt_ins (id INT AUTO_INCREMENT PRIMARY KEY, \
             n INT DEFAULT 7, label VARCHAR(40) DEFAULT 'none', data BLOB)",
            table,
        )
        .await;
    }
    let table = TableRef {
        database: Some("main".into()),
        schema: None,
        name: "rt_ins".into(),
    };
    check(
        "sqlite",
        rt_testutil::sqlite(),
        "CREATE TABLE rt_ins (id INTEGER PRIMARY KEY, n INTEGER DEFAULT 7, \
         label TEXT DEFAULT 'none', data BLOB)",
        table,
    )
    .await;
    check(
        "duckdb",
        rt_testutil::duckdb(),
        "CREATE SEQUENCE rt_ins_id; \
         CREATE TABLE rt_ins (id INTEGER PRIMARY KEY DEFAULT nextval('rt_ins_id'), \
         n INTEGER DEFAULT 7, label VARCHAR DEFAULT 'none', data BLOB)",
        TableRef::in_schema("main", "rt_ins"),
    )
    .await;
}
