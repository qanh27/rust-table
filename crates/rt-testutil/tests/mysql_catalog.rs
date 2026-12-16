//! On MySQL 8.0, 8.4 and MariaDB 11.4: `rt_sql`'s MySQL catalog
//! queries run through the real driver session and parse into the schema
//! model. MySQL 8.0 and 8.4 share one snapshot per fixture; MariaDB has its
//! own (JSON is `longtext`, defaults are spelled as SQL). Reviewed against
//! `SHOW CREATE TABLE` / `SHOW INDEX`.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use catalog_common::{catalog_text, relations_text, schema_text};
use rt_testutil::TestDb;

fn servers() -> Vec<(&'static str, TestDb)> {
    let mut all = Vec::new();
    for v in ["8.0", "8.4"] {
        all.extend(rt_testutil::mysql(v).map(|db| ("mysql", db)));
    }
    all.extend(rt_testutil::mariadb("11.4").map(|db| ("mariadb", db)));
    all
}

async fn check(fixture: &str, name: &str) {
    for (flavour, db) in servers() {
        db.load_fixture(fixture).unwrap();
        // The database name is random. Estimates are only stable for
        // analyzed tables: each fixture analyzes the tables it has rows in.
        let text = catalog_text(&db).await.replace(db.name(), "<db>");
        insta::assert_snapshot!(format!("{flavour}_{name}"), text);
    }
}

/// The overview's reads: keys, indexes, view sources, definitions and id
/// columns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relations() {
    for (flavour, db) in servers() {
        db.load_fixture("mysql/catalog.sql").unwrap();
        let text = relations_text(&db, db.name())
            .await
            .replace(db.name(), "<db>");
        insta::assert_snapshot!(format!("{flavour}_relations"), text);
    }
}

/// Schema diff's read: every table at once, as each alone reads, and
/// the text of every view, routine and trigger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schema_model() {
    for (flavour, db) in servers() {
        db.load_fixture("mysql/catalog.sql").unwrap();
        let text = schema_text(&db, db.name(), None)
            .await
            .replace(db.name(), "<db>");
        insta::assert_snapshot!(format!("{flavour}_schema_model"), text);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys() {
    check("mysql/keys.sql", "keys").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn types() {
    check("mysql/types.sql", "types").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_shapes() {
    check("mysql/catalog.sql", "catalog_shapes").await;
}

/// Enum labels as the cell editor's menu lists them, read back from
/// `COLUMN_TYPE` however the server spells awkward ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enum_labels_survive_awkward_text() {
    use rt_core::{CatalogData, CatalogRequest, TableRef};
    for (flavour, db) in servers() {
        db.exec(
            "CREATE TABLE odd_enum (id INT PRIMARY KEY, \
             e ENUM('it''s', 'a,b', 'c\\\\d', '', ' sp', 'naïve', ')', 't\\tb'))",
        )
        .unwrap();
        let mut s = catalog_common::session(&db).await;
        let table = TableRef {
            database: Some(db.name().to_string()),
            schema: None,
            name: "odd_enum".into(),
        };
        let CatalogData::Table(schema) =
            catalog_common::load(&mut s, &CatalogRequest::Table(table)).await
        else {
            panic!()
        };
        assert_eq!(
            schema.column("e").unwrap().enum_labels,
            ["it's", "a,b", "c\\d", "", " sp", "naïve", ")", "t\tb"],
            "{flavour}"
        );
        assert!(schema.column("id").unwrap().enum_labels.is_empty());
    }
}
