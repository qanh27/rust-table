//! Against real servers: `rt-sql` literals read back exactly (whatever the
//! session's escaping settings), quoted names create exactly those names, and
//! `type_category` covers every column type in each `types.sql` as the catalog
//! spells it. Servers come from dev/test-env.sh; unset ones are skipped.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use rt_core::{Product, ServerInfo, TableRef, TypeCategory, Version};
use rt_sql::{Dialect, quote_ident, quote_literal, quote_table};
use rt_testutil::TestDb;

fn dialect(product: Product, version: Version) -> Dialect {
    Dialect::for_server(&ServerInfo { product, version }).unwrap()
}

const AWKWARD: &[&str] = &[
    "plain",
    "",
    "it's",
    "''",
    "a\\b",
    "\\",
    "\\'",
    "ends with \\",
    "a\\'b''c\\\\d",
    "line1\nline2\r\n\ttab",
    "emoji 😀 rtl שלום 東京 naïve",
    "%_ like wildcards",
    "$$ dollar $tag$",
    "E'not an escape'",
    "-- not a comment",
    "/* not a comment */",
    "Robert'); DROP TABLE students;--",
    "\\x00ff",
];

fn literal_round_trip(db: &TestDb, d: &Dialect, setups: &[&str], extra: &[&str]) {
    for setup in setups {
        for text in AWKWARD.iter().chain(extra) {
            let sql = format!("SELECT {}", quote_literal(d, text));
            let got = db.column_with_setup(setup, &sql).unwrap();
            assert_eq!(
                got,
                vec![Some(text.to_string())],
                "{:?} with setup {setup:?}: {sql}",
                d.server.product
            );
        }
    }
}

/// ⌘⌥E's statement for a read and for writes gives the plan as one
/// text column naming the table, and runs nothing: the row is unchanged.
/// (SQLite's four-column plan is covered by the app's run flow.)
fn explain_plans(db: &TestDb, d: &Dialect) {
    db.exec("CREATE TABLE rt_planned (id INT PRIMARY KEY, n INT)")
        .unwrap();
    db.exec("INSERT INTO rt_planned VALUES (1, 5)").unwrap();
    for sql in [
        "SELECT id FROM rt_planned WHERE n = 5",
        "UPDATE rt_planned SET n = 6 WHERE id = 1",
        "DELETE FROM rt_planned WHERE id = 1",
    ] {
        let explain = rt_sql::classify::explain_statement(d, sql);
        let plan: Vec<String> = db
            .column(&explain)
            .unwrap()
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
        let text = plan.join("\n");
        assert!(text.contains("rt_planned"), "{explain}: {text}");
        // The Explain tab draws it as steps, one of them on the table.
        let steps = parsed(&plan, &explain);
        assert!(!steps.analyzed, "{explain}");
        // Analyze, where the engine has it: reads only, each step timed.
        if let Some(analyze) = rt_sql::classify::analyze_statement(d, sql) {
            let plan: Vec<String> = db
                .column(&analyze)
                .unwrap()
                .into_iter()
                .map(Option::unwrap_or_default)
                .collect();
            let steps = parsed(&plan, &analyze);
            assert!(steps.analyzed, "{analyze}");
            assert!(steps.steps.iter().any(|s| s.time_ms.is_some()), "{analyze}");
        }
    }
    assert_eq!(
        db.column("SELECT n FROM rt_planned").unwrap(),
        vec![Some("5".to_string())],
        "{:?}: nothing ran",
        d.server.product
    );
}

/// The plan in one text column, read as the Explain tab reads it.
fn parsed(column: &[String], sql: &str) -> rt_core::Plan {
    let rows: Vec<Vec<rt_core::Value>> = column
        .iter()
        .map(|t| vec![rt_core::Value::text(t)])
        .collect();
    let plan = rt_sql::plan::parse(&["plan".to_string()], &rows)
        .unwrap_or_else(|| panic!("{sql}: not read:\n{}", column.join("\n")));
    assert!(
        plan.steps.iter().any(|s| {
            [&s.table, &s.alias]
                .into_iter()
                .flatten()
                .any(|t| t == "rt_planned")
                || s.operation.contains("rt_planned")
        }),
        "{sql}: {plan:#?}"
    );
    plan
}

/// Create a table with every awkward name and read the names back from the catalog.
fn identifier_round_trip(db: &TestDb, d: &Dialect, table: &TableRef, catalog: &str) {
    let columns = [
        "select",
        "Mixed Case",
        "quo\"te",
        "quo`te",
        "naïve ünïcode",
        "with space",
        "a.b",
    ];
    let defs: Vec<String> = columns
        .iter()
        .map(|c| format!("{} int", quote_ident(d, c)))
        .collect();
    db.exec(&format!(
        "CREATE TABLE {} ({})",
        quote_table(d, table),
        defs.join(", ")
    ))
    .unwrap();
    let got: Vec<String> = db.column(catalog).unwrap().into_iter().flatten().collect();
    assert_eq!(got, columns, "{:?}", d.server.product);
}

fn categories(db: &TestDb, d: &Dialect, catalog: &str, expected: &[(&str, TypeCategory)]) {
    let got: BTreeMap<String, (String, TypeCategory)> = db
        .column(catalog)
        .unwrap()
        .into_iter()
        .flatten()
        .map(|row| {
            let (name, ty) = row.split_once('=').unwrap();
            (name.to_string(), (ty.to_string(), d.type_category(ty)))
        })
        .collect();
    let expected: BTreeMap<String, TypeCategory> =
        expected.iter().map(|(n, c)| (n.to_string(), *c)).collect();
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>(),
        "every column of the fixture is listed"
    );
    let wrong: Vec<String> = got
        .iter()
        .filter(|(name, (_, cat))| expected[*name] != *cat)
        .map(|(name, (ty, cat))| format!("{name}: {ty} -> {cat:?}, expected {:?}", expected[name]))
        .collect();
    assert!(
        wrong.is_empty(),
        "{:?}:\n{}",
        d.server.product,
        wrong.join("\n")
    );
}

use TypeCategory::*;

const PG_TYPES: &[(&str, TypeCategory)] = &[
    ("id", Numeric),
    ("label", Text),
    ("c_smallint", Numeric),
    ("c_int", Numeric),
    ("c_bigint", Numeric),
    ("c_numeric", Numeric),
    ("c_real", Numeric),
    ("c_double", Numeric),
    ("c_money", Numeric),
    ("c_text", Text),
    ("c_varchar", Text),
    ("c_char", Text),
    ("c_bytea", Binary),
    ("c_bool", Bool),
    ("c_date", DateTime),
    ("c_time", DateTime),
    ("c_timetz", DateTime),
    ("c_ts", DateTime),
    ("c_tstz", DateTime),
    ("c_interval", Other),
    ("c_uuid", Uuid),
    ("c_json", Json),
    ("c_jsonb", Json),
    ("c_int_arr", Array),
    ("c_text_2d", Array),
    // An enum's name is the user's; the catalog marks it Enum from pg_type.typtype.
    ("c_enum", Other),
    ("c_int4range", Other),
    ("c_tstzrange", Other),
    ("c_inet", Other),
    ("c_cidr", Other),
    ("c_macaddr", Other),
    ("c_point", Geometry),
    ("c_bit", Other),
    ("c_varbit", Other),
    ("c_xml", Text),
    ("c_oid", Numeric),
];

fn postgres(version: u32) {
    let Some(db) = rt_testutil::pg(version) else {
        return;
    };
    let d = dialect(Product::Postgres, Version::new(version, 0, 0));
    literal_round_trip(
        &db,
        &d,
        &[
            "",
            "SET standard_conforming_strings = off",
            "SET standard_conforming_strings = on",
        ],
        &[],
    );
    db.exec("CREATE SCHEMA \"other schema\"").unwrap();
    identifier_round_trip(
        &db,
        &d,
        &TableRef::in_schema("other schema", "order"),
        "SELECT attname FROM pg_attribute WHERE attrelid = '\"other schema\".\"order\"'::regclass AND attnum > 0 ORDER BY attnum",
    );
    db.load_fixture("postgres/types.sql").unwrap();
    categories(
        &db,
        &d,
        "SELECT attname || '=' || format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'types_pg'::regclass AND attnum > 0 AND NOT attisdropped",
        PG_TYPES,
    );
    explain_plans(&db, &d);
}

#[test]
fn postgres_14() {
    postgres(14);
}

#[test]
fn postgres_17() {
    postgres(17);
}

fn my_types(json: TypeCategory) -> Vec<(&'static str, TypeCategory)> {
    vec![
        ("id", Numeric),
        ("label", Text),
        ("c_tinyint", Numeric),
        ("c_utinyint", Numeric),
        ("c_smallint", Numeric),
        ("c_mediumint", Numeric),
        ("c_int", Numeric),
        ("c_bigint", Numeric),
        ("c_ubigint", Numeric),
        ("c_decimal", Numeric),
        ("c_float", Numeric),
        ("c_double", Numeric),
        ("c_bit", Other),
        ("c_bool", Bool),
        ("c_char", Text),
        ("c_varchar", Text),
        ("c_text", Text),
        ("c_binary", Binary),
        ("c_blob", Binary),
        ("c_enum", Enum),
        ("c_set", Other),
        ("c_date", DateTime),
        ("c_time", DateTime),
        ("c_datetime", DateTime),
        ("c_timestamp", DateTime),
        ("c_year", Numeric),
        ("c_json", json),
    ]
}

fn mysql(db: Option<TestDb>, product: Product, version: Version, json: TypeCategory) {
    let Some(db) = db else { return };
    let d = dialect(product, version);
    literal_round_trip(
        &db,
        &d,
        &[
            "",
            "SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'",
            "SET SESSION sql_mode = 'ANSI_QUOTES'",
        ],
        &["nul \0 inside"],
    );
    identifier_round_trip(
        &db,
        &d,
        &TableRef::new("order"),
        "SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'order' ORDER BY ORDINAL_POSITION",
    );
    db.load_fixture("mysql/types.sql").unwrap();
    categories(
        &db,
        &d,
        "SELECT CONCAT(COLUMN_NAME, '=', COLUMN_TYPE) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'types_my'",
        &my_types(json),
    );
    explain_plans(&db, &d);
}

#[test]
fn mysql_80() {
    mysql(
        rt_testutil::mysql("8.0"),
        Product::MySql,
        Version::new(8, 0, 40),
        Json,
    );
}

#[test]
fn mysql_84() {
    mysql(
        rt_testutil::mysql("8.4"),
        Product::MySql,
        Version::new(8, 4, 13),
        Json,
    );
}

#[test]
fn mariadb_114() {
    // MariaDB's JSON is LONGTEXT with a json_valid check: Text by name; the
    // catalog marks it Json from the check.
    mysql(
        rt_testutil::mariadb("11.4"),
        Product::MariaDb,
        Version::new(11, 4, 14),
        Text,
    );
}

#[test]
fn sqlite() {
    let db = rt_testutil::sqlite();
    let d = dialect(Product::Sqlite, Version::new(3, 54, 1));
    literal_round_trip(&db, &d, &[""], &[]);
    let attached = TableRef {
        database: Some("main".into()),
        schema: None,
        name: "order".into(),
    };
    identifier_round_trip(
        &db,
        &d,
        &attached,
        "SELECT name FROM pragma_table_info('order')",
    );
    db.load_fixture("sqlite/types.sql").unwrap();
    categories(
        &db,
        &d,
        "SELECT name || '=' || type FROM pragma_table_info('types_lite')",
        &[
            ("id", Numeric),
            ("label", Text),
            ("c_int", Numeric),
            ("c_real", Numeric),
            ("c_text", Text),
            ("c_blob", Binary),
            ("c_numeric", Numeric),
            ("c_bool", Bool),
            ("c_date", DateTime),
            ("c_datetime", DateTime),
            ("c_json", Json),
            ("c_any", Other),
            ("c_untyped", Other),
        ],
    );
}
