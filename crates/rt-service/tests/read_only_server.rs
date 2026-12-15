//! M3-15: safe mode Read only's second layer. With the classifier made to
//! miss a write (`test_hooks::miss_writes`), the safety gate lets it
//! through unwrapped, and the server itself refuses it: Postgres and MySQL
//! sessions are `READ ONLY`, SQLite's file is opened read-only. Alone in
//! its test binary: the hook is process-wide, so the tests here take `HOOK`
//! (libtest runs them in parallel; 2026-12-08 one saw the other's hook on).

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::real::{ok, on_server_with, query, value};
use common::until_end;
use rt_core::{DbError, SafeMode};
use rt_service::EventKind;

/// Held for the whole of each test: the hook is process-wide.
static HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn hook() -> std::sync::MutexGuard<'static, ()> {
    // A test that failed holding it poisons it; the next still runs.
    HOOK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn the_server_refuses_a_write_the_gate_missed() {
    let _hook = hook();
    let servers: [fn() -> Option<rt_testutil::TestDb>; 6] = [
        || rt_testutil::pg(14),
        || rt_testutil::pg(17),
        || rt_testutil::mysql("8.0"),
        || rt_testutil::mysql("8.4"),
        || rt_testutil::mariadb("11.4"),
        || Some(rt_testutil::sqlite()),
    ];
    for (i, server) in servers.into_iter().enumerate() {
        let sqlite = i == 5;
        for mode in [SafeMode::Off, SafeMode::ReadOnly] {
            // A fresh database each time: one test database per connection.
            let Some(db) = server() else { continue };
            db.exec("CREATE TABLE rt_ro (id INT PRIMARY KEY)").unwrap();
            db.exec("INSERT INTO rt_ro (id) VALUES (1)").unwrap();
            on_server_with(
                Some(db),
                |cfg| cfg.safe_mode = mode,
                async |service, events, c, _| {
                    let s = c.metadata;
                    rt_service::test_hooks::miss_writes(true);
                    let job = service.submit(s, query("INSERT INTO rt_ro (id) VALUES (2)"));
                    let kinds = until_end(events, job).await;
                    rt_service::test_hooks::miss_writes(false);
                    let count = service.submit(s, query("SELECT COUNT(*) FROM rt_ro"));
                    let count = value(events, count).await;
                    // The session was made read-only in the open, in the
                    // query log as an internal statement (none for SQLite).
                    let set: Vec<_> = service
                        .log_since(0)
                        .into_iter()
                        .filter(|e| {
                            e.sql.contains("TRANSACTION READ ONLY") && e.sql.starts_with("SET")
                        })
                        .collect();
                    let want = usize::from(mode == SafeMode::ReadOnly && !sqlite);
                    assert_eq!(set.len(), want, "{mode:?}: {set:?}");
                    assert!(
                        set.iter().all(|e| e.internal && e.error.is_none()),
                        "{set:?}"
                    );
                    if mode == SafeMode::ReadOnly {
                        // Refused by the server, not the gate (whose words
                        // are "this connection is read-only; …").
                        let Some(EventKind::Failed(DbError::ReadOnly(why))) = kinds.last() else {
                            panic!("{kinds:?}");
                        };
                        assert!(
                            !why.starts_with("this connection"),
                            "the gate refused: {why}"
                        );
                        assert_eq!(count.as_deref(), Some("1"));
                    } else {
                        // Without Read only the missed write goes through:
                        // the hook does bypass the gate.
                        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
                        assert_eq!(count.as_deref(), Some("2"));
                        ok(service, events, s, "DELETE FROM rt_ro WHERE id = 2").await;
                    }
                },
            );
        }
    }
}

/// Review 2026-12-08: a transaction opened READ WRITE would override the
/// read-only session, so Read only refuses it at the gate.
#[test]
fn a_read_write_transaction_is_refused() {
    let _hook = hook();
    let servers: [fn() -> Option<rt_testutil::TestDb>; 5] = [
        || rt_testutil::pg(14),
        || rt_testutil::pg(17),
        || rt_testutil::mysql("8.0"),
        || rt_testutil::mysql("8.4"),
        || rt_testutil::mariadb("11.4"),
    ];
    for server in servers {
        let Some(db) = server() else { continue };
        db.exec("CREATE TABLE rt_rw (id INT PRIMARY KEY)").unwrap();
        on_server_with(
            Some(db),
            |cfg| cfg.safe_mode = SafeMode::ReadOnly,
            async |service, events, c, _| {
                let s = c.metadata;
                for sql in ["START TRANSACTION READ WRITE", "BEGIN READ WRITE"] {
                    let kinds = until_end(events, service.submit(s, query(sql))).await;
                    if sql.starts_with("BEGIN")
                        && !kinds
                            .iter()
                            .any(|k| matches!(k, EventKind::Failed(DbError::ReadOnly(_))))
                    {
                        // MySQL has no `BEGIN READ WRITE`; its syntax error
                        // also leaves nothing open.
                        assert!(
                            matches!(kinds.last(), Some(EventKind::Failed(_))),
                            "{kinds:?}"
                        );
                        continue;
                    }
                    let Some(EventKind::Failed(DbError::ReadOnly(why))) = kinds.last() else {
                        panic!("{sql}: {kinds:?}");
                    };
                    assert!(
                        why.starts_with("this connection"),
                        "the gate refused: {why}"
                    );
                    assert!(
                        !kinds
                            .iter()
                            .any(|k| matches!(k, EventKind::TxState { open: true })),
                        "{sql}: {kinds:?}"
                    );
                }
                // A plain transaction still opens (the server-side layer
                // inside it is the test above's; its hook is process-wide).
                ok(service, events, s, "START TRANSACTION").await;
                ok(service, events, s, "ROLLBACK").await;
                let n = value(
                    events,
                    service.submit(s, query("SELECT COUNT(*) FROM rt_rw")),
                )
                .await;
                assert_eq!(n.as_deref(), Some("0"));
            },
        );
    }
}
