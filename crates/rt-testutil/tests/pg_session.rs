//! M1-04: the Postgres session on PG 14 and 17: the shared suite, then what is
//! specific to Postgres (types and origins from `prepare`, text values,
//! bound writes, error classes). Skips when `RT_TEST_PG*` is unset.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rt_core::{ColumnOrigin, DbError, TypeCategory, Value};
use rt_driver::{ExecOutcome, ResultEvent, Session};
use rt_testutil::TestDb;
use rt_testutil::session_suite::{SuiteSql, collect, run_all};

const SUITE: SuiteSql = SuiteSql {
    rows: |n| format!("SELECT g FROM generate_series(1, {n}) g"),
    slow: "SELECT pg_sleep(30)",
    syntax_error: "SELEC 1",
    cancel_may_complete: false,
};

fn servers() -> Vec<(u32, TestDb)> {
    [14, 17]
        .into_iter()
        .filter_map(|v| rt_testutil::pg(v).map(|db| (v, db)))
        .collect()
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

fn text(v: &Value) -> Option<&str> {
    v.as_text()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_suite() {
    for (v, db) in servers() {
        let mut s = session(&db).await;
        assert_eq!(s.server().version.major, v);
        // Read from the handshake (2026-12-15): what the server says when asked.
        let (_, events) = collect(&mut s, rt_sql::engines::postgres::SERVER_VERSION, &[]).await;
        let asked = rows(&events);
        let num: u32 = text(&asked[0][0]).unwrap().parse().unwrap();
        let version = s.server().version;
        assert_eq!((version.major, version.minor), (num / 10_000, num % 10_000));
        run_all(s, &SUITE).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn types_origins_and_text_values() {
    for (_, db) in servers() {
        db.load_fixture("postgres/types.sql").unwrap();
        let mut s = session(&db).await;
        let (r, events) = collect(
            &mut s,
            "SELECT id, c_numeric, c_tstz, c_enum, c_int_arr, c_bytea, c_jsonb, id + 1 AS computed \
             FROM types_pg ORDER BY id",
            &[],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{events:?}");
        let ResultEvent::Columns(cols) = &events[0] else {
            panic!("{events:?}")
        };
        let shape: Vec<_> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.ty.engine_name.as_str(), c.ty.category))
            .collect();
        assert_eq!(
            shape,
            [
                ("id", "int4", TypeCategory::Numeric),
                ("c_numeric", "numeric", TypeCategory::Numeric),
                ("c_tstz", "timestamptz", TypeCategory::DateTime),
                ("c_enum", "mood", TypeCategory::Enum),
                ("c_int_arr", "_int4", TypeCategory::Array),
                ("c_bytea", "bytea", TypeCategory::Binary),
                ("c_jsonb", "jsonb", TypeCategory::Json),
                ("computed", "int4", TypeCategory::Numeric),
            ]
        );
        assert!(matches!(
            cols[1].origin,
            Some(ColumnOrigin::PgAttribute { attnum: 6, .. })
        ));
        assert_eq!(cols[7].origin, None, "a computed column has no origin");
        let all = rows(&events);
        let typical = &all[1];
        assert_eq!(text(&typical[1]), Some("12.50000000000000000000"));
        assert_eq!(text(&typical[3]), Some("ok"));
        assert_eq!(text(&typical[4]), Some("{1,2,3}"));
        assert_eq!(
            text(&typical[5]),
            Some("\\x00ff"),
            "bytea as the server's hex text"
        );
        let extremes = &all[2];
        assert_eq!(
            text(&extremes[1]),
            Some("12345678901234567890.12345678901234567890")
        );
        assert!(all[0][1..7].iter().all(Value::is_null), "NULLs stay NULL");
        assert_eq!(events.last(), Some(&ResultEvent::Done { affected: None }));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_with_bound_text_parameters() {
    for (_, db) in servers() {
        db.exec(
            "CREATE TABLE w (id int PRIMARY KEY, n numeric, at timestamptz, doc jsonb, b bytea)",
        )
        .unwrap();
        let mut s = session(&db).await;
        let (r, events) = collect(
            &mut s,
            "INSERT INTO w VALUES ($1::text::int4, $2::text::numeric, $3::text::timestamptz, $4::text::jsonb, $5)",
            &[
                Value::text("1"),
                Value::text("12345678901234567890.5"),
                Value::Null,
                Value::text("{\"a\": [1, 2]}"),
                Value::Bytes(vec![0, 255].into()),
            ],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        assert_eq!(events, [ResultEvent::Done { affected: Some(1) }]);
        let (_, events) = collect(&mut s, "UPDATE w SET n = n + 1", &[]).await;
        assert_eq!(events, [ResultEvent::Done { affected: Some(1) }]);
        assert_eq!(
            db.column("SELECT concat_ws('|', n, at, doc, encode(b, 'hex')) FROM w")
                .unwrap(),
            [Some(
                "12345678901234567891.5|{\"a\": [1, 2]}|00ff".to_string()
            )]
        );
    }
}

/// Reads with parameters come back binary; for the types it decodes, the
/// values equal the text path's, and other types are refused clearly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parameterised_reads_match_the_text_path() {
    for (v, db) in servers() {
        db.load_fixture("postgres/types.sql").unwrap();
        let mut s = session(&db).await;
        let cols = "id, label, c_smallint, c_int, c_bigint, c_real, c_double, c_text, c_varchar, \
                    c_char, c_bytea, c_bool, c_enum, c_oid, 'x'::\"char\" AS ch, 'n'::name AS nm";
        let (r, text) = collect(
            &mut s,
            &format!("SELECT {cols} FROM types_pg WHERE id >= 1 ORDER BY id"),
            &[],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{text:?}");
        let (r, binary) = collect(
            &mut s,
            &format!("SELECT {cols} FROM types_pg WHERE id >= $1::text::int4 ORDER BY id"),
            &[Value::text("1")],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{binary:?}");
        assert_eq!(binary.first(), text.first(), "PG {v}: same columns");
        assert!(!rows(&text).is_empty());
        assert_eq!(rows(&binary), rows(&text), "PG {v}");
        assert_eq!(binary.last(), Some(&ResultEvent::Done { affected: None }));

        // Every type (numeric, timestamptz, json, arrays, inet …) comes back
        // as the text path prints it, through a cursor (M1-40), in a
        // transaction or not, and leaves no cursor behind.
        let (_, text) = collect(&mut s, "SELECT * FROM types_pg ORDER BY id", &[]).await;
        let all = "SELECT * FROM types_pg WHERE id >= $1::text::int4 ORDER BY id";
        for (begin, end) in [(None, None), (Some("BEGIN"), Some("ROLLBACK"))] {
            if let Some(b) = begin {
                assert_eq!(collect(&mut s, b, &[]).await.0, Ok(ExecOutcome::Completed));
            }
            let (r, bound) = collect(&mut s, all, &[Value::text("0")]).await;
            assert_eq!(r, Ok(ExecOutcome::Completed), "{bound:?}");
            assert_eq!(bound.first(), text.first(), "PG {v}: same columns");
            assert_eq!(rows(&bound), rows(&text), "PG {v}, {begin:?}");
            assert_eq!(bound.last(), Some(&ResultEvent::Done { affected: None }));
            if let Some(e) = end {
                assert_eq!(collect(&mut s, e, &[]).await.0, Ok(ExecOutcome::Completed));
            }
            let (_, open) = collect(&mut s, "SELECT count(*) FROM pg_cursors", &[]).await;
            assert_eq!(
                rows(&open)[0][0].as_text(),
                Some("0"),
                "PG {v}: cursor closed"
            );
        }
        // A failing bound read still fails as itself.
        let (r, _) = collect(
            &mut s,
            "SELECT c_numeric FROM types_pg WHERE id = $1::text::int4",
            &[Value::text("not a number")],
        )
        .await;
        // 22P02, invalid text for an integer.
        assert!(matches!(r, Err(DbError::Other { .. })), "{r:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn errors_are_classified_without_row_values() {
    for (_, db) in servers() {
        db.exec("CREATE TABLE k (id int PRIMARY KEY)").unwrap();
        db.exec("INSERT INTO k VALUES (424242)").unwrap();
        let mut s = session(&db).await;
        let (r, _) = collect(&mut s, "INSERT INTO k VALUES (424242)", &[]).await;
        match r {
            Err(DbError::Constraint {
                message,
                constraint,
            }) => {
                assert_eq!(constraint.as_deref(), Some("k_pkey"));
                assert!(
                    !message.contains("424242"),
                    "the DETAIL with the value is left out: {message}"
                );
            }
            other => panic!("{other:?}"),
        }
        let (r, _) = collect(&mut s, "SELECT * FORM k", &[]).await;
        assert_eq!(
            r,
            Err(DbError::Syntax {
                message: "syntax error at or near \"FORM\"".into(),
                code: Some("42601".into()),
                position: Some(10),
            })
        );
        let (r, _) = collect(&mut s, "SELECT nope FROM k", &[]).await;
        // An unknown column (or table) carries its position too, for the
        // editor's underline (2026-12-09).
        assert!(
            matches!(r, Err(DbError::Other { code: Some(ref c), position: Some(8), .. }) if c == "42703"),
            "{r:?}"
        );
        let (r, _) = collect(&mut s, "SELECT * FROM nope_tbl", &[]).await;
        assert!(
            matches!(r, Err(DbError::Other { code: Some(ref c), position: Some(15), .. }) if c == "42P01"),
            "{r:?}"
        );
        // A statement prepare can't describe still runs (names only).
        let (r, events) = collect(&mut s, "SHOW search_path", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        assert_eq!(rows(&events).len(), 1);
        // Transactions are plain statements; DDL reports 0 affected.
        for sql in ["BEGIN", "CREATE TABLE t2 (x int)", "ROLLBACK"] {
            let (r, events) = collect(&mut s, sql, &[]).await;
            assert_eq!(r, Ok(ExecOutcome::Completed), "{sql}");
            assert_eq!(
                events.last(),
                Some(&ResultEvent::Done { affected: Some(0) }),
                "{sql}"
            );
        }
        assert_eq!(db.column("SELECT to_regclass('t2')::text").unwrap(), [None]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_password_and_unknown_database() {
    let Some(db) = rt_testutil::pg(17) else {
        return;
    };
    let (mut cfg, _) = db.config().unwrap();
    let wrong = rt_core::Secret::new("wrong");
    let r = rt_driver::connect(&cfg, Some(&wrong), None).await.err();
    assert_eq!(r, Some(DbError::Auth));
    cfg.database = Some("no_such_db".into());
    let (_, secret) = db.config().unwrap();
    let r = rt_driver::connect(&cfg, secret.as_ref(), None).await.err();
    assert!(
        matches!(r, Some(DbError::Connect(ref m)) if m.contains("no_such_db")),
        "{r:?}"
    );
}

fn shape(events: &[ResultEvent]) -> Vec<String> {
    events
        .iter()
        .map(|e| match e {
            ResultEvent::Columns(c) => format!(
                "cols {}",
                c.iter()
                    .map(|c| c.ty.engine_name.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            ResultEvent::Rows(r) => format!("rows {}", r.len()),
            ResultEvent::Done { affected } => format!("done {affected:?}"),
            ResultEvent::Notice(n) => format!("notice {n}"),
        })
        .collect()
}

/// M1-28: notices arrive with their statement, before its `Done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notices_arrive_with_their_statement() {
    for (v, db) in servers() {
        let mut s = session(&db).await;
        let (r, events) = collect(
            &mut s,
            "DO $$ BEGIN RAISE NOTICE 'hello %', 42; RAISE WARNING 'careful'; END $$",
            &[],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        assert_eq!(
            shape(&events),
            [
                "notice NOTICE: hello 42",
                "notice WARNING: careful",
                "done Some(0)"
            ],
            "PG {v}"
        );
        // A notice from a query that returns rows, and none left for the next statement.
        let (_, events) = collect(
            &mut s,
            "SELECT 1 AS n FROM (SELECT set_config('client_min_messages', 'notice', false)) x \
             WHERE pg_notify('c', '') IS NULL",
            &[],
        )
        .await;
        assert!(
            events.iter().all(|e| !matches!(e, ResultEvent::Notice(_))),
            "{events:?}"
        );
    }
}

/// M1-28: a script gives one result per statement, typed; the first error stops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripts_give_one_result_per_statement() {
    for (v, db) in servers() {
        let mut s = session(&db).await;
        let (r, events) = collect(
            &mut s,
            "SELECT 1 AS a; SELECT 'x'::text AS b, 2::int8 AS c;\n\
             CREATE TEMP TABLE m (x int); INSERT INTO m VALUES (1), (2)",
            &[],
        )
        .await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        assert_eq!(
            shape(&events),
            [
                "cols int4",
                "rows 1",
                "done None",
                "cols text,int8",
                "rows 1",
                "done None",
                "done Some(0)",
                "done Some(2)"
            ],
            "PG {v}"
        );
        let (r, events) = collect(&mut s, "SELECT 1 AS a; SELEC 2; SELECT 3 AS c", &[]).await;
        assert!(matches!(r, Err(DbError::Syntax { .. })), "{r:?}");
        assert_eq!(
            shape(&events),
            ["cols int4", "rows 1", "done None"],
            "PG {v}"
        );
    }
}

/// Session settings run without a description (2026-12-15): they still
/// take effect, end with no columns, and fail with the server's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_settings_run_at_once() {
    for (_, db) in servers() {
        let mut s = session(&db).await;
        let (r, events) = collect(&mut s, "SET search_path = pg_catalog, public", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        assert!(
            !events.iter().any(|e| matches!(e, ResultEvent::Columns(_))),
            "{events:?}"
        );
        let (_, events) = collect(&mut s, "SHOW search_path", &[]).await;
        assert_eq!(text(&rows(&events)[0][0]), Some("pg_catalog, public"));
        let (r, _) = collect(&mut s, "RESET search_path", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        let (r, _) = collect(&mut s, "SET no_such_setting = 1", &[]).await;
        assert!(
            matches!(&r, Err(DbError::Other { code: Some(c), .. }) if c == "42704"),
            "{r:?}"
        );
        // In a failed transaction: the server's 25P02, as for any statement.
        let (r, _) = collect(&mut s, "BEGIN", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
        let (r, _) = collect(&mut s, "SELECT 1/0", &[]).await;
        assert!(r.is_err(), "{r:?}");
        let (r, _) = collect(&mut s, "SET search_path = public", &[]).await;
        assert!(
            matches!(&r, Err(DbError::Other { code: Some(c), .. }) if c == "25P02"),
            "{r:?}"
        );
        let (r, _) = collect(&mut s, "ROLLBACK", &[]).await;
        assert_eq!(r, Ok(ExecOutcome::Completed));
    }
}
