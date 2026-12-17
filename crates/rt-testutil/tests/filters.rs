//! Every operator the filter bar offers, per type category, returns
//! the same rows as a hand-written `WHERE` on each engine. Column types come
//! from the real catalog (as the app reads them), so the casts `rt-sql`
//! writes are the ones the app sends. Servers whose `RT_TEST_*` URL is
//! unset are skipped.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use common::rows;
use rt_core::{Product, TableRef, Value};
use rt_sql::browse::{count_query, table_query};
use rt_sql::filter::{Filter, Filters, Op, RawWhere};
use rt_testutil::TestDb;

mod common;

const ROWS: &str = "INSERT INTO filtered (id, n, price, label, flag, day, doc) VALUES \
    (1, 5, 10.50, 'Apple', TRUE, '2026-01-05', '{\"a\": 1}'), \
    (2, -3, 0.00, 'apple pie', FALSE, '2026-02-10', '{\"b\": \"Apple\"}'), \
    (3, NULL, 99.99, '50% off', TRUE, NULL, NULL), \
    (4, 12, NULL, NULL, NULL, '2026-01-31', '[1, 2]'), \
    (5, 5, 10.50, 'banana_split', FALSE, '2025-12-31', '{\"a\": 2}'), \
    (6, 0, 1000.00, 'Cherry', TRUE, '2026-03-01', '{}')";

fn ids(rows: Vec<Vec<Value>>) -> Vec<String> {
    rows.into_iter()
        .map(|r| r[0].as_text().unwrap_or("NULL").to_string())
        .collect()
}

/// (column, operator, values, hand-written condition). `{text}` is the
/// engine's spelling of a cast to text, for the JSON column.
fn cases(product: Product) -> Vec<(&'static str, Op, Vec<&'static str>, String)> {
    use Op::*;
    let text = match product {
        Product::MySql | Product::MariaDb => "CHAR",
        _ => "TEXT",
    };
    let mut c: Vec<(&str, Op, Vec<&str>, String)> = vec![
        ("n", Eq, vec!["5"], "n = 5".into()),
        ("n", Ne, vec!["5"], "n <> 5".into()),
        ("n", Lt, vec!["5"], "n < 5".into()),
        ("n", Gt, vec!["0"], "n > 0".into()),
        ("n", Le, vec!["0"], "n <= 0".into()),
        ("n", Ge, vec!["5"], "n >= 5".into()),
        ("n", Between, vec!["0", "5"], "n BETWEEN 0 AND 5".into()),
        ("n", In, vec!["5", " 12"], "n IN (5, 12)".into()),
        ("n", IsNull, vec![], "n IS NULL".into()),
        ("n", IsNotNull, vec![], "n IS NOT NULL".into()),
        ("price", Eq, vec!["10.5"], "price = 10.5".into()),
        ("price", Gt, vec!["99.99"], "price > 99.99".into()),
        (
            "price",
            Between,
            vec!["10.5", "99.99"],
            "price BETWEEN 10.5 AND 99.99".into(),
        ),
        ("day", Eq, vec!["2026-01-31"], "day = '2026-01-31'".into()),
        ("day", Ne, vec!["2026-01-31"], "day <> '2026-01-31'".into()),
        ("day", Lt, vec!["2026-01-31"], "day < '2026-01-31'".into()),
        ("day", Gt, vec!["2026-01-31"], "day > '2026-01-31'".into()),
        ("day", Le, vec!["2026-01-31"], "day <= '2026-01-31'".into()),
        ("day", Ge, vec!["2026-01-31"], "day >= '2026-01-31'".into()),
        (
            "day",
            Between,
            vec!["2026-01-01", "2026-02-28"],
            "day BETWEEN '2026-01-01' AND '2026-02-28'".into(),
        ),
        (
            "day",
            In,
            vec!["2026-01-05", "2026-03-01"],
            "day IN ('2026-01-05', '2026-03-01')".into(),
        ),
        ("day", IsNull, vec![], "day IS NULL".into()),
        ("day", IsNotNull, vec![], "day IS NOT NULL".into()),
        (
            "label",
            Contains,
            vec!["APPLE"],
            "LOWER(label) LIKE '%apple%'".into(),
        ),
        // LIKE's wildcards are only themselves.
        ("label", Contains, vec!["50%"], "label = '50% off'".into()),
        (
            "label",
            Contains,
            vec!["_"],
            "label = 'banana_split'".into(),
        ),
        (
            "label",
            NotContains,
            vec!["apple"],
            "NOT (LOWER(label) LIKE '%apple%')".into(),
        ),
        (
            "label",
            StartsWith,
            vec!["ch"],
            "LOWER(label) LIKE 'ch%'".into(),
        ),
        ("label", Eq, vec!["Apple"], "label = 'Apple'".into()),
        ("label", Ne, vec!["Apple"], "label <> 'Apple'".into()),
        ("label", Like, vec!["%pp%"], "label LIKE '%pp%'".into()),
        (
            "label",
            In,
            vec!["Apple", "Cherry"],
            "label IN ('Apple', 'Cherry')".into(),
        ),
        ("label", IsNull, vec![], "label IS NULL".into()),
        ("label", IsNotNull, vec![], "label IS NOT NULL".into()),
        ("flag", Eq, vec!["true"], "flag = TRUE".into()),
        ("flag", Eq, vec!["False"], "flag = FALSE".into()),
        ("flag", IsNull, vec![], "flag IS NULL".into()),
        ("flag", IsNotNull, vec![], "flag IS NOT NULL".into()),
        (
            "doc",
            Contains,
            vec!["apple"],
            format!("LOWER(CAST(doc AS {text})) LIKE '%apple%'"),
        ),
        (
            "doc",
            NotContains,
            vec!["\"a\""],
            format!("CAST(doc AS {text}) NOT LIKE '%\"a\"%'"),
        ),
        ("doc", IsNull, vec![], "doc IS NULL".into()),
        ("doc", IsNotNull, vec![], "doc IS NOT NULL".into()),
    ];
    if product != Product::Sqlite {
        c.extend([
            ("mood", Eq, vec!["ok"], "mood = 'ok'".to_string()),
            ("mood", Ne, vec!["ok"], "mood <> 'ok'".to_string()),
            (
                "mood",
                In,
                vec!["ok", "sad"],
                "mood IN ('ok', 'sad')".to_string(),
            ),
            ("mood", IsNull, vec![], "mood IS NULL".to_string()),
            ("mood", IsNotNull, vec![], "mood IS NOT NULL".to_string()),
        ]);
    }
    if matches!(product, Product::Postgres | Product::DuckDb) {
        let one = "00000000-0000-0000-0000-000000000001";
        c.extend([
            ("tag", Eq, vec![one], format!("tag = '{one}'")),
            ("tag", Ne, vec![one], format!("tag <> '{one}'")),
            (
                "tag",
                In,
                vec![one, "00000000-0000-0000-0000-000000000006"],
                format!("tag IN ('{one}', '00000000-0000-0000-0000-000000000006')"),
            ),
            ("tag", IsNull, vec![], "tag IS NULL".to_string()),
            ("tag", IsNotNull, vec![], "tag IS NOT NULL".to_string()),
        ]);
    }
    c
}

async fn check(name: &str, db: TestDb, setup: &[&str], table: TableRef) {
    db.exec_statements(setup).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = rt_sql::Dialect::for_server(s.server()).unwrap();
    let product = s.server().product;

    // The columns' types as the app reads them.
    let schema = common::table_schema(&mut s, &d, &table).await;

    let mut covered = BTreeSet::new();
    let key = ["id".to_string()];
    for (column, op, values, hand) in cases(product) {
        let ty = schema.column(column).unwrap().ty.clone();
        covered.insert((format!("{:?}", ty.category), format!("{op:?}")));
        assert!(
            Op::for_category(ty.category).contains(&op),
            "{name}: {column} ({ty:?}) isn't offered {op:?}"
        );
        let filters = Filters {
            raw: None,
            any: false,
            items: vec![Filter {
                column: column.into(),
                ty,
                op,
                values: values.iter().map(|v| v.to_string()).collect(),
            }],
        };
        let sql = table_query(&d, &table, &filters, &[], &key, 300, 0);
        let got = ids(rows(&mut s, &sql.text, &sql.params).await);
        let want = ids(rows(
            &mut s,
            &format!("SELECT * FROM filtered WHERE {hand} ORDER BY id"),
            &[],
        )
        .await);
        assert_eq!(got, want, "{name}: {column} {op:?} {values:?} vs {hand}");
        assert!(
            !want.is_empty(),
            "{name}: {hand} matches nothing; a weak case"
        );
    }
    // Every operator offered for every category here has a case.
    for c in schema.columns.iter().filter(|c| c.name != "id") {
        for op in Op::for_category(c.ty.category) {
            let k = (format!("{:?}", c.ty.category), format!("{op:?}"));
            assert!(covered.contains(&k), "{name}: no case for {k:?}");
        }
    }

    // Two rows joined by AND, then by OR.
    let n_ty = schema.column("n").unwrap().ty.clone();
    let label_ty = schema.column("label").unwrap().ty.clone();
    let mut both = Filters {
        raw: None,
        any: false,
        items: vec![
            Filter {
                column: "n".into(),
                ty: n_ty,
                op: Op::Ge,
                values: vec!["5".into()],
            },
            Filter {
                column: "label".into(),
                ty: label_ty,
                op: Op::Contains,
                values: vec!["a".into()],
            },
        ],
    };
    for (any, hand) in [
        (false, "n >= 5 AND LOWER(label) LIKE '%a%'"),
        (true, "n >= 5 OR LOWER(label) LIKE '%a%'"),
    ] {
        both.any = any;
        let sql = table_query(&d, &table, &both, &[], &key, 300, 0);
        let got = ids(rows(&mut s, &sql.text, &sql.params).await);
        let want = ids(rows(
            &mut s,
            &format!("SELECT * FROM filtered WHERE {hand} ORDER BY id"),
            &[],
        )
        .await);
        assert_eq!(got, want, "{name}: {hand}");
    }

    // A raw condition filters as the same hand-written WHERE, and
    // the count agrees; it takes the place of the rows above.
    for raw in [
        "n >= 5 AND label <> 'Cherry'",
        "id IN (SELECT id FROM filtered WHERE price > 10)",
        "label LIKE '%;%' OR id = 6 -- a comment to the end",
        "(n IS NULL) OR (price IS NULL)",
    ] {
        let checked = RawWhere::new(&d, &table, raw)
            .unwrap_or_else(|e| panic!("{name}: {raw} refused: {e:?}"))
            .unwrap();
        let filters = Filters {
            raw: Some(checked),
            ..both.clone()
        };
        let sql = table_query(&d, &table, &filters, &[], &key, 300, 0);
        let got = ids(rows(&mut s, &sql.text, &sql.params).await);
        let want = ids(rows(
            &mut s,
            &format!("SELECT * FROM filtered WHERE {raw}\n ORDER BY id"),
            &[],
        )
        .await);
        assert_eq!(got, want, "{name}: raw {raw}");
        assert!(!want.is_empty(), "{name}: {raw} matches nothing");
        let count = count_query(&d, &table, &filters);
        let n = rows(&mut s, &count.text, &count.params).await;
        assert_eq!(
            n[0][0].as_text(),
            Some(want.len().to_string().as_str()),
            "{name}: count under {raw}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_operator_matches_a_hand_written_where() {
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            let setup = [
                "CREATE TYPE mood AS ENUM ('ok', 'sad')",
                "CREATE TABLE filtered (id INT PRIMARY KEY, n INT, price NUMERIC(10,2), \
                 label VARCHAR(20), flag BOOLEAN, day DATE, doc JSON, tag UUID, mood mood)",
                ROWS,
                "UPDATE filtered SET tag = ('00000000-0000-0000-0000-00000000000' || id)::uuid, \
                 mood = CASE WHEN id = 3 THEN NULL WHEN id % 2 = 1 THEN 'ok' ELSE 'sad' END::mood \
                 WHERE id <> 4",
            ];
            let t = TableRef::in_schema("public", "filtered");
            check(&format!("postgres {v}"), db, &setup, t).await;
        }
    }
    let mysql = [
        ("mysql 8.0", rt_testutil::mysql("8.0")),
        ("mysql 8.4", rt_testutil::mysql("8.4")),
        ("mariadb 11.4", rt_testutil::mariadb("11.4")),
    ];
    for (name, db) in mysql {
        let Some(db) = db else { continue };
        let setup = [
            "CREATE TABLE filtered (id INT PRIMARY KEY, n INT, price DECIMAL(10,2), \
             label VARCHAR(20), flag BOOLEAN, day DATE, doc JSON, mood ENUM('ok', 'sad'))",
            ROWS,
            "UPDATE filtered SET mood = CASE WHEN id = 3 THEN NULL WHEN id % 2 = 1 THEN 'ok' ELSE 'sad' END",
        ];
        let t = TableRef {
            database: Some(db.name().to_string()),
            schema: None,
            name: "filtered".into(),
        };
        check(name, db, &setup, t).await;
    }
    let setup = [
        "CREATE TABLE filtered (id INTEGER PRIMARY KEY, n INTEGER, price NUMERIC, \
         label TEXT, flag BOOLEAN, day DATE, doc JSON)",
        ROWS,
    ];
    let t = TableRef {
        database: Some("main".into()),
        schema: None,
        name: "filtered".into(),
    };
    check("sqlite", rt_testutil::sqlite(), &setup, t).await;
    let setup = [
        "CREATE TYPE mood AS ENUM ('ok', 'sad')",
        "CREATE TABLE filtered (id INT PRIMARY KEY, n INT, price DECIMAL(10,2), \
         label VARCHAR, flag BOOLEAN, day DATE, doc JSON, tag UUID, mood mood)",
        ROWS,
        "UPDATE filtered SET tag = ('00000000-0000-0000-0000-00000000000' || id)::UUID, \
         mood = CASE WHEN id = 3 THEN NULL WHEN id % 2 = 1 THEN 'ok' ELSE 'sad' END \
         WHERE id <> 4",
    ];
    check(
        "duckdb",
        rt_testutil::duckdb(),
        &setup,
        TableRef::in_schema("main", "filtered"),
    )
    .await;
}
