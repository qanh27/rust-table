//! M4-06: `Job::Import` on every engine. A CSV's rows go in with bound
//! values (empty is NULL, `""` an empty string; unmapped columns take
//! their default); a bad row at the end rolls everything back in one
//! transaction, is left out when skipping, and leaves the committed batches
//! in batch mode; Confirm writes shows the INSERT and a reject sends
//! nothing; Read only refuses before reading; a cancel rolls back.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;

use common::real::on_server_with;
use common::{names, until_end};
use rt_core::{CatalogData, CatalogRequest, Column, DbError, SafeMode, TableRef};
use rt_service::formats::CsvOptions;
use rt_service::import::Plan;
use rt_service::{EventKind, EventRx, Job, JobId, SessionId, SessionService};
use rt_testutil::TestDb;

type Server = fn() -> Option<TestDb>;

const SERVERS: [(&str, Server); 6] = [
    ("pg14", || rt_testutil::pg(14)),
    ("pg17", || rt_testutil::pg(17)),
    ("mysql80", || rt_testutil::mysql("8.0")),
    ("mysql84", || rt_testutil::mysql("8.4")),
    ("mariadb114", || rt_testutil::mariadb("11.4")),
    ("sqlite", || Some(rt_testutil::sqlite())),
];

const TABLE: &str = "CREATE TABLE rt_imp (id INT PRIMARY KEY, name VARCHAR(50), \
                     note VARCHAR(50), extra VARCHAR(10) DEFAULT 'dflt')";

/// A byte-order mark, CRLF, a quoted line break, NULL and an empty string,
/// columns in another order than the table's.
const GOOD: &[u8] = b"\xEF\xBB\xBFNote,ID,name\r\n,1,plain\r\n\"a,b\",2,\"\"\r\n\
                      \"two\nlines\",3,\"say \"\"hi\"\"\"\r\nx,4,Zo\xC3\xAB\r\n";

fn file(name: &str, text: &[u8]) -> PathBuf {
    let path = std::env::temp_dir().join(format!("rt-import-{}-{name}.csv", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path
}

/// `rows` rows "i,n{i}" after a header, the `dup`th repeating row 1's key.
fn numbered(rows: u64, dup: Option<u64>) -> Vec<u8> {
    let mut text = String::from("id,name\n");
    for i in 1..=rows {
        let id = if Some(i) == dup { 1 } else { i };
        text.push_str(&format!("{id},n{i}\n"));
    }
    text.into_bytes()
}

async fn columns(service: &SessionService, events: &EventRx, s: SessionId) -> Vec<Column> {
    let job = service.submit(s, Job::Catalog(CatalogRequest::Table(table())));
    let kinds = until_end(events, job).await;
    kinds
        .into_iter()
        .find_map(|k| match k {
            EventKind::Catalog(CatalogData::Table(t)) => Some(t.columns.clone()),
            _ => None,
        })
        .expect("the table's columns")
}

fn table() -> TableRef {
    TableRef {
        database: None,
        schema: None,
        name: "rt_imp".into(),
    }
}

/// `from` (file column names) into the table's columns of those names.
fn plan(all: &[Column], path: PathBuf, from: &[(&str, usize)]) -> Plan {
    let columns = from
        .iter()
        .map(|(name, _)| all.iter().find(|c| c.name == *name).unwrap().clone())
        .collect();
    Plan {
        table: table(),
        columns,
        sources: from.iter().map(|(_, i)| *i).collect(),
        path,
        csv: CsvOptions::default(),
        skip_bad: false,
        batch: None,
    }
}

/// The job's events to its end, answering a confirmation with `confirm`.
async fn run(
    service: &SessionService,
    events: &EventRx,
    job: JobId,
    confirm: bool,
) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = common::next(events).await;
        if e.job != job {
            continue;
        }
        if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
            if confirm {
                service.confirm(job);
            } else {
                service.reject(job);
            }
        }
        let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
        out.push(e.kind);
        if end {
            return out;
        }
    }
}

fn count(db: &TestDb) -> usize {
    db.column("SELECT id FROM rt_imp").unwrap().len()
}

fn ended(kinds: &[EventKind]) -> Option<&EventKind> {
    kinds.iter().find(|k| {
        matches!(
            k,
            EventKind::Imported { .. } | EventKind::ImportStopped { .. }
        )
    })
}

#[test]
fn imports_on_every_engine() {
    for (label, server) in SERVERS {
        let Some(db) = server() else { continue };
        db.exec(TABLE).unwrap();
        on_server_with(
            Some(db),
            |_| {},
            async |service, events, c, db| {
                let all = columns(service, events, c.metadata).await;
                let good = file(&format!("{label}-good"), GOOD);
                let from = [("id", 1), ("name", 2), ("note", 0)];
                let job = service.import(c.connection, plan(&all, good.clone(), &from));
                let kinds = run(service, events, job, true).await;
                assert_eq!(
                    kinds.last(),
                    Some(&EventKind::Finished),
                    "{label}: {kinds:?}"
                );
                assert!(kinds.contains(&EventKind::Counted { rows: 4 }), "{label}");
                assert_eq!(
                    ended(&kinds),
                    Some(&EventKind::Imported {
                        rows: 4,
                        skipped: 0
                    }),
                    "{label}"
                );
                let col = |sql: &str| db.column(sql).unwrap();
                let s = |v: &str| Some(v.to_string());
                assert_eq!(
                    col("SELECT name FROM rt_imp ORDER BY id"),
                    [s("plain"), s(""), s("say \"hi\""), s("Zoë")],
                    "{label}"
                );
                assert_eq!(
                    col("SELECT note FROM rt_imp ORDER BY id"),
                    [None, s("a,b"), s("two\nlines"), s("x")],
                    "{label}"
                );
                assert_eq!(
                    col("SELECT extra FROM rt_imp ORDER BY id"),
                    [s("dflt"), s("dflt"), s("dflt"), s("dflt")],
                    "{label}: unmapped columns take their default"
                );
                // The rows are internal in the log; none of the user's.
                assert!(
                    service
                        .log_since(0)
                        .iter()
                        .filter(|e| e.sql.starts_with("INSERT"))
                        .all(|e| e.internal),
                    "{label}"
                );
                std::fs::remove_file(&good).unwrap();
                db.exec("DELETE FROM rt_imp").unwrap();

                // Row 9 of 10 repeats a key: rolled back, nothing stays.
                let bad = file(&format!("{label}-bad"), &numbered(10, Some(9)));
                let from = [("id", 0), ("name", 1)];
                let job = service.import(c.connection, plan(&all, bad.clone(), &from));
                let kinds = run(service, events, job, true).await;
                assert!(
                    matches!(kinds.last(), Some(EventKind::Failed(_))),
                    "{label}: {kinds:?}"
                );
                // The header is row 1: the 9th row is the file's 10th.
                assert_eq!(
                    ended(&kinds),
                    Some(&EventKind::ImportStopped { row: 10, kept: 0 }),
                    "{label}"
                );
                assert_eq!(count(db), 0, "{label}: rolled back");

                // Skipping: the other nine go in.
                let mut p = plan(&all, bad.clone(), &from);
                p.skip_bad = true;
                let kinds = run(service, events, service.import(c.connection, p), true).await;
                assert_eq!(
                    kinds.last(),
                    Some(&EventKind::Finished),
                    "{label}: {kinds:?}"
                );
                assert_eq!(
                    ended(&kinds),
                    Some(&EventKind::Imported {
                        rows: 9,
                        skipped: 1
                    }),
                    "{label}"
                );
                assert_eq!(count(db), 9, "{label}");
                db.exec("DELETE FROM rt_imp").unwrap();

                // Batches of 3: the two before the failing one stay.
                let mut p = plan(&all, bad.clone(), &from);
                p.batch = Some(3);
                let kinds = run(service, events, service.import(c.connection, p), true).await;
                assert_eq!(
                    ended(&kinds),
                    Some(&EventKind::ImportStopped { row: 10, kept: 6 }),
                    "{label}: {kinds:?}"
                );
                assert_eq!(count(db), 6, "{label}");
                db.exec("DELETE FROM rt_imp").unwrap();
                std::fs::remove_file(&bad).unwrap();

                // A row with too many fields stops it, saying where.
                let wide = file(&format!("{label}-wide"), b"id,name\n1,a\n2,b,c\n");
                let job = service.import(c.connection, plan(&all, wide.clone(), &from));
                let kinds = run(service, events, job, true).await;
                let Some(EventKind::Failed(DbError::Other { message, .. })) = kinds.last() else {
                    panic!("{label}: {kinds:?}")
                };
                assert_eq!(message, "Row 3 has 3 fields; the first row has 2.");
                assert_eq!(count(db), 0, "{label}");
                std::fs::remove_file(&wide).unwrap();

                // A file that isn't there: nothing is asked or run.
                let gone = std::env::temp_dir().join("rt-import-no-such-file.csv");
                let job = service.import(c.connection, plan(&all, gone, &from));
                let kinds = run(service, events, job, true).await;
                assert_eq!(names(&kinds), ["Started", "Connected", "Failed"], "{label}");

                // Cancel while it runs: rolled back.
                let big = file(&format!("{label}-big"), &numbered(200_000, None));
                let job = service.import(c.connection, plan(&all, big.clone(), &from));
                let mut kinds = Vec::new();
                loop {
                    let e = common::next(events).await;
                    if e.job != job {
                        continue;
                    }
                    if matches!(e.kind, EventKind::Progress { rows } if rows > 0) {
                        service.cancel(job);
                    }
                    let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
                    kinds.push(e.kind);
                    if end {
                        break;
                    }
                }
                assert_eq!(
                    kinds.last(),
                    Some(&EventKind::Failed(DbError::Cancelled)),
                    "{label}: {kinds:?}"
                );
                assert!(
                    matches!(
                        ended(&kinds),
                        Some(EventKind::ImportStopped { kept: 0, .. })
                    ),
                    "{label}"
                );
                assert_eq!(count(db), 0, "{label}: a cancel rolls back");
                std::fs::remove_file(&big).unwrap();
            },
        );
    }
}

#[test]
fn safe_modes() {
    for (label, server) in SERVERS {
        for mode in [SafeMode::ConfirmWrites, SafeMode::ReadOnly] {
            let Some(db) = server() else { continue };
            db.exec(TABLE).unwrap();
            on_server_with(
                Some(db),
                |cfg| cfg.safe_mode = mode,
                async |service, events, c, db| {
                    let at = format!("{label} {mode:?}");
                    let all = columns(service, events, c.metadata).await;
                    let path = file(&format!("{label}-{mode:?}"), &numbered(3, None));
                    let from = [("id", 0), ("name", 1)];
                    let p = plan(&all, path.clone(), &from);
                    if mode == SafeMode::ReadOnly {
                        let kinds =
                            run(service, events, service.import(c.connection, p), true).await;
                        assert_eq!(names(&kinds), ["Started", "Connected", "Failed"], "{at}");
                        assert!(
                            matches!(kinds.last(), Some(EventKind::Failed(DbError::ReadOnly(_)))),
                            "{at}"
                        );
                    } else {
                        // Asked with the INSERT, after the count; a reject
                        // sends nothing.
                        let job = service.import(c.connection, p.clone());
                        let kinds = run(service, events, job, false).await;
                        assert_eq!(
                            names(&kinds),
                            [
                                "Started",
                                "Connected",
                                "Counted",
                                "ConfirmRequired",
                                "Failed"
                            ],
                            "{at}"
                        );
                        let Some(EventKind::ConfirmRequired { statements, .. }) = kinds.get(3)
                        else {
                            panic!()
                        };
                        assert_eq!(statements.len(), 1);
                        assert!(statements[0].starts_with("INSERT INTO"), "{statements:?}");
                        assert!(statements[0].contains("rt_imp"), "{statements:?}");
                        assert_eq!(count(db), 0, "{at}");
                        let kinds =
                            run(service, events, service.import(c.connection, p), true).await;
                        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{at}");
                        assert_eq!(count(db), 3, "{at}");
                    }
                    assert!(
                        mode != SafeMode::ReadOnly || count(db) == 0,
                        "{at}: read only inserted"
                    );
                    std::fs::remove_file(&path).unwrap();
                },
            );
        }
    }
}

/// Review 2026-12-08: closing the connection stops its import, here while
/// it waits for its confirmation; nothing is inserted. And the one-job
/// session an import runs on doesn't keep it from asking (`safe_modes`).
#[test]
fn closing_the_connection_stops_its_import() {
    for (label, server) in SERVERS {
        let Some(db) = server() else { continue };
        db.exec(TABLE).unwrap();
        on_server_with(
            Some(db),
            |cfg| cfg.safe_mode = SafeMode::ConfirmWrites,
            async |service, events, c, db| {
                let all = columns(service, events, c.metadata).await;
                let path = file(&format!("{label}-closed"), &numbered(3, None));
                let job = service.import(
                    c.connection,
                    plan(&all, path.clone(), &[("id", 0), ("name", 1)]),
                );
                let mut kinds = Vec::new();
                loop {
                    let e = common::next(events).await;
                    if e.job != job {
                        continue;
                    }
                    let asked = matches!(e.kind, EventKind::ConfirmRequired { .. });
                    kinds.push(e.kind);
                    if asked {
                        break;
                    }
                }
                service.close_connection(c.connection);
                kinds.extend(until_end(events, job).await);
                assert_eq!(
                    kinds
                        .iter()
                        .rev()
                        .find(|k| matches!(k, EventKind::Failed(_))),
                    Some(&EventKind::Failed(DbError::Cancelled)),
                    "{label}: {kinds:?}"
                );
                assert_eq!(count(db), 0, "{label}");
                std::fs::remove_file(&path).unwrap();
            },
        );
    }
}

/// Review 2026-12-08: the import's COMMIT loses the connection: whether
/// the rows were saved isn't known, and the job says so (not "stopped,
/// nothing kept").
#[test]
fn a_connection_lost_at_the_import_commit_is_unknown() {
    common::with_service(async |service, events, _| {
        let c = service.connect(common::config());
        common::until_end(events, c.job).await;
        let text_col = |name: &str| Column {
            name: name.into(),
            ty: rt_core::ColumnType {
                engine_name: "text".into(),
                category: rt_core::TypeCategory::Text,
            },
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        };
        let path = file("lost-commit", b"a\n1\n2\n");
        let plan = Plan {
            table: TableRef::new("lost_at_commit"),
            columns: vec![text_col("a")],
            sources: vec![0],
            path: path.clone(),
            csv: CsvOptions::default(),
            skip_bad: false,
            batch: None,
        };
        let kinds = run(service, events, service.import(c.connection, plan), true).await;
        assert!(
            kinds
                .iter()
                .any(|k| matches!(k, EventKind::ImportStopped { kept: 0, .. })),
            "{kinds:?}"
        );
        assert_eq!(
            kinds.last(),
            Some(&EventKind::Failed(DbError::CommitUnknown)),
            "{kinds:?}"
        );
        std::fs::remove_file(&path).unwrap();
    });
}

/// Rows imported with their own ids leave the table ready for the next
/// row without one (2026-12-09): Postgres moves the sequence (serial or
/// identity) past them, MySQL and SQLite keep up by themselves. A sequence
/// already further on stays there.
#[test]
fn imported_ids_leave_room_for_the_next_row() {
    for (label, server) in SERVERS {
        let Some(db) = server() else { continue };
        let ddl = match label {
            "pg14" => "CREATE TABLE rt_imp (id serial PRIMARY KEY, name TEXT)",
            "pg17" => {
                "CREATE TABLE rt_imp (id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT)"
            }
            "sqlite" => "CREATE TABLE rt_imp (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT)",
            _ => "CREATE TABLE rt_imp (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(20))",
        };
        db.exec(ddl).unwrap();
        on_server_with(
            Some(db),
            |_| {},
            async |service, events, c, db| {
                let all = columns(service, events, c.metadata).await;
                let max = || db.column("SELECT max(id) FROM rt_imp").unwrap()[0].clone();
                let import = async |name: &str, text: &[u8]| {
                    let path = file(&format!("{label}-{name}"), text);
                    let job = service.import(
                        c.connection,
                        plan(&all, path.clone(), &[("id", 0), ("name", 1)]),
                    );
                    let kinds = run(service, events, job, true).await;
                    let _ = std::fs::remove_file(path);
                    assert_eq!(
                        kinds.last(),
                        Some(&EventKind::Finished),
                        "{label}: {kinds:?}"
                    );
                };
                import("ids", b"id,name\n1,a\n2,b\n3,c\n").await;
                db.exec("INSERT INTO rt_imp (name) VALUES ('next')")
                    .unwrap();
                assert_eq!(max().as_deref(), Some("4"), "{label}");
                if label.starts_with("pg") {
                    db.exec("SELECT setval(pg_get_serial_sequence('rt_imp', 'id'), 200)")
                        .unwrap();
                    import("behind", b"id,name\n50,x\n").await;
                    db.exec("INSERT INTO rt_imp (name) VALUES ('after')")
                        .unwrap();
                    assert_eq!(max().as_deref(), Some("201"), "{label}: never moved back");
                }
            },
        );
    }
}

/// Confirm writes shows every statement the import runs: on Postgres, the
/// sequence's catch-up after the INSERT (2026-12-09).
#[test]
fn the_confirmation_shows_the_sequence_catch_up() {
    let Some(db) = rt_testutil::pg(17) else {
        return;
    };
    db.exec("CREATE TABLE rt_imp (id serial PRIMARY KEY, name TEXT)")
        .unwrap();
    on_server_with(
        Some(db),
        |cfg| cfg.safe_mode = SafeMode::ConfirmWrites,
        async |service, events, c, db| {
            let all = columns(service, events, c.metadata).await;
            let path = file("pg-confirm", b"id,name\n7,a\n");
            let job = service.import(
                c.connection,
                plan(&all, path.clone(), &[("id", 0), ("name", 1)]),
            );
            let kinds = run(service, events, job, false).await;
            let _ = std::fs::remove_file(path);
            let statements = kinds
                .iter()
                .find_map(|k| match k {
                    EventKind::ConfirmRequired { statements, .. } => Some(statements.clone()),
                    _ => None,
                })
                .unwrap();
            assert_eq!(statements.len(), 2, "{statements:?}");
            assert!(statements[0].starts_with("INSERT INTO"), "{statements:?}");
            assert!(statements[1].contains("setval"), "{statements:?}");
            assert_eq!(count(db), 0);
        },
    );
}
