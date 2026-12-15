//! M2-02: real dumps of the fixtures split into the statements the CLIs send,
//! and each statement runs on its own on a fresh database.
//!
//! The dumps (tests/fixtures/*/dump.sql) are `keys.sql` + `types.sql` dumped by
//! `pg_dump 17.12 --no-owner --no-privileges --inserts` and `mysqldump 8.4.13
//! --routines --triggers --skip-dump-date --hex-blob` (without `--hex-blob`
//! binary columns are raw bytes and the file isn't UTF-8: the v0.2 importer
//! must read bytes). The expected counts were measured on the servers,
//! 2026-12-07: `psql -f` sent 1,055 statements (`log_statement = all`); the
//! `mysql` client's `source` sent 191 queries (`general_log`), of which 63 are
//! comment-only lines the 8.4 client sends on their own, leaving 128 statements.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rt_core::{Product, ServerInfo, Version};
use rt_sql::{Dialect, split};

fn statements(product: Product, dump: &str) -> Vec<String> {
    let path = rt_testutil::fixtures_dir().join(dump);
    let sql = std::fs::read_to_string(&path).unwrap();
    let d = Dialect::for_server(&ServerInfo {
        product,
        version: Version::new(17, 0, 0),
    });
    split(&d, &sql)
        .into_iter()
        .map(|s| sql[s.sql].to_string())
        .collect()
}

#[test]
fn pg_dump_splits_like_psql() {
    let all = statements(Product::Postgres, "postgres/dump.sql");
    assert_eq!(all.len(), 1_055);
    let Some(db) = rt_testutil::pg(17) else {
        return;
    };
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    db.exec_statements(&refs).unwrap();
    assert_eq!(
        db.column("SELECT count(*) FROM wide_pg").unwrap(),
        vec![Some("1000".into())]
    );
    assert_eq!(
        db.column("SELECT c_text FROM types_pg WHERE id = 3")
            .unwrap(),
        vec![Some("emoji 😀 rtl שלום tab\there".into())]
    );
}

#[test]
fn mysqldump_splits_like_mysql() {
    let all = statements(Product::MySql, "mysql/dump.sql");
    assert_eq!(all.len(), 128);
    let Some(db) = rt_testutil::mysql("8.4") else {
        return;
    };
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    db.exec_statements(&refs).unwrap();
    assert_eq!(
        db.column("SELECT c_text FROM types_my WHERE id = 4")
            .unwrap(),
        vec![Some("line1\nline2".into())]
    );
    assert_eq!(
        db.column(
            "SELECT count(*) FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE()"
        )
        .unwrap(),
        vec![Some("1".into())]
    );
}
