//! M2-11: the safety gate in the service, against fake sessions. Each
//! statement row of the decision table (03-architecture, Safety gate) runs
//! under each safe mode; what reached the (fake) driver is checked, so a
//! refused or unanswered write is known never to have been sent.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{on_server_with, value};
use common::{Fakes, names, next, until_end, with_service};
use rt_core::{DbError, Product, SafeMode};
use rt_service::{EventKind, EventRx, Job, JobId, SessionId, SessionService};

fn query(sql: &str) -> Job {
    Job::Query {
        sql: sql.into(),
        params: vec![],
    }
}

async fn session(service: &SessionService, events: &EventRx, mode: SafeMode) -> SessionId {
    let mut cfg = common::config();
    cfg.safe_mode = mode;
    let c = service.connect(cfg);
    assert_eq!(
        until_end(events, c.job).await.last(),
        Some(&EventKind::Finished)
    );
    c.metadata
}

fn sent(fakes: &Fakes) -> Vec<String> {
    std::mem::take(&mut *fakes.log.lock().unwrap())
}

/// Events of `job` until it ends or asks to confirm.
async fn until_asked(events: &EventRx, job: JobId) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        let stop = matches!(
            e.kind,
            EventKind::Finished | EventKind::Failed(_) | EventKind::ConfirmRequired { .. }
        );
        out.push(e.kind);
        if stop {
            return out;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Sent as it is.
    Run,
    /// Sent inside START TRANSACTION READ ONLY … ROLLBACK.
    RunReadOnly,
    /// Asked first; sent once confirmed.
    Confirm,
    /// Never sent: `ReadOnly`.
    Refuse,
}

#[test]
fn each_statement_row_under_each_mode() {
    use Outcome::*;
    // (statement, Off, Confirm writes, Read-only); the fake answers the
    // read (`SELECT rows 2`) and the write (`UPDATE 3`), and fails the rest
    // after they reach it, which is all these need.
    let rows = [
        ("SELECT rows 2", [Run, Run, RunReadOnly]),
        ("UPDATE 3", [Run, Confirm, Refuse]),
        ("CREATE TABLE t (a int)", [Run, Confirm, Refuse]),
        ("frobnicate", [Run, Confirm, Refuse]),
        ("SAVEPOINT a", [Run, Run, Run]),
        ("EXPLAIN SELECT 1", [Run, Run, RunReadOnly]),
        ("EXPLAIN ANALYZE DELETE FROM t", [Confirm, Confirm, Refuse]),
    ];
    with_service(async |service, events, fakes| {
        for (i, mode) in [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly]
            .into_iter()
            .enumerate()
        {
            let s = session(service, events, mode).await;
            sent(fakes);
            for (sql, want) in rows {
                let want = want[i];
                let job = service.submit(s, query(sql));
                let mut kinds = until_asked(events, job).await;
                let asked = matches!(kinds.last(), Some(EventKind::ConfirmRequired { .. }));
                if asked {
                    assert_eq!(
                        kinds.last(),
                        Some(&EventKind::ConfirmRequired {
                            statements: vec![sql.to_string()],
                            typed: None,
                        })
                    );
                    assert!(sent(fakes).is_empty(), "{sql}: sent before the answer");
                    service.confirm(job);
                    kinds.extend(until_end(events, job).await);
                }
                let log = sent(fakes);
                let got = match log.as_slice() {
                    [] => Refuse,
                    [one] if one == sql => {
                        if asked {
                            Confirm
                        } else {
                            Run
                        }
                    }
                    [begin, one, end]
                        if begin == "START TRANSACTION READ ONLY"
                            && one == sql
                            && end == "ROLLBACK" =>
                    {
                        RunReadOnly
                    }
                    other => panic!("{mode:?} {sql}: sent {other:?}"),
                };
                assert_eq!(got, want, "{mode:?} {sql}: {:?}", names(&kinds));
                if got == Refuse {
                    assert!(
                        matches!(kinds.last(), Some(EventKind::Failed(DbError::ReadOnly(_)))),
                        "{kinds:?}"
                    );
                }
            }
        }
    });
}

#[test]
fn no_or_a_cancel_sends_nothing() {
    with_service(async |service, events, fakes| {
        let s = session(service, events, SafeMode::ConfirmWrites).await;
        sent(fakes);
        for cancel in [false, true] {
            let job = service.submit(s, query("UPDATE 3"));
            let kinds = until_asked(events, job).await;
            assert!(matches!(
                kinds.last(),
                Some(EventKind::ConfirmRequired { .. })
            ));
            if cancel {
                service.cancel(job);
            } else {
                service.reject(job);
            }
            assert_eq!(
                until_end(events, job).await,
                [EventKind::Failed(DbError::Cancelled)]
            );
            // A late yes changes nothing.
            service.confirm(job);
        }
        // The session goes on: the next job runs.
        let next_job = service.submit(s, query("SELECT rows 1"));
        assert_eq!(
            until_end(events, next_job).await.last(),
            Some(&EventKind::Finished)
        );
        assert_eq!(sent(fakes), ["SELECT rows 1"]);
    });
}

/// Text with several statements is gated by its strictest one, and a
/// value fetch that isn't a read never runs (review 2026-12-08).
#[test]
fn a_script_and_a_value_fetch_cannot_slip_past() {
    with_service(async |service, events, fakes| {
        let s = session(service, events, SafeMode::ConfirmWrites).await;
        sent(fakes);
        let job = service.submit(s, query("BEGIN; DELETE FROM t; COMMIT"));
        let kinds = until_asked(events, job).await;
        assert!(
            matches!(kinds.last(), Some(EventKind::ConfirmRequired { .. })),
            "{kinds:?}"
        );
        service.reject(job);
        until_end(events, job).await;
        let job = service.submit(
            s,
            Job::FetchValue {
                sql: "DELETE FROM t".into(),
                params: vec![],
            },
        );
        assert!(
            matches!(
                until_end(events, job).await.last(),
                Some(EventKind::Failed(DbError::Other { .. }))
            ),
            "refused"
        );
        assert!(sent(fakes).is_empty(), "nothing reached the driver");
    });
}

#[test]
fn a_read_in_the_users_transaction_is_not_wrapped() {
    with_service(async |service, events, fakes| {
        let s = session(service, events, SafeMode::ReadOnly).await;
        sent(fakes);
        for sql in ["BEGIN", "SELECT rows 1", "ROLLBACK", "SELECT rows 1"] {
            let job = service.submit(s, query(sql));
            assert_eq!(
                until_end(events, job).await.last(),
                Some(&EventKind::Finished),
                "{sql}"
            );
        }
        assert_eq!(
            sent(fakes),
            [
                "BEGIN",
                "SELECT rows 1",
                "ROLLBACK",
                "START TRANSACTION READ ONLY",
                "SELECT rows 1",
                "ROLLBACK"
            ]
        );
    });
}

#[test]
fn sqlite_reads_have_no_transaction_to_wrap_them() {
    // SQLite opens the file read-only instead (rt-driver).
    with_service(async |service, events, fakes| {
        *fakes.product.lock().unwrap() = Some(Product::Sqlite);
        let s = session(service, events, SafeMode::ReadOnly).await;
        sent(fakes);
        let job = service.submit(s, query("SELECT rows 1"));
        assert_eq!(
            until_end(events, job).await.last(),
            Some(&EventKind::Finished)
        );
        assert_eq!(sent(fakes), ["SELECT rows 1"]);
    });
}

#[test]
fn the_wrapper_is_internal_in_the_log() {
    with_service(async |service, events, _| {
        let s = session(service, events, SafeMode::ReadOnly).await;
        let seen = service.log_since(0).last().map_or(0, |e| e.seq);
        let job = service.submit(s, query("SELECT rows 1"));
        until_end(events, job).await;
        let entries = service.log_since(seen);
        let flags: Vec<(&str, bool)> = entries
            .iter()
            .map(|e| (e.sql.as_str(), e.internal))
            .collect();
        assert_eq!(
            flags,
            [
                ("START TRANSACTION READ ONLY", true),
                ("SELECT rows 1", false),
                ("ROLLBACK", true)
            ]
        );
    });
}

/// On real servers, a read under Read-only runs in a read-only transaction:
/// the server itself says so (MySQL's `@@transaction_read_only` is the
/// session default, so the current transaction is read from
/// performance_schema).
#[test]
fn the_server_sees_a_read_only_transaction() {
    type Server = (
        fn() -> Option<rt_testutil::TestDb>,
        &'static str,
        &'static str,
    );
    let servers: [Server; 2] = [
        (|| rt_testutil::pg(17), "SHOW transaction_read_only", "on"),
        (
            || rt_testutil::mysql("8.4"),
            "SELECT CONCAT(t.ACCESS_MODE, ' ', t.STATE) \
             FROM performance_schema.events_transactions_current t \
             JOIN performance_schema.threads h ON h.THREAD_ID = t.THREAD_ID \
             WHERE h.PROCESSLIST_ID = connection_id()",
            "READ ONLY ACTIVE",
        ),
    ];
    for (db, sql, read_only) in servers {
        for mode in [SafeMode::Off, SafeMode::ReadOnly] {
            on_server_with(
                db(),
                |cfg| cfg.safe_mode = mode,
                async |service, events, c, _| {
                    let job = service.submit(c.metadata, common::real::query(sql));
                    let got = value(events, job).await;
                    let inside = got.as_deref() == Some(read_only);
                    assert_eq!(inside, mode == SafeMode::ReadOnly, "{mode:?}: {got:?}");
                },
            );
        }
    }
}

/// One of each job that can write: a revision, the editor's write, schema
/// change, unknown statement and EXPLAIN ANALYZE of a write, truncate and
/// drop.
fn write_paths() -> Vec<(&'static str, Job)> {
    use rt_core::{ChangeSet, Column, ColumnType, TableKind, TableRef, TypeCategory, Value};
    use rt_service::Destroy;
    let table = TableRef {
        database: None,
        schema: None,
        name: "t".into(),
    };
    let id = Column {
        name: "id".into(),
        ty: ColumnType {
            engine_name: "int4".into(),
            category: TypeCategory::Numeric,
        },
        nullable: false,
        default: None,
        identity: None,
        generated: false,
        comment: None,
        enum_labels: vec![],
    };
    let mut changes = ChangeSet::new(vec![0]);
    changes.delete(&[Value::text("1")]).unwrap();
    let destroy = |op| Job::Destroy {
        table: table.clone(),
        kind: TableKind::Table,
        op,
    };
    vec![
        (
            "revision",
            Job::Commit {
                table: table.clone(),
                columns: vec![id],
                changes,
                only_if_unchanged: true,
            },
        ),
        ("write", query("UPDATE 3")),
        ("ddl", query("CREATE TABLE t (a int)")),
        ("unknown", query("frobnicate")),
        ("explain analyze", query("EXPLAIN ANALYZE DELETE FROM t")),
        ("truncate", destroy(Destroy::Truncate)),
        ("drop", destroy(Destroy::Drop)),
    ]
}

/// M3-14: every path that can write, under each safe mode and environment.
/// Under Read only none reaches the driver; otherwise each asks first and
/// sends nothing before the answer, or nothing at all when the answer is
/// no; only the editor's own statements run unasked, and only with safe
/// mode Off.
#[test]
fn every_write_path_goes_through_the_gate() {
    use rt_core::EnvTag;
    with_service(async |service, events, fakes| {
        for env in [EnvTag::Local, EnvTag::Production] {
            for mode in [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly] {
                let mut cfg = common::config();
                cfg.safe_mode = mode;
                cfg.env = env;
                let c = service.connect(cfg);
                until_end(events, c.job).await;
                let s = c.metadata;
                for answer in [false, true] {
                    for (name, job) in write_paths() {
                        let editor = matches!(job, Job::Query { .. });
                        let destroy = matches!(job, Job::Destroy { .. });
                        sent(fakes);
                        let id = service.submit(s, job);
                        let kinds = until_asked(events, id).await;
                        let at = format!("{env:?} {mode:?} {name}");
                        if mode == SafeMode::ReadOnly {
                            assert!(
                                matches!(
                                    kinds.last(),
                                    Some(EventKind::Failed(DbError::ReadOnly(_)))
                                ),
                                "{at}: {kinds:?}"
                            );
                            assert!(sent(fakes).is_empty(), "{at}: sent under Read only");
                            continue;
                        }
                        if mode == SafeMode::Off && editor && name != "explain analyze" {
                            assert!(
                                !kinds
                                    .iter()
                                    .any(|k| matches!(k, EventKind::ConfirmRequired { .. })),
                                "{at}: asked with safe mode Off"
                            );
                            continue;
                        }
                        let Some(EventKind::ConfirmRequired { statements, typed }) = kinds.last()
                        else {
                            panic!("{at}: not asked: {kinds:?}");
                        };
                        assert!(!statements.is_empty(), "{at}");
                        // Truncate and drop on production take the name.
                        let named =
                            destroy && env == EnvTag::Production && mode == SafeMode::ConfirmWrites;
                        assert_eq!(typed.as_deref(), named.then_some("t"), "{at}");
                        if destroy {
                            let sql = &statements[0];
                            let want = if name == "truncate" {
                                "TRUNCATE TABLE \"t\""
                            } else {
                                "DROP TABLE \"t\""
                            };
                            assert_eq!(sql, want, "{at}");
                        }
                        assert!(sent(fakes).is_empty(), "{at}: sent before the answer");
                        if answer {
                            service.confirm(id);
                            until_end(events, id).await;
                            let log = sent(fakes);
                            assert!(!log.is_empty(), "{at}: nothing sent once confirmed");
                            if !destroy && editor {
                                assert_eq!(log, statements.clone(), "{at}");
                            }
                            if destroy {
                                assert_eq!(log, statements.clone(), "{at}");
                            }
                        } else {
                            service.reject(id);
                            assert_eq!(
                                until_end(events, id).await,
                                [EventKind::Failed(DbError::Cancelled)],
                                "{at}"
                            );
                            assert!(sent(fakes).is_empty(), "{at}: sent after no");
                        }
                    }
                }
            }
        }
    });
}

/// M3-14: truncate and drop on each engine. No sends nothing; yes empties
/// or drops, and a drop reads the catalog afresh; Read only refuses.
#[test]
fn truncate_and_drop_on_each_engine() {
    use common::real::ok;
    use rt_core::{TableKind, TableRef};
    use rt_service::Destroy;
    let servers = [
        rt_testutil::pg(14),
        rt_testutil::pg(17),
        rt_testutil::mysql("8.0"),
        rt_testutil::mysql("8.4"),
        rt_testutil::mariadb("11.4"),
        {
            // The app opens a SQLite file; it doesn't make one.
            let db = rt_testutil::sqlite();
            db.exec("CREATE TABLE rt_seed (x INT)").unwrap();
            Some(db)
        },
    ];
    for db in servers {
        on_server_with(
            db,
            |_| {},
            async |service, events, c, db| {
                let s = c.metadata;
                ok(
                    service,
                    events,
                    s,
                    "CREATE TABLE rt_destroy (id INT PRIMARY KEY)",
                )
                .await;
                ok(
                    service,
                    events,
                    s,
                    "INSERT INTO rt_destroy (id) VALUES (1), (2)",
                )
                .await;
                ok(
                    service,
                    events,
                    s,
                    "CREATE VIEW rt_destroy_v AS SELECT id FROM rt_destroy",
                )
                .await;
                let count = async || {
                    let job = service.submit(s, query("SELECT COUNT(*) FROM rt_destroy"));
                    value(events, job).await
                };
                let job = |name: &str, kind, op| Job::Destroy {
                    table: TableRef {
                        database: None,
                        schema: None,
                        name: name.into(),
                    },
                    kind,
                    op,
                };
                // Read only, on a second connection: refused.
                let (mut cfg, _) = db.config().unwrap();
                cfg.safe_mode = SafeMode::ReadOnly;
                let ro = service.connect(cfg);
                until_end(events, ro.job).await;
                for op in [Destroy::Truncate, Destroy::Drop] {
                    let id = service.submit(ro.metadata, job("rt_destroy", TableKind::Table, op));
                    let kinds = until_end(events, id).await;
                    assert!(
                        matches!(kinds.last(), Some(EventKind::Failed(DbError::ReadOnly(_)))),
                        "{op:?}: {kinds:?}"
                    );
                }
                assert_eq!(count().await.as_deref(), Some("2"));
                // No: nothing happens.
                let id = service.submit(s, job("rt_destroy", TableKind::Table, Destroy::Truncate));
                assert!(matches!(
                    until_asked(events, id).await.last(),
                    Some(EventKind::ConfirmRequired { .. })
                ));
                service.reject(id);
                until_end(events, id).await;
                assert_eq!(count().await.as_deref(), Some("2"), "after no");
                // Yes, but the server refuses (a foreign key points at it;
                // SQLite doesn't enforce them by default): it fails, and
                // every row is still there (review 2026-12-08).
                // Table-level: MySQL before 9.0 ignores a column's REFERENCES.
                let fk = "CREATE TABLE rt_destroy_c (id INT PRIMARY KEY, p INT, \
                          FOREIGN KEY (p) REFERENCES rt_destroy (id))";
                ok(service, events, s, fk).await;
                let id = service.submit(s, job("rt_destroy", TableKind::Table, Destroy::Truncate));
                until_asked(events, id).await;
                service.confirm(id);
                let kinds = until_end(events, id).await;
                let sqlite = db.config().unwrap().0.engine == rt_core::Engine::Sqlite;
                if !sqlite {
                    assert!(
                        matches!(kinds.last(), Some(EventKind::Failed(_))),
                        "{kinds:?}"
                    );
                    assert_eq!(
                        count().await.as_deref(),
                        Some("2"),
                        "after a refused truncate"
                    );
                }
                ok(service, events, s, "DROP TABLE rt_destroy_c").await;
                if sqlite {
                    ok(
                        service,
                        events,
                        s,
                        "INSERT INTO rt_destroy (id) VALUES (1), (2)",
                    )
                    .await;
                }
                // Yes: emptied.
                let id = service.submit(s, job("rt_destroy", TableKind::Table, Destroy::Truncate));
                until_asked(events, id).await;
                service.confirm(id);
                let kinds = until_end(events, id).await;
                assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
                assert_eq!(count().await.as_deref(), Some("0"), "after truncate");
                // Drop the view, then the table: each is gone, and the catalog
                // is read afresh.
                for (name, kind) in [
                    ("rt_destroy_v", TableKind::View),
                    ("rt_destroy", TableKind::Table),
                ] {
                    let id = service.submit(s, job(name, kind, Destroy::Drop));
                    until_asked(events, id).await;
                    service.confirm(id);
                    let kinds = until_end(events, id).await;
                    assert_eq!(
                        kinds.last(),
                        Some(&EventKind::Finished),
                        "{name}: {kinds:?}"
                    );
                    assert!(
                        kinds.contains(&EventKind::SchemaChanged),
                        "{name}: {kinds:?}"
                    );
                    let sql = format!("SELECT * FROM {name}");
                    let kinds = until_end(events, service.submit(s, query(&sql))).await;
                    assert!(
                        matches!(kinds.last(), Some(EventKind::Failed(_))),
                        "{name} still there: {kinds:?}"
                    );
                }
            },
        );
    }
}

/// Closing a tab or connection while a write waits for its confirmation
/// (review 2026-12-08): the asking job is cancelled (no one is left to
/// answer, and it held the session), and a write queued behind it never
/// asks. Nothing is sent.
#[test]
fn a_closed_session_asks_no_more() {
    for close_connection in [false, true] {
        with_service(async |service, events, fakes| {
            let mut cfg = common::config();
            cfg.safe_mode = SafeMode::ConfirmWrites;
            let c = service.connect(cfg);
            assert_eq!(
                until_end(events, c.job).await.last(),
                Some(&EventKind::Finished)
            );
            let s = service.open_session(c.connection);
            sent(fakes);
            let asking = service.submit(s, query("UPDATE 1"));
            let asked = until_asked(events, asking).await;
            assert!(
                matches!(asked.last(), Some(EventKind::ConfirmRequired { .. })),
                "{asked:?}"
            );
            let queued = service.submit(s, query("DELETE 1"));
            if close_connection {
                service.close_connection(c.connection);
            } else {
                service.close_session(s);
            }
            // Every event of both jobs until each has ended.
            let mut seen: Vec<(JobId, EventKind)> = Vec::new();
            let ended = |seen: &[(JobId, EventKind)], j: JobId| {
                seen.iter().any(|(job, k)| {
                    *job == j && matches!(k, EventKind::Finished | EventKind::Failed(_))
                })
            };
            while !(ended(&seen, asking) && ended(&seen, queued)) {
                let e = next(events).await;
                if e.job == asking || e.job == queued {
                    seen.push((e.job, e.kind));
                }
            }
            let last = |j: JobId| {
                seen.iter()
                    .rev()
                    .find(|(job, _)| *job == j)
                    .map(|(_, k)| k.clone())
            };
            assert_eq!(
                last(asking),
                Some(EventKind::Failed(DbError::Cancelled)),
                "{seen:?}"
            );
            assert!(
                !seen.iter().any(
                    |(job, k)| *job == queued && matches!(k, EventKind::ConfirmRequired { .. })
                ),
                "the queued write asked after the close: {seen:?}"
            );
            assert!(
                matches!(last(queued), Some(EventKind::Failed(_))),
                "{seen:?}"
            );
            let sent = sent(fakes);
            assert!(
                !sent
                    .iter()
                    .any(|s| s.contains("UPDATE") || s.contains("DELETE")),
                "{sent:?}"
            );
        });
    }
}

/// Review 2026-12-08: Read only wraps a read in a read-only transaction;
/// when its ROLLBACK fails, the session is closed (the server ends the
/// transaction) and the next job opens a new one.
#[test]
fn a_failed_read_only_rollback_closes_the_session() {
    with_service(async |service, events, fakes| {
        let mut cfg = common::config();
        cfg.safe_mode = SafeMode::ReadOnly;
        let c = service.connect(cfg);
        until_end(events, c.job).await;
        let opened = fakes
            .sessions_opened
            .load(std::sync::atomic::Ordering::SeqCst);
        let kinds = until_end(
            events,
            service.submit(c.metadata, query("SELECT rollback_fails")),
        )
        .await;
        assert!(
            kinds
                .iter()
                .any(|k| matches!(k, EventKind::Disconnected { .. })),
            "{kinds:?}"
        );
        assert!(
            matches!(kinds.last(), Some(EventKind::Failed(_))),
            "{kinds:?}"
        );
        let kinds = until_end(events, service.submit(c.metadata, query("SELECT rows 1"))).await;
        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
        assert_eq!(
            fakes
                .sessions_opened
                .load(std::sync::atomic::Ordering::SeqCst),
            opened + 1,
            "a new session"
        );
    });
}

/// Review 2026-12-08: a panic outside the job's own task (here, in the
/// gate) fails that job and closes the session; the worker lives on, and
/// the next job opens a new session.
#[test]
fn a_panic_outside_the_task_spares_the_worker() {
    with_service(async |service, events, _| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let job = service.submit(c.metadata, query(rt_service::test_hooks::PANIC_IN_GATE));
        let kinds = until_end(events, job).await;
        assert!(
            kinds
                .iter()
                .any(|k| matches!(k, EventKind::Disconnected { .. })),
            "{kinds:?}"
        );
        assert!(
            matches!(kinds.last(), Some(EventKind::Failed(DbError::Other { .. }))),
            "{kinds:?}"
        );
        let kinds = until_end(events, service.submit(c.metadata, query("SELECT rows 1"))).await;
        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
    });
}

/// Review 2026-12-08 (test gap): EXPLAIN ANALYZE of a write on real
/// servers. It runs the write, so it is asked about even with safe mode
/// Off, refused under Read only, and a no leaves the row; on Postgres a
/// yes really deletes it.
#[test]
fn explain_analyze_of_a_write_on_real_servers() {
    type Server = fn() -> Option<rt_testutil::TestDb>;
    let servers: [(Server, bool); 3] = [
        (|| rt_testutil::pg(14), true),
        (|| rt_testutil::pg(17), true),
        (|| rt_testutil::mysql("8.4"), false),
    ];
    for (server, runs) in servers {
        for mode in [SafeMode::Off, SafeMode::ReadOnly] {
            let Some(db) = server() else { continue };
            db.exec("CREATE TABLE rt_ea (id INT PRIMARY KEY)").unwrap();
            db.exec("INSERT INTO rt_ea VALUES (1)").unwrap();
            on_server_with(
                Some(db),
                |cfg| cfg.safe_mode = mode,
                async |service, events, c, _| {
                    let s = c.metadata;
                    let count = async || {
                        let job = service.submit(s, query("SELECT COUNT(*) FROM rt_ea"));
                        value(events, job).await
                    };
                    for yes in [false, true] {
                        let job = service.submit(s, query("EXPLAIN ANALYZE DELETE FROM rt_ea"));
                        let kinds = until_asked(events, job).await;
                        if mode == SafeMode::ReadOnly {
                            assert!(
                                matches!(
                                    kinds.last(),
                                    Some(EventKind::Failed(DbError::ReadOnly(_)))
                                ),
                                "{kinds:?}"
                            );
                            assert_eq!(count().await.as_deref(), Some("1"));
                            break;
                        }
                        assert!(
                            matches!(kinds.last(), Some(EventKind::ConfirmRequired { .. })),
                            "asked with safe mode Off: {kinds:?}"
                        );
                        if yes {
                            service.confirm(job);
                        } else {
                            service.reject(job);
                        }
                        until_end(events, job).await;
                        let want = if yes && runs { "0" } else { "1" };
                        if yes && !runs {
                            // MySQL may refuse EXPLAIN ANALYZE of a DELETE;
                            // whatever it did, nothing is claimed here.
                            continue;
                        }
                        assert_eq!(count().await.as_deref(), Some(want), "yes: {yes}");
                    }
                },
            );
        }
    }
}
