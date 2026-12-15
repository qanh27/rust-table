//! M3-05: `Job::Commit` on every engine. A revision is confirmed, runs in
//! one transaction and reads its new rows back; every failure (rejected,
//! a row changed since it was loaded, a constraint, the connection lost
//! mid-commit) leaves the table as it was, and names the statement where
//! there is one. A commit is refused while the user's own transaction is
//! open, and in Read-only mode.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{ok, on_server_with, query, value};
use common::{names, next, on_sqlite, until_end};
use rt_core::{CatalogData, CatalogRequest, ChangeSet, Column, DbError, SafeMode, TableRef, Value};
use rt_service::{ConnectionHandle, EventKind, EventRx, Job, JobId, SessionId, SessionService};
use rt_testutil::TestDb;

fn t(s: &str) -> Value {
    Value::text(s)
}

/// Row `id` as loaded: (id, name, n).
fn row(id: &str, name: &str) -> Vec<Value> {
    vec![t(id), t(name), t("7")]
}

/// How the commit's connection is killed from outside, per engine.
#[derive(Clone, Copy)]
enum Kill {
    Postgres,
    MySql,
    /// SQLite has no connection to lose.
    None,
}

struct Ctx<'a> {
    service: &'a SessionService,
    events: &'a EventRx,
    connection: ConnectionHandle,
    /// The metadata session: setup, checks, the "someone else".
    other: SessionId,
    table: TableRef,
    db: &'a TestDb,
}

impl Ctx<'_> {
    async fn reset(&self) {
        for sql in [
            "DROP TABLE IF EXISTS rt_commit",
            "CREATE TABLE rt_commit (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL, \
             n INT DEFAULT 7)",
            "INSERT INTO rt_commit (id, name) VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        ] {
            ok(self.service, self.events, self.other, sql).await;
        }
    }

    async fn columns(&self) -> Vec<Column> {
        let job = self
            .service
            .load(self.connection, CatalogRequest::Table(self.table.clone()));
        let kinds = until_end(self.events, job).await;
        kinds
            .into_iter()
            .find_map(|k| match k {
                EventKind::Catalog(CatalogData::Table(s)) => Some(s.columns.clone()),
                _ => None,
            })
            .expect("the table's structure")
    }

    async fn stored(&self) -> Vec<Vec<Value>> {
        let job = self
            .service
            .submit(self.other, query("SELECT * FROM rt_commit ORDER BY id"));
        let kinds = until_end(self.events, job).await;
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

    async fn submit(&self, s: SessionId, changes: ChangeSet) -> JobId {
        let job = Job::Commit {
            table: self.table.clone(),
            columns: self.columns().await,
            changes,
            only_if_unchanged: true,
        };
        self.service.submit(s, job)
    }
}

/// The job's events, answering its `ConfirmRequired` with `answer`.
async fn answered(
    service: &SessionService,
    events: &EventRx,
    job: JobId,
    answer: bool,
) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
            if answer {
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

fn stopped_at(kinds: &[EventKind]) -> Option<Option<usize>> {
    kinds.iter().find_map(|k| match k {
        EventKind::CommitStopped { statement } => Some(*statement),
        _ => None,
    })
}

async fn scenarios(cx: &Ctx<'_>, kill: Kill, name: &str) {
    let (service, events) = (cx.service, cx.events);
    let s = service.open_session(cx.connection);
    // Opened here, so no job below opens it (`Connected`).
    ok(service, events, s, "SELECT 1").await;
    let unchanged = vec![row("1", "a"), row("2", "b"), row("3", "c")];

    // Success: an update, a delete, an insert left to its DEFAULT.
    cx.reset().await;
    let mut c = ChangeSet::new(vec![0]);
    c.edit(&row("1", "a"), 1, t("A")).unwrap();
    c.delete(&row("2", "b")).unwrap();
    let new = c.insert();
    c.edit_new(new, 0, Some(t("4"))).unwrap();
    c.edit_new(new, 1, Some(t("d"))).unwrap();
    let job = cx.submit(s, c).await;
    let kinds = answered(service, events, job, true).await;
    assert_eq!(
        names(&kinds),
        ["Started", "ConfirmRequired", "Committed", "Finished"],
        "{name}: {kinds:?}"
    );
    let EventKind::ConfirmRequired { statements, .. } = &kinds[1] else {
        unreachable!()
    };
    assert_eq!(statements.len(), 3, "{name}: {statements:?}");
    assert_eq!(
        kinds[2],
        EventKind::Committed {
            inserted: vec![Some(row("4", "d"))]
        },
        "{name}: read back with its default"
    );
    assert_eq!(
        cx.stored().await,
        [row("1", "A"), row("3", "c"), row("4", "d")],
        "{name}"
    );
    // The query log shows the revision as the user's (M2-15), not hidden
    // with the app's own statements.
    let log = service.log_since(0);
    let mine: Vec<&str> = log
        .iter()
        .filter(|e| e.job == job)
        .map(|e| {
            assert!(!e.internal, "{name}: {} logged as the app's", e.sql);
            e.sql.as_str()
        })
        .collect();
    // BEGIN, the 3 statements (and a read-back query without RETURNING), COMMIT.
    assert!(mine.len() >= 5, "{name}: {mine:?}");
    assert_eq!(
        (mine[0], mine[mine.len() - 1]),
        ("BEGIN", "COMMIT"),
        "{name}: {mine:?}"
    );

    // Too long for VARCHAR(20): refused, not cut short (review
    // 2026-12-08; SQLite doesn't limit lengths).
    if !matches!(kill, Kill::None) {
        cx.reset().await;
        let mut c = ChangeSet::new(vec![0]);
        c.edit(&row("1", "a"), 1, t(&"x".repeat(25))).unwrap();
        let job = cx.submit(s, c).await;
        let kinds = answered(service, events, job, true).await;
        assert_eq!(stopped_at(&kinds), Some(Some(0)), "{name}: {kinds:?}");
        assert!(
            matches!(kinds.last(), Some(EventKind::Failed(_))),
            "{name}: {kinds:?}"
        );
        assert_eq!(cx.stored().await, unchanged, "{name}: too long");
    }

    // Rejected at the confirm: nothing runs.
    cx.reset().await;
    let mut c = ChangeSet::new(vec![0]);
    c.delete(&row("1", "a")).unwrap();
    let job = cx.submit(s, c).await;
    let kinds = answered(service, events, job, false).await;
    assert_eq!(
        kinds.last(),
        Some(&EventKind::Failed(DbError::Cancelled)),
        "{name}"
    );
    assert_eq!(cx.stored().await, unchanged, "{name}: rejected");

    // Someone else changed row 3 after it was loaded: the guard matches no
    // row, and the delete before it is undone.
    cx.reset().await;
    ok(
        service,
        events,
        cx.other,
        "UPDATE rt_commit SET name = 'z' WHERE id = 3",
    )
    .await;
    let mut c = ChangeSet::new(vec![0]);
    c.delete(&row("1", "a")).unwrap();
    c.edit(&row("3", "c"), 1, t("C")).unwrap();
    let job = cx.submit(s, c).await;
    let kinds = answered(service, events, job, true).await;
    assert_eq!(stopped_at(&kinds), Some(Some(1)), "{name}: {kinds:?}");
    assert_eq!(
        kinds.last(),
        Some(&EventKind::Failed(DbError::NotOneRow { affected: 0 })),
        "{name}"
    );
    assert_eq!(
        cx.stored().await,
        [row("1", "a"), row("2", "b"), row("3", "z")],
        "{name}: rolled back"
    );

    // A constraint fails the insert: the delete before it is undone.
    cx.reset().await;
    let mut c = ChangeSet::new(vec![0]);
    c.delete(&row("1", "a")).unwrap();
    let dup = c.insert();
    c.edit_new(dup, 0, Some(t("3"))).unwrap();
    c.edit_new(dup, 1, Some(t("again"))).unwrap();
    let job = cx.submit(s, c).await;
    let kinds = answered(service, events, job, true).await;
    assert_eq!(stopped_at(&kinds), Some(Some(1)), "{name}: {kinds:?}");
    assert!(
        matches!(
            kinds.last(),
            Some(EventKind::Failed(DbError::Constraint { .. }))
        ),
        "{name}: {kinds:?}"
    );
    assert_eq!(cx.stored().await, unchanged, "{name}: rolled back");
    // The session is fine afterwards, with no transaction left open.
    let kinds = until_end(events, service.submit(s, query("SELECT 1"))).await;
    assert_eq!(
        names(&kinds),
        ["Started", "ResultStarted", "Rows", "ResultDone", "Finished"],
        "{name}"
    );

    // The user's own transaction is open on the tab: refused, unasked.
    ok(service, events, s, "BEGIN").await;
    let mut c = ChangeSet::new(vec![0]);
    c.delete(&row("1", "a")).unwrap();
    let job = cx.submit(s, c).await;
    let kinds = until_end(events, job).await;
    assert!(
        !names(&kinds).contains(&"ConfirmRequired"),
        "{name}: {kinds:?}"
    );
    assert!(
        matches!(kinds.last(), Some(EventKind::Failed(DbError::Other { message, .. })) if message.contains("transaction")),
        "{name}: {kinds:?}"
    );
    ok(service, events, s, "ROLLBACK").await;
    assert_eq!(cx.stored().await, unchanged, "{name}");

    // The connection is lost mid-commit, waiting for a row lock that
    // someone else holds: the server rolls back, the table is unchanged.
    let kill_sql = match kill {
        Kill::Postgres => "SELECT pg_backend_pid()",
        Kill::MySql => "SELECT CONNECTION_ID()",
        Kill::None => return,
    };
    let id = value(events, service.submit(s, query(kill_sql)))
        .await
        .unwrap();
    ok(service, events, cx.other, "BEGIN").await;
    ok(
        service,
        events,
        cx.other,
        "SELECT * FROM rt_commit WHERE id = 3 FOR UPDATE",
    )
    .await;
    let mut c = ChangeSet::new(vec![0]);
    c.delete(&row("1", "a")).unwrap();
    c.edit(&row("3", "c"), 1, t("C")).unwrap();
    let job = cx.submit(s, c).await;
    loop {
        let e = next(events).await;
        if e.job == job && matches!(e.kind, EventKind::ConfirmRequired { .. }) {
            service.confirm(job);
            break;
        }
    }
    // Until the server shows the update waiting on the lock (no fixed
    // sleep: review 2026-12-08).
    let waiting = match kill {
        Kill::Postgres => format!(
            "SELECT COUNT(*) FROM pg_stat_activity WHERE pid = {id} AND wait_event_type = 'Lock'"
        ),
        Kill::MySql => format!(
            "SELECT COUNT(*) FROM information_schema.innodb_trx \
             WHERE trx_mysql_thread_id = {id} AND trx_state = 'LOCK WAIT'"
        ),
        Kill::None => unreachable!(),
    };
    let since = std::time::Instant::now();
    while cx.db.column(&waiting).unwrap() != [Some("1".to_string())] {
        assert!(
            since.elapsed().as_secs() < 10,
            "{name}: the update never waited"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    match kill {
        Kill::Postgres => cx.db.exec(&format!("SELECT pg_terminate_backend({id})")),
        Kill::MySql => cx.db.exec(&format!("KILL {id}")),
        Kill::None => unreachable!(),
    }
    .unwrap();
    let kinds = until_end(events, job).await;
    ok(service, events, cx.other, "ROLLBACK").await;
    assert!(names(&kinds).contains(&"Disconnected"), "{name}: {kinds:?}");
    assert_eq!(
        kinds.last(),
        Some(&EventKind::Failed(DbError::ConnectionLost)),
        "{name}"
    );
    assert_eq!(cx.stored().await, unchanged, "{name}: lost mid-commit");
    // The next job reconnects.
    let kinds = until_end(events, service.submit(s, query("SELECT 1"))).await;
    assert_eq!(
        kinds.last(),
        Some(&EventKind::Finished),
        "{name}: {kinds:?}"
    );
}

#[test]
fn on_each_engine() {
    let servers = [
        ("postgres 14", rt_testutil::pg(14), Kill::Postgres),
        ("postgres 17", rt_testutil::pg(17), Kill::Postgres),
        ("mysql 8.0", rt_testutil::mysql("8.0"), Kill::MySql),
        ("mysql 8.4", rt_testutil::mysql("8.4"), Kill::MySql),
        ("mariadb 11.4", rt_testutil::mariadb("11.4"), Kill::MySql),
    ];
    for (name, db, kill) in servers {
        on_server_with(
            db,
            |_| {},
            async |service, events, c, db| {
                let table = match kill {
                    Kill::Postgres => TableRef::in_schema("public", "rt_commit"),
                    _ => TableRef {
                        database: Some(db.name().to_string()),
                        schema: None,
                        name: "rt_commit".into(),
                    },
                };
                let cx = Ctx {
                    service,
                    events,
                    connection: c.connection,
                    other: c.metadata,
                    table,
                    db,
                };
                scenarios(&cx, kill, name).await;
            },
        );
    }
    on_sqlite(async |service, events, connection, db| {
        let cx = Ctx {
            service,
            events,
            connection,
            other: service.open_session(connection),
            table: TableRef {
                database: Some("main".into()),
                schema: None,
                name: "rt_commit".into(),
            },
            db,
        };
        scenarios(&cx, Kill::None, "sqlite").await;
    });
}

fn id_column() -> Column {
    Column {
        name: "id".into(),
        ty: rt_core::ColumnType {
            engine_name: "integer".into(),
            category: rt_core::TypeCategory::Numeric,
        },
        nullable: false,
        default: None,
        identity: None,
        generated: false,
        comment: None,
        enum_labels: Vec::new(),
    }
}

/// A revision whose ROLLBACK fails too: its transaction would stay open
/// where the user's next COMMIT could save half of it, so the session is
/// closed (the server then rolls back), and the next job opens a new one.
#[test]
fn a_failed_rollback_closes_the_session() {
    common::with_service(async |service, events, fakes| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let mut changes = ChangeSet::new(vec![0]);
        changes.delete(&[t("1")]).unwrap();
        let job = service.submit(
            c.metadata,
            Job::Commit {
                table: TableRef::new("rollback_fails"),
                columns: vec![id_column()],
                changes,
                only_if_unchanged: true,
            },
        );
        let kinds = answered(service, events, job, true).await;
        assert_eq!(
            names(&kinds),
            [
                "Started",
                "ConfirmRequired",
                "CommitStopped",
                "Disconnected",
                "Failed"
            ],
            "{kinds:?}"
        );
        assert!(kinds.contains(&EventKind::Disconnected {
            in_transaction: true
        }));
        assert!(matches!(
            kinds.last(),
            Some(EventKind::Failed(DbError::Syntax { .. }))
        ));
        let opened = fakes
            .sessions_opened
            .load(std::sync::atomic::Ordering::SeqCst);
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

/// A cancel that comes while the revision is finishing doesn't turn a
/// committed revision into a failed one (review 2026-12-08): the app would
/// keep its lines and issue them again.
#[test]
fn a_late_cancel_leaves_a_committed_revision_committed() {
    common::with_service(async |service, events, _| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let mut changes = ChangeSet::new(vec![0]);
        changes.delete(&[t("1")]).unwrap();
        let job = service.submit(
            c.metadata,
            Job::Commit {
                table: TableRef::new("slow_commit"),
                columns: vec![id_column()],
                changes,
                only_if_unchanged: true,
            },
        );
        let mut kinds = Vec::new();
        loop {
            let e = next(events).await;
            if e.job != job {
                continue;
            }
            if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
                service.confirm(job);
                std::thread::sleep(std::time::Duration::from_millis(50));
                service.cancel(job);
            }
            let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
            kinds.push(e.kind);
            if end {
                break;
            }
        }
        assert_eq!(
            names(&kinds),
            ["Started", "ConfirmRequired", "Committed", "Finished"],
            "{kinds:?}"
        );
    });
}

/// Read-only safe mode refuses a revision before anything runs.
#[test]
fn read_only_refuses_a_revision() {
    on_server_with(
        rt_testutil::pg(17),
        |cfg| cfg.safe_mode = SafeMode::ReadOnly,
        async |service, events, c, _| {
            let mut changes = ChangeSet::new(vec![0]);
            changes.delete(&[t("1")]).unwrap();
            let job = service.submit(
                c.metadata,
                Job::Commit {
                    table: TableRef::new("anything"),
                    columns: vec![id_column()],
                    changes,
                    only_if_unchanged: true,
                },
            );
            let kinds = until_end(events, job).await;
            assert!(
                matches!(kinds.last(), Some(EventKind::Failed(DbError::ReadOnly(_)))),
                "{kinds:?}"
            );
            assert!(!names(&kinds).contains(&"ConfirmRequired"));
        },
    );
}

/// Review 2026-12-08: a SQLite key column with no declared type keeps the
/// storage class written (here an integer and a text), while the app
/// loaded both as text. Editing and deleting each row hits that row; a
/// rejected revision leaves the table as it was.
#[test]
fn an_untyped_sqlite_key_finds_its_row() {
    on_sqlite(async |service, events, connection, _| {
        let s = service.open_session(connection);
        for sql in [
            "CREATE TABLE rt_loose (k PRIMARY KEY, v TEXT)",
            "INSERT INTO rt_loose VALUES (5, 'int'), ('x', 'text')",
        ] {
            ok(service, events, s, sql).await;
        }
        let table = TableRef {
            database: Some("main".into()),
            schema: None,
            name: "rt_loose".into(),
        };
        let job = service.load(connection, CatalogRequest::Table(table.clone()));
        let columns = until_end(events, job)
            .await
            .into_iter()
            .find_map(|k| match k {
                EventKind::Catalog(CatalogData::Table(t)) => Some(t.columns.clone()),
                _ => None,
            })
            .unwrap();
        let stored = async || {
            let job = service.submit(s, query("SELECT k, typeof(k), v FROM rt_loose ORDER BY v"));
            until_end(events, job)
                .await
                .into_iter()
                .filter_map(|k| match k {
                    EventKind::Rows(r) => Some(r),
                    _ => None,
                })
                .flatten()
                .collect::<Vec<_>>()
        };
        let before = stored().await;
        for answer in [false, true] {
            let mut changes = ChangeSet::new(vec![0]);
            changes.edit(&[t("5"), t("int")], 1, t("int!")).unwrap();
            changes.delete(&[t("x"), t("text")]).unwrap();
            let job = service.submit(
                s,
                Job::Commit {
                    table: table.clone(),
                    columns: columns.clone(),
                    changes,
                    only_if_unchanged: true,
                },
            );
            let kinds = answered(service, events, job, answer).await;
            if answer {
                assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
                assert_eq!(stored().await, [vec![t("5"), t("integer"), t("int!")]]);
            } else {
                assert!(
                    matches!(kinds.last(), Some(EventKind::Failed(_))),
                    "{kinds:?}"
                );
                assert_eq!(stored().await, before, "a reject changes nothing");
            }
        }
    });
}

/// Review 2026-12-08: a `char(n)` column reads back padded (Postgres), so
/// "only if unchanged" must still find the row; and a change to it made
/// meanwhile still stops the revision. Every engine.
#[test]
fn a_padded_char_column_is_unchanged() {
    let servers: [fn() -> Option<TestDb>; 6] = [
        || rt_testutil::pg(14),
        || rt_testutil::pg(17),
        || rt_testutil::mysql("8.0"),
        || rt_testutil::mysql("8.4"),
        || rt_testutil::mariadb("11.4"),
        || Some(rt_testutil::sqlite()),
    ];
    for (i, server) in servers.into_iter().enumerate() {
        let Some(db) = server() else { continue };
        let sqlite = i == 5;
        db.exec("CREATE TABLE rt_char (id INT PRIMARY KEY, code CHAR(4), v VARCHAR(10))")
            .unwrap();
        db.exec("INSERT INTO rt_char VALUES (1, 'ab', 'x'), (2, 'cd', 'y')")
            .unwrap();
        on_server_with(
            Some(db),
            |_| {},
            async |service, events, c, _| {
                let s = c.metadata;
                let table = TableRef {
                    database: sqlite.then(|| "main".into()),
                    schema: None,
                    name: "rt_char".into(),
                };
                let job = service.load(c.connection, CatalogRequest::Table(table.clone()));
                let columns = until_end(events, job)
                    .await
                    .into_iter()
                    .find_map(|k| match k {
                        EventKind::Catalog(CatalogData::Table(t)) => Some(t.columns.clone()),
                        _ => None,
                    })
                    .unwrap();
                // The rows as loaded, padding and all.
                let job = service.submit(s, query("SELECT id, code, v FROM rt_char ORDER BY id"));
                let rows: Vec<Vec<Value>> = until_end(events, job)
                    .await
                    .into_iter()
                    .filter_map(|k| match k {
                        EventKind::Rows(r) => Some(r),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                ok(
                    service,
                    events,
                    s,
                    "UPDATE rt_char SET code = 'zz' WHERE id = 2",
                )
                .await;
                for (row, landed) in [(&rows[0], true), (&rows[1], false)] {
                    let mut changes = ChangeSet::new(vec![0]);
                    changes.edit(row, 2, t("new")).unwrap();
                    let job = service.submit(
                        s,
                        Job::Commit {
                            table: table.clone(),
                            columns: columns.clone(),
                            changes,
                            only_if_unchanged: true,
                        },
                    );
                    let kinds = answered(service, events, job, true).await;
                    let id = &row[0];
                    let id = id.as_text().unwrap_or_default();
                    let sql = format!("SELECT v FROM rt_char WHERE id = {id}");
                    let v = value(events, service.submit(s, query(&sql))).await;
                    if landed {
                        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
                        assert_eq!(v.as_deref(), Some("new"));
                    } else {
                        assert!(
                            matches!(kinds.last(), Some(EventKind::Failed(_))),
                            "{kinds:?}"
                        );
                        assert_eq!(v.as_deref(), Some("y"), "the changed row is kept");
                    }
                }
            },
        );
    }
}

/// Review 2026-12-08: a cancel stops a revision between its statements:
/// the next one isn't sent, and the transaction is rolled back.
#[test]
fn a_cancel_stops_a_revision_between_statements() {
    common::with_service(async |service, events, fakes| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let mut changes = ChangeSet::new(vec![0]);
        changes.delete(&[t("1")]).unwrap();
        changes.delete(&[t("2")]).unwrap();
        fakes.log.lock().unwrap().clear();
        let job = service.submit(
            c.metadata,
            Job::Commit {
                table: TableRef::new("slow_commit"),
                columns: vec![id_column()],
                changes,
                only_if_unchanged: true,
            },
        );
        let mut kinds = Vec::new();
        loop {
            let e = next(events).await;
            if e.job != job {
                continue;
            }
            if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
                service.confirm(job);
                std::thread::sleep(std::time::Duration::from_millis(50));
                service.cancel(job);
            }
            let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
            kinds.push(e.kind);
            if end {
                break;
            }
        }
        assert!(
            kinds.contains(&EventKind::CommitStopped { statement: Some(1) }),
            "{kinds:?}"
        );
        assert_eq!(kinds.last(), Some(&EventKind::Failed(DbError::Cancelled)));
        let sent = fakes.log.lock().unwrap().clone();
        assert_eq!(
            sent.iter().filter(|s| s.contains("slow_commit")).count(),
            1,
            "{sent:?}"
        );
        assert_eq!(
            sent.last().map(String::as_str),
            Some("ROLLBACK"),
            "{sent:?}"
        );
    });
}

/// Review 2026-12-08: a connection lost at the COMMIT itself leaves the
/// outcome unknown, and says so; the session is gone.
#[test]
fn a_connection_lost_at_commit_is_an_unknown_outcome() {
    common::with_service(async |service, events, _| {
        let c = service.connect(common::config());
        until_end(events, c.job).await;
        let mut changes = ChangeSet::new(vec![0]);
        changes.delete(&[t("1")]).unwrap();
        let job = service.submit(
            c.metadata,
            Job::Commit {
                table: TableRef::new("lost_at_commit"),
                columns: vec![id_column()],
                changes,
                only_if_unchanged: true,
            },
        );
        let kinds = answered(service, events, job, true).await;
        assert!(
            kinds.contains(&EventKind::Disconnected {
                in_transaction: true
            }),
            "{kinds:?}"
        );
        assert!(
            !kinds
                .iter()
                .any(|k| matches!(k, EventKind::CommitStopped { .. }))
        );
        assert_eq!(
            kinds.last(),
            Some(&EventKind::Failed(DbError::CommitUnknown))
        );
    });
}

/// Review 2026-12-08 (test gap): a new row left to its identity is read
/// back, through the commit job, with the key the server gave it, on every
/// engine (RETURNING, or the last insert id).
#[test]
fn a_new_row_reads_back_its_identity() {
    type Server = fn() -> Option<TestDb>;
    let servers: [(Server, &str); 6] = [
        (|| rt_testutil::pg(14), "INT GENERATED ALWAYS AS IDENTITY"),
        (
            || rt_testutil::pg(17),
            "INT GENERATED BY DEFAULT AS IDENTITY",
        ),
        (|| rt_testutil::mysql("8.0"), "INT AUTO_INCREMENT"),
        (|| rt_testutil::mysql("8.4"), "INT AUTO_INCREMENT"),
        (|| rt_testutil::mariadb("11.4"), "INT AUTO_INCREMENT"),
        (|| Some(rt_testutil::sqlite()), "INTEGER"),
    ];
    for (i, (server, id_type)) in servers.into_iter().enumerate() {
        let Some(db) = server() else { continue };
        let sqlite = i == 5;
        db.exec(&format!(
            "CREATE TABLE rt_ident (id {id_type} PRIMARY KEY, name VARCHAR(10) NOT NULL)"
        ))
        .unwrap();
        db.exec("INSERT INTO rt_ident (name) VALUES ('a'), ('b')")
            .unwrap();
        on_server_with(
            Some(db),
            |_| {},
            async |service, events, c, _| {
                let s = c.metadata;
                let table = TableRef {
                    database: sqlite.then(|| "main".into()),
                    schema: None,
                    name: "rt_ident".into(),
                };
                let job = service.load(c.connection, CatalogRequest::Table(table.clone()));
                let columns = until_end(events, job)
                    .await
                    .into_iter()
                    .find_map(|k| match k {
                        EventKind::Catalog(CatalogData::Table(t)) => Some(t.columns.clone()),
                        _ => None,
                    })
                    .unwrap();
                let mut changes = ChangeSet::new(vec![0]);
                for name in ["c", "d"] {
                    let new = changes.insert();
                    changes.edit_new(new, 1, Some(t(name))).unwrap();
                }
                let job = service.submit(
                    s,
                    Job::Commit {
                        table,
                        columns,
                        changes,
                        only_if_unchanged: true,
                    },
                );
                let kinds = answered(service, events, job, true).await;
                let inserted = kinds.iter().find_map(|k| match k {
                    EventKind::Committed { inserted } => Some(inserted.clone()),
                    _ => None,
                });
                assert_eq!(
                    inserted,
                    Some(vec![Some(vec![t("3"), t("c")]), Some(vec![t("4"), t("d")])]),
                    "{i}: {kinds:?}"
                );
                assert_eq!(kinds.last(), Some(&EventKind::Finished), "{i}");
            },
        );
    }
}

/// A BIT column arrives as bytes: "only if unchanged" still finds the row
/// (MySQL read the bytes as a number's text and failed in strict mode),
/// and a change to it made meanwhile still stops the revision (2026-12-09).
#[test]
fn a_bit_column_is_unchanged() {
    let servers: [fn() -> Option<TestDb>; 3] = [
        || rt_testutil::mysql("8.0"),
        || rt_testutil::mysql("8.4"),
        || rt_testutil::mariadb("11.4"),
    ];
    for server in servers {
        let Some(db) = server() else { continue };
        db.exec("CREATE TABLE rt_bit (id INT PRIMARY KEY, b BIT(3), v VARCHAR(10))")
            .unwrap();
        db.exec("INSERT INTO rt_bit VALUES (1, b'101', 'x'), (2, b'1', 'y')")
            .unwrap();
        on_server_with(
            Some(db),
            |_| {},
            async |service, events, c, _| {
                let s = c.metadata;
                let table = TableRef {
                    database: None,
                    schema: None,
                    name: "rt_bit".into(),
                };
                let job = service.load(c.connection, CatalogRequest::Table(table.clone()));
                let columns = until_end(events, job)
                    .await
                    .into_iter()
                    .find_map(|k| match k {
                        EventKind::Catalog(CatalogData::Table(t)) => Some(t.columns.clone()),
                        _ => None,
                    })
                    .unwrap();
                let job = service.submit(s, query("SELECT * FROM rt_bit ORDER BY id"));
                let rows: Vec<Vec<Value>> = until_end(events, job)
                    .await
                    .into_iter()
                    .filter_map(|k| match k {
                        EventKind::Rows(r) => Some(r),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                assert_eq!(rows[0][1], Value::Bytes(vec![5u8].into()), "{rows:?}");
                ok(
                    service,
                    events,
                    s,
                    "UPDATE rt_bit SET b = b'0' WHERE id = 2",
                )
                .await;
                for (row, landed) in [(&rows[0], true), (&rows[1], false)] {
                    let mut changes = ChangeSet::new(vec![0]);
                    changes.edit(row, 2, t("new")).unwrap();
                    let job = service.submit(
                        s,
                        Job::Commit {
                            table: table.clone(),
                            columns: columns.clone(),
                            changes,
                            only_if_unchanged: true,
                        },
                    );
                    let kinds = answered(service, events, job, true).await;
                    let id = row[0].as_text().unwrap_or_default();
                    let sql = format!("SELECT v FROM rt_bit WHERE id = {id}");
                    let v = value(events, service.submit(s, query(&sql))).await;
                    if landed {
                        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
                        assert_eq!(v.as_deref(), Some("new"));
                    } else {
                        assert!(
                            matches!(kinds.last(), Some(EventKind::Failed(_))),
                            "{kinds:?}"
                        );
                        assert_eq!(v.as_deref(), Some("y"), "the changed row is kept");
                    }
                }
            },
        );
    }
}
