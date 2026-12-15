//! M3-18: the destructive-operations matrix. Every operation that can
//! remove data (a revision's delete, a revision that fails partway, the
//! editor's DELETE, truncate, drop) under every safe mode, on every engine.
//! For each case, what the gate does (refuse, ask, or run unasked with
//! safe mode Off for the editor's own statements) and the table's state
//! before and after, read on a second connection: a no or a refusal
//! changes nothing, a failed revision is rolled back whole, a yes does
//! exactly the operation. CI runs it against every server (`ci.yml`).

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{ok, on_server_with, query};
use common::{next, until_end};
use rt_core::{
    ChangeSet, Column, ColumnType, DbError, SafeMode, TableKind, TableRef, TypeCategory, Value,
};
use rt_service::{Destroy, EventKind, EventRx, Job, JobId, SessionId, SessionService};
use rt_testutil::TestDb;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// A revision deleting row 1.
    Delete,
    /// A revision deleting row 1, then row 99, which isn't there.
    FailedRevision,
    /// The editor's `DELETE … WHERE id = 1`.
    EditorDelete,
    Truncate,
    Drop,
}

const OPS: [Op; 5] = [
    Op::Delete,
    Op::FailedRevision,
    Op::EditorDelete,
    Op::Truncate,
    Op::Drop,
];

fn id_column() -> Column {
    Column {
        name: "id".into(),
        ty: ColumnType {
            engine_name: "integer".into(),
            category: TypeCategory::Numeric,
        },
        nullable: false,
        default: None,
        identity: None,
        generated: false,
        comment: None,
        enum_labels: Vec::new(),
    }
}

fn job(op: Op, name: &str) -> Job {
    let table = TableRef {
        database: None,
        schema: None,
        name: name.into(),
    };
    let revision = |ids: &[&str]| {
        let mut changes = ChangeSet::new(vec![0]);
        for id in ids {
            changes.delete(&[Value::text(id)]).unwrap();
        }
        Job::Commit {
            table: table.clone(),
            columns: vec![id_column()],
            changes,
            only_if_unchanged: true,
        }
    };
    let destroy = |op| Job::Destroy {
        table: table.clone(),
        kind: TableKind::Table,
        op,
    };
    match op {
        Op::Delete => revision(&["1"]),
        Op::FailedRevision => revision(&["1", "99"]),
        Op::EditorDelete => query(&format!("DELETE FROM {name} WHERE id = 1")),
        Op::Truncate => destroy(Destroy::Truncate),
        Op::Drop => destroy(Destroy::Drop),
    }
}

/// The table's row count, or `None` once it is gone.
async fn count(
    service: &SessionService,
    events: &EventRx,
    s: SessionId,
    name: &str,
) -> Option<u64> {
    let job = service.submit(s, query(&format!("SELECT COUNT(*) FROM {name}")));
    let kinds = until_end(events, job).await;
    if matches!(kinds.last(), Some(EventKind::Failed(_))) {
        return None;
    }
    kinds.into_iter().find_map(|k| match k {
        EventKind::Rows(rows) => rows.first()?.first()?.grid_text()?.parse().ok(),
        _ => None,
    })
}

/// The job's events to its end, answering a `ConfirmRequired` with
/// `answer`; whether it asked.
async fn answered(
    service: &SessionService,
    events: &EventRx,
    job: JobId,
    answer: bool,
) -> (bool, Vec<EventKind>) {
    let (mut asked, mut out) = (false, Vec::new());
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
            asked = true;
            if answer {
                service.confirm(job);
            } else {
                service.reject(job);
            }
        }
        let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
        out.push(e.kind);
        if end {
            return (asked, out);
        }
    }
}

async fn matrix(service: &SessionService, events: &EventRx, watcher: SessionId, db: &TestDb) {
    let mut n = 0;
    for mode in [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly] {
        let (mut cfg, _) = db.config().unwrap();
        cfg.safe_mode = mode;
        let c = service.connect(cfg);
        let kinds = until_end(events, c.job).await;
        assert_eq!(
            kinds.last(),
            Some(&EventKind::Finished),
            "{mode:?}: {kinds:?}"
        );
        let s = c.metadata;
        for op in OPS {
            n += 1;
            let name = format!("rt_matrix_{n}");
            let at = format!("{:?} {mode:?} {op:?}", db.config().unwrap().0.engine);
            ok(
                service,
                events,
                watcher,
                &format!("CREATE TABLE {name} (id INT PRIMARY KEY)"),
            )
            .await;
            ok(
                service,
                events,
                watcher,
                &format!("INSERT INTO {name} (id) VALUES (1), (2), (3)"),
            )
            .await;
            let before = Some(3);
            if mode == SafeMode::ReadOnly {
                let (asked, kinds) =
                    answered(service, events, service.submit(s, job(op, &name)), true).await;
                assert!(!asked, "{at}: asked under Read only");
                // Refused by the gate, before anything reaches the server
                // (whose own read-only layer, M3-15, is the second line).
                let Some(EventKind::Failed(DbError::ReadOnly(why))) = kinds.last() else {
                    panic!("{at}: {kinds:?}");
                };
                assert!(
                    why.starts_with("this connection is read-only"),
                    "{at}: {why}"
                );
                assert_eq!(count(service, events, watcher, &name).await, before, "{at}");
            } else {
                let unasked = mode == SafeMode::Off && op == Op::EditorDelete;
                if !unasked {
                    // No: nothing changes.
                    let (asked, kinds) =
                        answered(service, events, service.submit(s, job(op, &name)), false).await;
                    assert!(asked, "{at}: not asked");
                    assert_eq!(
                        kinds.last(),
                        Some(&EventKind::Failed(DbError::Cancelled)),
                        "{at}"
                    );
                    assert_eq!(
                        count(service, events, watcher, &name).await,
                        before,
                        "{at}: after no"
                    );
                }
                // Yes (or unasked): exactly the operation, or nothing at all.
                let (asked, kinds) =
                    answered(service, events, service.submit(s, job(op, &name)), true).await;
                assert_eq!(asked, !unasked, "{at}");
                let (want_end, after) = match op {
                    Op::Delete | Op::EditorDelete => (None, Some(2)),
                    Op::FailedRevision => (Some(DbError::NotOneRow { affected: 0 }), before),
                    Op::Truncate => (None, Some(0)),
                    Op::Drop => (None, None),
                };
                match want_end {
                    None => assert_eq!(kinds.last(), Some(&EventKind::Finished), "{at}: {kinds:?}"),
                    Some(e) => assert_eq!(kinds.last(), Some(&EventKind::Failed(e)), "{at}"),
                }
                assert_eq!(
                    count(service, events, watcher, &name).await,
                    after,
                    "{at}: after yes"
                );
            }
            if count(service, events, watcher, &name).await.is_some() {
                ok(service, events, watcher, &format!("DROP TABLE {name}")).await;
            }
        }
    }
}

#[test]
fn every_destructive_operation_under_every_mode_on_every_engine() {
    let servers: [fn() -> Option<TestDb>; 6] = [
        || rt_testutil::pg(14),
        || rt_testutil::pg(17),
        || rt_testutil::mysql("8.0"),
        || rt_testutil::mysql("8.4"),
        || rt_testutil::mariadb("11.4"),
        || {
            // The app opens a SQLite file; it doesn't make one.
            let db = rt_testutil::sqlite();
            db.exec("CREATE TABLE rt_seed (x INT)").unwrap();
            Some(db)
        },
    ];
    for server in servers {
        // The watcher: safe mode Off, it sets up and reads the state.
        on_server_with(
            server(),
            |cfg| cfg.safe_mode = SafeMode::Off,
            async |service, events, c, db| {
                matrix(service, events, c.metadata, db).await;
            },
        );
    }
}
