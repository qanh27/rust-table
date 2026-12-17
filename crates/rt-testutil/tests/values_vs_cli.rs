//! Value ground truth: for every cell of each engine's `types.sql`,
//! the text the grid shows must equal what the engine's own CLI prints
//! (`psql -A -t`, `mysql --batch --raw`, `sqlite3 -batch`), except for the
//! documented exceptions in [`exception`]. The grid text per cell is
//! snapshotted for review: one snapshot per family, shared by its versions.
//!
//! The CLIs (`psql`, `mysql`, `sqlite3`) must be on PATH when the servers'
//! env vars are set; `RT_TEST_MARIADB_CLI` names another client for MariaDB
//! (`dev/test-env.sh` sets MariaDB's own, run in its container). Each cell is printed by its own `SELECT`, followed by a
//! marker line, so values with tabs and line breaks stay unambiguous.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod catalog_common;

use std::io::Write;
use std::process::{Command, Stdio};

use catalog_common::session;
use rt_core::Value;
use rt_driver::{ExecOutcome, ResultEvent};
use rt_sql::{Dialect, quote_ident};
use rt_testutil::TestDb;
use rt_testutil::session_suite::collect;

const MARKER: &str = "~~cell~~";
/// What the CLIs are told to print for NULL (psql and sqlite3 print '' by default).
const NULL: &str = "<NULL>";

#[derive(Clone, Copy, PartialEq)]
enum Cli {
    Psql,
    Mysql { mariadb: bool },
    Sqlite3,
}

/// The rows of `SELECT * FROM table ORDER BY id`, as the driver streams them.
async fn ours(db: &TestDb, table: &str) -> (Dialect, Vec<String>, Vec<Vec<Value>>) {
    let mut s = session(db).await;
    let d = Dialect::for_server(s.server()).unwrap();
    let sql = format!("SELECT * FROM {} ORDER BY id", quote_ident(&d, table));
    let (r, events) = collect(&mut s, &sql, &[]).await;
    assert_eq!(r, Ok(ExecOutcome::Completed));
    let mut names = Vec::new();
    let mut rows = Vec::new();
    for e in events {
        match e {
            ResultEvent::Columns(c) => names = c.iter().map(|c| c.name.clone()).collect(),
            ResultEvent::Rows(r) => rows.extend(r.iter().map(|row| row.to_vec())),
            _ => {}
        }
    }
    (d, names, rows)
}

/// Every cell as the CLI prints it, by row then column.
fn cli(
    cli: Cli,
    db: &TestDb,
    d: &Dialect,
    table: &str,
    names: &[String],
    ids: &[String],
) -> Vec<Vec<u8>> {
    let mut script = String::new();
    for id in ids {
        for name in names {
            script.push_str(&format!(
                "SELECT {} FROM {} WHERE id = {id};\nSELECT '{MARKER}';\n",
                quote_ident(d, name),
                quote_ident(d, table)
            ));
        }
    }
    let mut cmd = match cli {
        Cli::Sqlite3 => {
            let mut c = Command::new("sqlite3");
            c.args(["-batch", "-nullvalue", NULL, &db.name]);
            c
        }
        Cli::Psql | Cli::Mysql { .. } => {
            let (config, secret) = db.config().unwrap();
            let rt_core::Endpoint::Tcp { host, port } = config.endpoint else {
                panic!()
            };
            let user = config.user.unwrap_or_default();
            let database = config.database.unwrap_or_default();
            let password = secret.map(|s| s.expose().to_string()).unwrap_or_default();
            if cli == Cli::Psql {
                let mut c = Command::new("psql");
                c.env("PGPASSWORD", password)
                    .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"])
                    .args(["-P", &format!("null={NULL}")])
                    .args([
                        "-h",
                        &host,
                        "-p",
                        &port.to_string(),
                        "-U",
                        &user,
                        "-d",
                        &database,
                    ]);
                c
            } else {
                let program = match cli {
                    Cli::Mysql { mariadb: true } => {
                        std::env::var("RT_TEST_MARIADB_CLI").unwrap_or("mysql".into())
                    }
                    _ => "mysql".into(),
                };
                let mut c = Command::new(program);
                c.env("MYSQL_PWD", password)
                    .args(["--batch", "--raw", "--skip-column-names"])
                    .args(["--default-character-set=utf8mb4", "--protocol=TCP"])
                    .args(["-h", &host, "-P", &port.to_string(), "-u", &user, &database]);
                c
            }
        }
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the engine's CLI must be on PATH for the value test");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let marker = format!("{MARKER}\n");
    let mut cells: Vec<Vec<u8>> = Vec::new();
    let mut rest = out.stdout.as_slice();
    while let Some(at) = rest
        .windows(marker.len())
        .position(|w| w == marker.as_bytes())
    {
        let mut cell = rest[..at].to_vec();
        // Every cell ends with one line break of the CLI's own.
        assert_eq!(cell.pop(), Some(b'\n'));
        cells.push(cell);
        rest = &rest[at + marker.len()..];
    }
    assert!(rest.is_empty());
    assert_eq!(cells.len(), ids.len() * names.len());
    cells
}

/// The bytes the CLI should print for `v`, before exceptions.
fn printed(cli: Cli, v: &Value) -> Vec<u8> {
    match v {
        Value::Null if matches!(cli, Cli::Mysql { .. }) => b"NULL".to_vec(),
        Value::Null => NULL.as_bytes().to_vec(),
        Value::Text(t) => t.as_bytes().to_vec(),
        Value::Bytes(b) => b.to_vec(),
        Value::Truncated { .. } => panic!("fixture values aren't cut"),
        Value::Bson(_) | Value::Missing => panic!("SQL fixtures hold no documents"),
    }
}

/// A documented, tested difference between the grid and the CLI, or `None`
/// when the CLI's text doesn't match on any rule (a failure).
fn exception(cli: Cli, ours: &Value, theirs: &[u8]) -> Option<&'static str> {
    match (cli, ours) {
        // The grid shows binary as hex; `sqlite3` prints a BLOB's
        // raw bytes up to the first NUL.
        (Cli::Sqlite3, Value::Bytes(b)) => {
            let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
            (theirs == &b[..end]).then_some("sqlite3 prints raw bytes up to the first NUL")
        }
        // The grid shows the bundled SQLite's text; an older `sqlite3` CLI
        // prints 15 significant digits instead of 17.
        (Cli::Sqlite3, Value::Text(t)) if t.contains(['.', 'e']) => {
            let theirs = std::str::from_utf8(theirs).ok()?;
            (fifteen_digits(t)? == fifteen_digits(theirs)?)
                .then_some("sqlite3 CLI prints 15 significant digits")
        }
        _ => None,
    }
}

/// `text` (a decimal, maybe with an exponent) rounded to 15 significant
/// digits, as (digits, exponent). Compared as text: `1.79769313486232e+308`
/// is past `f64::MAX`.
fn fifteen_digits(text: &str) -> Option<(String, i32)> {
    let (mantissa, exp) = text.split_once('e').unwrap_or((text, "0"));
    let s = format!("{:.14e}", mantissa.parse::<f64>().ok()?);
    let (digits, e) = s.split_once('e')?;
    let digits = digits
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string();
    Some((digits, e.parse::<i32>().ok()? + exp.parse::<i32>().ok()?))
}

/// Compares every cell and returns the snapshot text: `row label | column | grid text`,
/// with any exception noted.
async fn check(db: &TestDb, which: Cli, table: &str) -> String {
    let (d, names, rows) = ours(db, table).await;
    assert!(!rows.is_empty());
    let ids: Vec<String> = rows
        .iter()
        .map(|r| r[0].as_text().unwrap().to_string())
        .collect();
    let theirs = cli(which, db, &d, table, &names, &ids);
    let mut out = String::new();
    let mut failures = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        let label = row[1].as_text().unwrap();
        for (c, value) in row.iter().enumerate() {
            let cli_text = &theirs[r * names.len() + c];
            let note = if printed(which, value) == *cli_text {
                None
            } else if let Some(why) = exception(which, value, cli_text) {
                Some(format!(
                    "  [cli: {:?}; {why}]",
                    String::from_utf8_lossy(cli_text)
                ))
            } else {
                failures.push(format!(
                    "{label} / {}: grid {:?}, cli {:?}",
                    names[c],
                    value.grid_text(),
                    String::from_utf8_lossy(cli_text)
                ));
                None
            };
            let shown = value
                .grid_text()
                .map_or("NULL".to_string(), |t| format!("{t:?}"));
            out.push_str(&format!(
                "{label} | {} | {shown}{}\n",
                names[c],
                note.unwrap_or_default()
            ));
        }
    }
    assert!(failures.is_empty(), "{}:\n{}", db.name, failures.join("\n"));
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres() {
    for v in [14, 17] {
        let Some(db) = rt_testutil::pg(v) else {
            continue;
        };
        db.load_fixture("postgres/types.sql").unwrap();
        insta::assert_snapshot!("postgres", check(&db, Cli::Psql, "types_pg").await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql() {
    for (name, db) in [
        ("mysql", rt_testutil::mysql("8.0")),
        ("mysql", rt_testutil::mysql("8.4")),
        ("mariadb", rt_testutil::mariadb("11.4")),
    ] {
        let Some(db) = db else {
            continue;
        };
        db.load_fixture("mysql/types.sql").unwrap();
        let cli = Cli::Mysql {
            mariadb: name == "mariadb",
        };
        insta::assert_snapshot!(name, check(&db, cli, "types_my").await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite() {
    let db = rt_testutil::sqlite();
    db.load_fixture("sqlite/types.sql").unwrap();
    insta::assert_snapshot!("sqlite", check(&db, Cli::Sqlite3, "types_lite").await);
}
