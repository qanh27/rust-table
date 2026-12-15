//! M4-01: `Job::Export` as CSV on every engine. The file holds exactly the
//! first result, quoted as Postgres's own `COPY … CSV` quotes it (checked
//! byte for byte against `psql`); it goes through the gate as the same
//! statement would; a cancel or a failure leaves no file; and a 1M-row
//! export runs in flat memory, with progress.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::real::{ok, on_server_with};
use common::{next, until_end};
use rt_core::{DbError, SafeMode};
use rt_service::formats::{CsvOptions, Format};
use rt_service::{EventKind, EventRx, JobId, SessionService};
use rt_testutil::TestDb;

const ROWS: &str = "INSERT INTO rt_exp (id, name, note) VALUES \
    (1, 'plain', NULL), (2, '', 'a,b'), (3, 'say \"hi\"', 'two\nlines'), \
    (4, 'it''s', 'cr\r'), (5, 'Zoë 🦀 東京', 'x')";

const CSV: &str = "id,name,note\n1,plain,\n2,\"\",\"a,b\"\n3,\"say \"\"hi\"\"\",\"two\nlines\"\n\
                   4,it's,\"cr\r\"\n5,Zoë 🦀 東京,x\n";

const JSON: &str = "[\n{\"id\":1,\"name\":\"plain\",\"note\":null},\n\
                    {\"id\":2,\"name\":\"\",\"note\":\"a,b\"},\n\
                    {\"id\":3,\"name\":\"say \\\"hi\\\"\",\"note\":\"two\\nlines\"},\n\
                    {\"id\":4,\"name\":\"it's\",\"note\":\"cr\\r\"},\n\
                    {\"id\":5,\"name\":\"Zoë 🦀 東京\",\"note\":\"x\"}\n]\n";

/// 40 digits before the point: through `f64` it would come out rounded.
const FORTY: &str = "1234567890123456789012345678901234567890.0000000001";

fn file(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rt-export-{}-{name}.csv", std::process::id()))
}

fn csv() -> Format {
    Format::Csv(CsvOptions::default())
}

fn sql(text: &str) -> rt_sql::Sql {
    rt_sql::Sql {
        text: text.into(),
        params: vec![],
    }
}

/// The job's events to its end; the rows its `Progress` events counted last.
async fn ended(events: &EventRx, job: JobId) -> (Vec<EventKind>, Option<u64>) {
    let kinds = until_end(events, job).await;
    let rows = kinds.iter().rev().find_map(|k| match k {
        EventKind::Progress { rows } => Some(*rows),
        _ => None,
    });
    (kinds, rows)
}

/// `COPY (SELECT …) TO STDOUT CSV HEADER` as `psql` prints it.
fn copy_csv(db: &TestDb, select: &str) -> Vec<u8> {
    let (config, secret) = db.config().unwrap();
    let rt_core::Endpoint::Tcp { host, port } = config.endpoint else {
        panic!()
    };
    let out = Command::new("psql")
        .env(
            "PGPASSWORD",
            secret.map(|s| s.expose().to_string()).unwrap_or_default(),
        )
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1"])
        .args(["-h", &host, "-p", &port.to_string()])
        .args(["-U", &config.user.unwrap_or_default()])
        .args(["-d", &config.database.unwrap_or_default()])
        .args([
            "-c",
            &format!("COPY ({select}) TO STDOUT WITH (FORMAT csv, HEADER)"),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

type Server = fn() -> Option<TestDb>;

#[test]
fn csv_on_every_engine() {
    let servers: [(&str, Server); 6] = [
        ("pg14", || rt_testutil::pg(14)),
        ("pg17", || rt_testutil::pg(17)),
        ("mysql80", || rt_testutil::mysql("8.0")),
        ("mysql84", || rt_testutil::mysql("8.4")),
        ("mariadb114", || rt_testutil::mariadb("11.4")),
        ("sqlite", || Some(rt_testutil::sqlite())),
    ];
    for (label, server) in servers {
        for mode in [SafeMode::Off, SafeMode::ReadOnly] {
            let Some(db) = server() else { continue };
            db.exec("CREATE TABLE rt_exp (id INT PRIMARY KEY, name VARCHAR(50), note VARCHAR(50))")
                .unwrap();
            on_server_with(
                Some(db),
                |cfg| cfg.safe_mode = mode,
                async |service, events, c, db| {
                    let at = format!("{label} {mode:?}");
                    // Set up on the metadata session: Read only refuses it.
                    if mode == SafeMode::Off {
                        ok(service, events, c.metadata, ROWS).await;
                    } else {
                        db.exec(ROWS).unwrap();
                    }
                    let select = "SELECT * FROM rt_exp ORDER BY id";
                    let path = file(&format!("{label}-{mode:?}"));
                    let job = service.export(c.connection, sql(select), path.clone(), csv());
                    let (kinds, rows) = ended(events, job).await;
                    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{at}: {kinds:?}");
                    assert_eq!(rows, Some(5), "{at}");
                    let written = std::fs::read(&path).unwrap();
                    std::fs::remove_file(&path).unwrap();
                    assert_eq!(String::from_utf8_lossy(&written), CSV, "{at}");
                    if label.starts_with("pg") {
                        assert_eq!(written, copy_csv(db, select), "{at}: differs from COPY");
                    }
                    // In the query log as the user's statement.
                    let logged = service.log_since(0);
                    assert!(
                        logged
                            .iter()
                            .any(|e| e.sql == select && !e.internal && e.rows == 5),
                        "{at}"
                    );
                    // JSON (M4-02): the same rows; numbers as the server wrote them.
                    let path = file(&format!("{label}-{mode:?}-json"));
                    let job = service.export(c.connection, sql(select), path.clone(), Format::Json);
                    let kinds = until_end(events, job).await;
                    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{at}: {kinds:?}");
                    let written = std::fs::read_to_string(&path).unwrap();
                    std::fs::remove_file(&path).unwrap();
                    assert_eq!(written, JSON, "{at}");
                    // SQLite has no exact decimal type to hold FORTY.
                    if label != "sqlite" {
                        let path = file(&format!("{label}-{mode:?}-forty"));
                        let forty = format!("SELECT CAST('{FORTY}' AS DECIMAL(50, 10)) AS n");
                        let job =
                            service.export(c.connection, sql(&forty), path.clone(), Format::Json);
                        let kinds = until_end(events, job).await;
                        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{at}: {kinds:?}");
                        let written = std::fs::read_to_string(&path).unwrap();
                        std::fs::remove_file(&path).unwrap();
                        let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
                        assert_eq!(parsed[0]["n"].to_string(), FORTY, "{at}: {written}");
                    }
                    // Only the first result; a write is gated as in a tab.
                    let path = file(&format!("{label}-{mode:?}-delete"));
                    let delete = "DELETE FROM rt_exp WHERE id = 1";
                    let job = service.export(c.connection, sql(delete), path.clone(), csv());
                    let kinds = until_end(events, job).await;
                    match mode {
                        SafeMode::ReadOnly => {
                            let Some(EventKind::Failed(DbError::ReadOnly(why))) = kinds.last()
                            else {
                                panic!("{at}: {kinds:?}");
                            };
                            // The gate's refusal, not the server's (M3-15).
                            assert!(
                                why.starts_with("this connection is read-only"),
                                "{at}: {why}"
                            );
                            assert!(!path.exists(), "{at}: refused, yet a file");
                        }
                        _ => {
                            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{at}");
                            assert_eq!(std::fs::read(&path).unwrap(), b"", "{at}");
                            std::fs::remove_file(&path).unwrap();
                        }
                    }
                    // A failed statement leaves no file.
                    let path = file(&format!("{label}-{mode:?}-missing"));
                    let job = service.export(
                        c.connection,
                        sql("SELECT * FROM rt_missing"),
                        path.clone(),
                        csv(),
                    );
                    let kinds = until_end(events, job).await;
                    assert!(matches!(kinds.last(), Some(EventKind::Failed(_))), "{at}");
                    assert!(!path.exists(), "{at}");
                },
            );
        }
    }
}

/// The process's resident memory, in KiB.
fn rss() -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

const MILLION: &str = "SELECT g, md5(g::text), repeat('x', 100) FROM generate_series(1, 1000000) g";

/// Runs the export, sampling memory at each `Progress`; the end and the
/// peak growth in KiB. `cancel_at`: cancels once this many rows are out.
async fn big(
    service: &SessionService,
    events: &EventRx,
    job: JobId,
    cancel_at: Option<u64>,
) -> (EventKind, u64) {
    let base = rss();
    let mut peak = base;
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        match e.kind {
            EventKind::Progress { rows } => {
                peak = peak.max(rss());
                if cancel_at.is_some_and(|at| rows >= at) {
                    service.cancel(job);
                }
            }
            k @ (EventKind::Finished | EventKind::Failed(_)) => return (k, peak - base),
            _ => {}
        }
    }
}

#[test]
fn a_million_rows_in_flat_memory_and_cancel_leaves_no_file() {
    on_server_with(
        rt_testutil::pg(17),
        |_| {},
        async |service, events, c, _| {
            // It takes seconds: an export isn't under the query timeout.
            service.set_query_timeout(Some(std::time::Duration::from_millis(300)));
            let path = file("million");
            let job = service.export(c.connection, sql(MILLION), path.clone(), csv());
            let (end, grew) = big(service, events, job, None).await;
            assert_eq!(end, EventKind::Finished);
            let size = std::fs::metadata(&path).unwrap().len();
            let lines = std::fs::read(&path)
                .unwrap()
                .iter()
                .filter(|b| **b == b'\n')
                .count();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(lines, 1_000_001);
            // The file is ~140 MB; held in memory, the rows would be more.
            assert!(size > 130 << 20, "{size}");
            // Measured: ~1.4 MiB here, ~45 MiB with the file buffered whole
            // (macOS compresses idle pages, so less than the file's size).
            assert!(grew < 16 << 10, "memory grew {grew} KiB");

            // JSON across many batches is still one array (M4-02).
            let path = file("many-json");
            let many = sql("SELECT g FROM generate_series(1, 20000) g");
            let job = service.export(c.connection, many, path.clone(), Format::Json);
            let kinds = until_end(events, job).await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished));
            let batches = kinds
                .iter()
                .filter(|k| matches!(k, EventKind::Progress { .. }))
                .count();
            assert!(batches > 1, "{batches}");
            let parsed: Vec<serde_json::Value> =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(parsed.len(), 20_000);
            assert_eq!(parsed[19_999]["g"].to_string(), "20000");

            let path = file("cancelled");
            let job = service.export(c.connection, sql(MILLION), path.clone(), csv());
            let (end, _) = big(service, events, job, Some(10_000)).await;
            assert_eq!(end, EventKind::Failed(DbError::Cancelled));
            assert!(!path.exists());

            // Over a file already there: cancelled, the old one is left as
            // it was, and no partial file stays beside it (review 2026-12-08).
            std::fs::write(&path, "kept").unwrap();
            let job = service.export(c.connection, sql(MILLION), path.clone(), csv());
            let (end, _) = big(service, events, job, Some(10_000)).await;
            assert_eq!(end, EventKind::Failed(DbError::Cancelled));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept");
            let dir = path.parent().unwrap();
            let left: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
                .collect();
            assert!(left.is_empty(), "{left:?}");
            std::fs::remove_file(&path).unwrap();
        },
    );
}

/// Every row of `table`, values whole (`FetchValue` doesn't cut).
async fn all_rows(
    service: &SessionService,
    events: &EventRx,
    s: rt_service::SessionId,
    table: &str,
) -> Vec<Vec<rt_core::Value>> {
    let job = service.submit(
        s,
        rt_service::Job::FetchValue {
            sql: format!("SELECT * FROM {table} ORDER BY id"),
            params: vec![],
        },
    );
    let kinds = until_end(events, job).await;
    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
    kinds
        .into_iter()
        .filter_map(|k| match k {
            EventKind::Rows(r) => Some(r),
            _ => None,
        })
        .flatten()
        .collect()
}

/// M4-03: a table exported as INSERTs, with its CREATE TABLE, and run in
/// an empty database is the same table again, generated columns included.
#[test]
fn inserts_reproduce_the_table_on_every_engine() {
    let servers: [(&str, &str, &str, Server); 6] = [
        ("pg14", "postgres/types.sql", "types_pg", || {
            rt_testutil::pg(14)
        }),
        ("pg17", "postgres/types.sql", "types_pg", || {
            rt_testutil::pg(17)
        }),
        ("mysql80", "mysql/types.sql", "types_my", || {
            rt_testutil::mysql("8.0")
        }),
        ("mysql84", "mysql/types.sql", "types_my", || {
            rt_testutil::mysql("8.4")
        }),
        ("mariadb114", "mysql/types.sql", "types_my", || {
            rt_testutil::mariadb("11.4")
        }),
        ("sqlite", "sqlite/types.sql", "types_lite", || {
            Some(rt_testutil::sqlite())
        }),
    ];
    for (label, fixture, types, server) in servers {
        let (Some(from), Some(into)) = (server(), server()) else {
            continue;
        };
        from.load_fixture(fixture).unwrap();
        from.exec(
            "CREATE TABLE rt_gen (id INT PRIMARY KEY, a INT, \
             b INT GENERATED ALWAYS AS (a * 2) STORED); \
             INSERT INTO rt_gen (id, a) VALUES (1, 1), (2, NULL), (3, 30)",
        )
        .unwrap();
        // Ids the server makes: after the load, the next row's must be new
        // (Postgres's sequences are set past the rows, 2026-12-09).
        from.exec(if label.starts_with("pg") {
            "CREATE TABLE rt_auto (id serial PRIMARY KEY, \
             n bigint GENERATED ALWAYS AS IDENTITY UNIQUE, v int)"
        } else if label == "sqlite" {
            "CREATE TABLE rt_auto (id INTEGER PRIMARY KEY AUTOINCREMENT, v INT)"
        } else {
            "CREATE TABLE rt_auto (id INT AUTO_INCREMENT PRIMARY KEY, v INT)"
        })
        .unwrap();
        from.exec("INSERT INTO rt_auto (v) VALUES (1), (2), (3)")
            .unwrap();
        // The DDL names the enum; an empty database must have it already.
        if label.starts_with("pg") {
            into.exec("CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')")
                .unwrap();
        } else if label == "sqlite" {
            into.exec("CREATE TABLE rt_seed (x INT)").unwrap();
        }
        let mut files = Vec::new();
        on_server_with(
            Some(from),
            |_| {},
            async |service, events, c, _| {
                for table in [types, "rt_gen", "rt_auto"] {
                    let path = file(&format!("{label}-{table}-sql"));
                    let format = Format::Insert(rt_service::formats::InsertOptions {
                        table: rt_core::TableRef {
                            database: None,
                            schema: None,
                            name: table.into(),
                        },
                        batch: 2,
                        create_table: true,
                    });
                    let select = format!("SELECT * FROM {table} ORDER BY id");
                    let job = service.export(c.connection, sql(&select), path.clone(), format);
                    let kinds = until_end(events, job).await;
                    assert_eq!(
                        kinds.last(),
                        Some(&EventKind::Finished),
                        "{label}: {kinds:?}"
                    );
                    let text = std::fs::read_to_string(&path).unwrap();
                    std::fs::remove_file(&path).unwrap();
                    let rows = all_rows(service, events, c.metadata, table).await;
                    let inserts = text.matches("INSERT INTO").count();
                    assert_eq!(inserts, rows.len().div_ceil(2), "{label}: {text}");
                    // The generated column is left out of every INSERT.
                    let generated = text
                        .lines()
                        .filter(|l| table == "rt_gen" && l.starts_with("INSERT"))
                        .any(|l| l.contains("\"b\"") || l.contains("`b`"));
                    assert!(!generated, "{label}: {text}");
                    files.push((table, text, rows));
                }
            },
        );
        on_server_with(
            Some(into),
            |_| {},
            async |service, events, c, into| {
                for (table, text, rows) in &files {
                    into.exec(text)
                        .unwrap_or_else(|e| panic!("{label} {table}: {e:#}\n{text}"));
                    let again = all_rows(service, events, c.metadata, table).await;
                    assert_eq!(&again, rows, "{label} {table}");
                }
                into.exec("INSERT INTO rt_auto (v) VALUES (4)")
                    .unwrap_or_else(|e| panic!("{label}: a new row after the load: {e:#}"));
                let auto = all_rows(service, events, c.metadata, "rt_auto").await;
                assert_eq!(auto.len(), 4, "{label}: {auto:?}");
            },
        );
    }
}
