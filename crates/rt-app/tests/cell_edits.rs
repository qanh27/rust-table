//! Each editor category stages a value its engine stores as meant.
//! The edits go through the editor's rules (`rt_app::model::grid::cell_edit`), the tab's
//! `ChangeSet` and the one `change_set_sql`, guarded by the loaded values,
//! on Postgres, MySQL, MariaDB and SQLite.

#![allow(clippy::unwrap_used)]

use rt_app::model::grid::cell_edit::{Editor, Kind, editor, read_file, typed};
use rt_core::{ChangeSet, TableRef, Value};
use rt_driver::ExecOutcome;
use rt_sql::Dialect;
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

#[path = "../../rt-testutil/tests/common/mod.rs"]
mod common;

fn t(s: &str) -> Value {
    Value::text(s)
}

/// The value the menu stages for `label`.
fn pick(e: Option<Editor>, label: &str) -> Value {
    match e {
        Some(Editor::Menu(choices)) => {
            choices
                .into_iter()
                .find(|c| c.label == label)
                .unwrap()
                .value
        }
        other => panic!("{other:?}"),
    }
}

/// What the server stores for the date, JSON and file edits on row 2:
/// (x's bytes as the engine sends them, d, j).
type Later = (Value, &'static str, &'static str);

/// (id, t text, n number, b bool, e enum or text, x binary, d date and
/// time, j JSON): edits t, n, b and e on row 1 and x, d and j on row 2 as
/// the editor stages them, commits, and checks what was stored. Row 1's
/// `x` holds bytes, so the guard compares a binary value too (as Postgres
/// loads it, `\x…` text).
async fn check(
    name: &str,
    db: TestDb,
    create: &[&str],
    table: TableRef,
    stored: [&str; 4],
    later: Later,
) {
    db.exec(&create.join(";\n")).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = Dialect::for_server(s.server()).unwrap();
    let schema = common::table_schema(&mut s, &d, &table).await;
    let select = "SELECT id, t, n, b, e, x, d, j FROM ce ORDER BY id";
    let loaded = common::rows(&mut s, select, &[]).await;
    let col = |i: usize| &schema.columns[i];

    let mut c = ChangeSet::new(vec![0]);
    // Row 1: every category changed.
    let row = &loaded[0];
    for (i, text) in [(1, "two\nlines 'q'"), (2, " -12.25 ")] {
        let Some(Editor::Typed(kind)) = editor(Some(&d), col(i), &row[i], &row[i]) else {
            panic!("{name}: column {i} is typed");
        };
        let v = typed(kind, &row[i], text).unwrap().unwrap();
        c.edit(row, i, v).unwrap();
    }
    c.edit(
        row,
        3,
        pick(editor(Some(&d), col(3), &row[3], &row[3]), "false"),
    )
    .unwrap();
    let e = match editor(Some(&d), col(4), &row[4], &row[4]) {
        Some(Editor::Menu(_)) => pick(editor(Some(&d), col(4), &row[4], &row[4]), "happy"),
        // SQLite has no enum: a typed text column.
        Some(Editor::Typed(Kind::Plain)) => typed(Kind::Plain, &row[4], "happy").unwrap().unwrap(),
        other => panic!("{name}: {other:?}"),
    };
    c.edit(row, 4, e).unwrap();
    // Row 2: picking what's there, or leaving the text as it opened,
    // stages nothing; Set NULL does.
    let row = &loaded[1];
    c.edit(
        row,
        3,
        pick(editor(Some(&d), col(3), &row[3], &row[3]), "true"),
    )
    .unwrap();
    assert_eq!(typed(Kind::Plain, &row[1], "same"), Ok(None), "{name}");
    assert_eq!(
        typed(Kind::Number, &row[2], ""),
        Ok(None),
        "{name}: NULL stays"
    );
    assert_eq!(c.updates().count(), 1, "{name}: nothing staged on row 2");
    c.edit(
        row,
        3,
        pick(editor(Some(&d), col(3), &row[3], &row[3]), "Set NULL"),
    )
    .unwrap();
    assert_eq!(c.updates().count(), 2, "{name}");
    // A date, JSON and a file's bytes, on row 2.
    for (i, text) in [(6, " 2026-12-10 09:00:00 "), (7, "{\"b\": [1, 2]}")] {
        let Some(Editor::Typed(kind)) = editor(Some(&d), col(i), &row[i], &row[i]) else {
            panic!("{name}: column {i} is typed");
        };
        c.edit(row, i, typed(kind, &row[i], text).unwrap().unwrap())
            .unwrap();
    }
    assert!(
        matches!(
            editor(Some(&d), col(5), &row[5], &row[5]),
            Some(Editor::Binary { .. })
        ),
        "{name}"
    );
    let file = std::env::temp_dir().join(format!(
        "rt-cell-edits-{}-{}",
        std::process::id(),
        name.replace(' ', "-")
    ));
    std::fs::write(&file, [0xde, 0x00, 0xff]).unwrap();
    c.edit(row, 5, read_file(&file).unwrap()).unwrap();
    std::fs::remove_file(&file).unwrap();

    let statements = rt_sql::write::change_set_sql(&d, &table, &schema.columns, &c, true).unwrap();
    let (r, _) = collect(&mut s, rt_sql::session::begin_transaction(), &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    for st in &statements {
        let (r, _) = collect(&mut s, &st.sql.text, &st.sql.params).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{name}: {}", st.sql.text);
    }
    let (r, _) = collect(&mut s, rt_sql::session::end_transaction(true), &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));

    let after = common::rows(&mut s, select, &[]).await;
    assert_eq!(after[0][5], loaded[0][5], "{name}: the bytes are as loaded");
    assert_eq!(
        after[0][1..5],
        stored.map(t),
        "{name}: what the server stored"
    );
    assert_eq!(after[1][3], Value::Null, "{name}");
    assert_eq!(after[1][..3], loaded[1][..3], "{name}");
    assert_eq!(after[1][4], loaded[1][4], "{name}");
    assert_eq!(
        after[1][5..],
        [later.0, t(later.1), t(later.2)],
        "{name}: the date, JSON and file edits as stored"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_category_stages_what_its_engine_stores() {
    let rows = |x: &str| {
        format!(
            "INSERT INTO ce VALUES (1, 'one', 3.5, TRUE, 'sad', {x}, NULL, NULL), \
             (2, 'same', NULL, TRUE, 'ok', NULL, NULL, NULL)"
        )
    };
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            check(
                &format!("postgres {v}"),
                db,
                &[
                    "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
                    "CREATE TABLE ce (id INT PRIMARY KEY, t TEXT, n NUMERIC(10,2), b BOOLEAN, e mood, \
                     x BYTEA, d TIMESTAMP, j JSON)",
                    &rows("'\\xde00ad'"),
                ],
                TableRef::in_schema("public", "ce"),
                ["two\nlines 'q'", "-12.25", "f", "happy"],
                (t("\\xde00ff"), "2026-12-10 09:00:00", "{\"b\": [1, 2]}"),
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
            name: "ce".into(),
        };
        check(
            name,
            db,
            &[
                "CREATE TABLE ce (id INT PRIMARY KEY, t TEXT, n DECIMAL(10,2), b BOOLEAN, \
                 e ENUM('sad', 'ok', 'happy'), x VARBINARY(8), d DATETIME, j JSON)",
                &rows("X'DE00AD'"),
            ],
            table,
            ["two\nlines 'q'", "-12.25", "0", "happy"],
            (
                Value::Bytes(vec![0xde, 0x00, 0xff].into()),
                "2026-12-10 09:00:00",
                "{\"b\": [1, 2]}",
            ),
        )
        .await;
    }
    let table = TableRef {
        database: Some("main".into()),
        schema: None,
        name: "ce".into(),
    };
    check(
        "sqlite",
        rt_testutil::sqlite(),
        &[
            "CREATE TABLE ce (id INTEGER PRIMARY KEY, t TEXT, n NUMERIC, b BOOLEAN, e TEXT, x BLOB, \
             d DATETIME, j JSON)",
            &rows("X'DE00AD'"),
        ],
        table,
        ["two\nlines 'q'", "-12.25", "0", "happy"],
        (Value::Bytes(vec![0xde, 0x00, 0xff].into()), "2026-12-10 09:00:00", "{\"b\": [1, 2]}"),
    )
    .await;
}

/// Each value as the grid shows it (`None` for NULL), so engines that send
/// numbers as numbers and those that send text compare alike.
fn shown(rows: &[Vec<Value>]) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|r| {
            r.iter()
                .map(|v| v.grid_text().map(|t| t.into_owned()))
                .collect()
        })
        .collect()
}

/// Runs `statements` in one transaction, then commits or rolls back.
async fn apply(
    name: &str,
    s: &mut Box<dyn rt_driver::Session>,
    statements: &[rt_sql::write::ChangeStatement],
    commit: bool,
) {
    let (r, _) = collect(s, rt_sql::session::begin_transaction(), &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    for st in statements {
        let (r, _) = collect(s, &st.sql.text, &st.sql.params).await;
        assert_eq!(r, Ok(ExecOutcome::Completed), "{name}: {}", st.sql.text);
    }
    let (r, _) = collect(s, rt_sql::session::end_transaction(commit), &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
}

/// (id with a default, t, n, note) with three rows. What the row
/// actions stage (Set Empty String, Set NULL, Set DEFAULT where UPDATE has
/// one, Delete Row, Insert Row, Duplicate Row without the key) commits as
/// meant; a rolled-back set leaves the rows as they were.
async fn row_actions(name: &str, db: TestDb, create: &[&str], table: TableRef) {
    db.exec(&create.join(";\n")).unwrap();
    let (cfg, secret) = db.config().unwrap();
    let mut s = rt_driver::connect(&cfg, secret.as_ref(), None)
        .await
        .unwrap();
    let d = Dialect::for_server(s.server()).unwrap();
    let schema = common::table_schema(&mut s, &d, &table).await;
    let select = "SELECT id, t, n, note FROM ra ORDER BY id";
    let loaded = common::rows(&mut s, select, &[]).await;
    // Sends `c` in one transaction, committed or rolled back.
    let sql = |c: &ChangeSet| {
        rt_sql::write::change_set_sql(&d, &table, &schema.columns, c, true).unwrap()
    };
    // Rolled back: nothing changes.
    let mut c = ChangeSet::new(vec![0]);
    c.delete(&loaded[2]).unwrap();
    c.insert();
    apply(name, &mut s, &sql(&c), false).await;
    assert_eq!(
        common::rows(&mut s, select, &[]).await,
        loaded,
        "{name}: rolled back"
    );

    let mut c = ChangeSet::new(vec![0]);
    c.edit(&loaded[0], 1, t("")).unwrap();
    c.edit(&loaded[0], 3, Value::Null).unwrap();
    let mut defaulted = ChangeSet::new(vec![0]);
    defaulted.set_default(&loaded[0], 2).unwrap();
    if d.update_default {
        c.set_default(&loaded[0], 2).unwrap();
    } else {
        assert_eq!(
            rt_sql::write::change_set_sql(&d, &table, &schema.columns, &defaulted, true)
                .map(|_| ()),
            Err(rt_sql::write::WriteError::NoUpdateDefault),
            "{name}"
        );
    }
    c.delete(&loaded[1]).unwrap();
    c.insert();
    // Duplicate Row: every value but the key.
    let copy = loaded[1]
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, v)| (i, v.clone()))
        .collect();
    c.insert_with(copy);
    apply(name, &mut s, &sql(&c), true).await;

    let o = |s: &str| Some(s.to_string());
    let n1 = if d.update_default { "7" } else { "1" };
    let mut after = shown(&common::rows(&mut s, select, &[]).await);
    // New rows take the next ids; a rolled-back insert may have used one
    // (sequences and AUTO_INCREMENT don't roll back).
    for row in after.iter_mut().skip(2) {
        let id: u32 = row[0].take().unwrap().parse().unwrap();
        assert!(id > 3, "{name}: {id}");
    }
    assert_eq!(
        after,
        vec![
            vec![o("1"), o(""), o(n1), None],
            vec![o("3"), o("c"), o("3"), o("z")],
            vec![None, o("dflt"), o("7"), None],
            vec![None, o("b"), o("2"), o("y")],
        ],
        "{name}: what the server stored"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_actions_commit_on_each_engine() {
    let rows = "INSERT INTO ra (t, n, note) VALUES ('a', 1, 'x'), ('b', 2, 'y'), ('c', 3, 'z')";
    for v in [14, 17] {
        if let Some(db) = rt_testutil::pg(v) {
            row_actions(
                &format!("postgres {v}"),
                db,
                &[
                    "CREATE TABLE ra (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, \
                     t VARCHAR(20) DEFAULT 'dflt', n INT DEFAULT 7, note VARCHAR(20))",
                    rows,
                ],
                TableRef::in_schema("public", "ra"),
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
            name: "ra".into(),
        };
        row_actions(
            name,
            db,
            &[
                "CREATE TABLE ra (id INT AUTO_INCREMENT PRIMARY KEY, t VARCHAR(20) DEFAULT 'dflt', \
                 n INT DEFAULT 7, note VARCHAR(20))",
                rows,
            ],
            table,
        )
        .await;
    }
    row_actions(
        "sqlite",
        rt_testutil::sqlite(),
        &[
            "CREATE TABLE ra (id INTEGER PRIMARY KEY, t VARCHAR(20) DEFAULT 'dflt', \
             n INT DEFAULT 7, note VARCHAR(20))",
            rows,
        ],
        TableRef {
            database: Some("main".into()),
            schema: None,
            name: "ra".into(),
        },
    )
    .await;
}
