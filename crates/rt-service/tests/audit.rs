//! The audit log: one entry per change, from every path (a revision, a
//! write from a SQL tab, truncate, drop), with its statements, rows and
//! outcome; none for reads. Values, and a revision's undo SQL, only when
//! the connection keeps them. Passwords never.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{config, next, until_end};
use rt_core::{
    AuditEntry, AuditOutcome, AuditSource, CatalogData, CatalogRequest, ChangeSet, Column,
    ConnectionConfig, Endpoint, Engine, TableKind, TableRef, Value,
};
use rt_service::{ConnectionHandle, Destroy, EventKind, EventRx, Job, JobId, SessionService};

fn query(sql: &str) -> Job {
    Job::Query {
        sql: sql.into(),
        params: vec![],
    }
}

/// The job's events, saying yes to its confirm sheet.
async fn confirmed(service: &SessionService, events: &EventRx, job: JobId) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        if matches!(e.kind, EventKind::ConfirmRequired { .. }) {
            service.confirm(job);
        }
        let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
        out.push(e.kind);
        if end {
            return out;
        }
    }
}

/// The entries recorded since the last call.
fn taken(service: &SessionService, seen: &mut u64) -> Vec<AuditEntry> {
    let got = service.audit_since(*seen);
    if let Some((n, _)) = got.last() {
        *seen = *n;
    }
    got.into_iter().map(|(_, e)| e).collect()
}

/// A connected service on a fresh SQLite file holding
/// `t (id integer PRIMARY KEY, name text NOT NULL)` with rows 1 'a', 2 'b'.
fn on_sqlite(keep: bool, test: impl AsyncFnOnce(&SessionService, &EventRx, ConnectionHandle)) {
    let db = rt_testutil::sqlite();
    db.exec(
        "CREATE TABLE t (id integer PRIMARY KEY, name text NOT NULL);
         INSERT INTO t VALUES (1, 'a'), (2, 'b');",
    )
    .unwrap();
    let (service, events) = SessionService::new(
        Arc::new(rt_service::Drivers::default()),
        Arc::new(common::NoSecrets),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let c = service.connect(ConnectionConfig {
            name: "audit".into(),
            engine: Engine::Sqlite,
            endpoint: Endpoint::File(db.name.clone().into()),
            keep_audit_values: keep,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        assert_eq!(
            until_end(&events, c.job).await.last(),
            Some(&EventKind::Finished)
        );
        test(&service, &events, c.connection).await;
    });
}

async fn columns(service: &SessionService, events: &EventRx, c: ConnectionHandle) -> Vec<Column> {
    let job = service.load(c, CatalogRequest::Table(TableRef::new("t")));
    until_end(events, job)
        .await
        .into_iter()
        .find_map(|k| match k {
            EventKind::Catalog(CatalogData::Table(s)) => Some(s.columns.clone()),
            _ => None,
        })
        .expect("t's structure")
}

/// Edits row 1's name to `z`, deletes row 2, inserts row 3 `c`.
fn revision() -> ChangeSet {
    let t = Value::text;
    let mut c = ChangeSet::new(vec![0]);
    c.edit(&[t("1"), t("a")], 1, t("z")).unwrap();
    c.delete(&[t("2"), t("b")]).unwrap();
    let new = c.insert();
    c.edit_new(new, 0, Some(t("3"))).unwrap();
    c.edit_new(new, 1, Some(t("c"))).unwrap();
    c
}

#[test]
fn every_change_is_recorded_without_values_by_default() {
    on_sqlite(false, async |service, events, c| {
        let s = service.open_session(c);
        let mut seen = 0;
        // A read: nothing.
        until_end(events, service.submit(s, query("SELECT * FROM t"))).await;
        assert!(taken(service, &mut seen).is_empty());

        // A write from a SQL tab.
        let job = service.submit(
            s,
            Job::Query {
                sql: "UPDATE t SET name = ? WHERE id = 1".into(),
                params: vec![Value::text("secret-ish")],
            },
        );
        until_end(events, job).await;
        let got = taken(service, &mut seen);
        assert_eq!(got.len(), 1, "{got:?}");
        let e = &got[0];
        assert_eq!(e.source, AuditSource::Sql);
        assert_eq!(e.outcome, AuditOutcome::Committed);
        assert_eq!(e.connection_name, "audit");
        assert!(e.server.starts_with("SQLite "), "{}", e.server);
        assert_eq!(e.statements.len(), 1);
        assert_eq!(e.statements[0].sql, "UPDATE t SET name = ? WHERE id = 1");
        assert_eq!(e.statements[0].affected, Some(1));
        assert_eq!(e.statements[0].values, None);
        assert!(!e.values_kept && e.undo.is_empty());
        let json = serde_json::to_string(&got).unwrap();
        assert!(!json.contains("secret-ish"), "{json}");

        // One that fails.
        until_end(
            events,
            service.submit(s, query("INSERT INTO t VALUES (1, 'x')")),
        )
        .await;
        let got = taken(service, &mut seen);
        assert!(
            matches!(&got[0].outcome, AuditOutcome::Failed(m) if m.contains("UNIQUE")),
            "{got:?}"
        );

        // Inside the user's transaction, then its COMMIT.
        until_end(events, service.submit(s, query("BEGIN"))).await;
        until_end(
            events,
            service.submit(s, query("DELETE FROM t WHERE id = 2")),
        )
        .await;
        until_end(events, service.submit(s, query("COMMIT"))).await;
        let got = taken(service, &mut seen);
        let outcomes: Vec<_> = got.iter().map(|e| e.outcome.clone()).collect();
        assert_eq!(
            outcomes,
            [AuditOutcome::InTransaction, AuditOutcome::Committed],
            "BEGIN isn't a change"
        );

        // A revision: its statements, one entry.
        for sql in [
            "INSERT INTO t VALUES (2, 'b')",
            "UPDATE t SET name = 'a' WHERE id = 1",
        ] {
            until_end(events, service.submit(s, query(sql))).await;
        }
        taken(service, &mut seen);
        let job = service.submit(
            s,
            Job::Commit {
                table: TableRef::new("t"),
                columns: columns(service, events, c).await,
                changes: revision(),
                only_if_unchanged: true,
            },
        );
        confirmed(service, events, job).await;
        let got = taken(service, &mut seen);
        assert_eq!(got.len(), 1, "{got:?}");
        let e = &got[0];
        assert_eq!(e.source, AuditSource::Revision);
        assert_eq!(e.table.as_ref().map(|t| t.name.as_str()), Some("t"));
        assert_eq!(e.outcome, AuditOutcome::Committed);
        assert_eq!(e.rows(), 3, "{e:?}");
        assert!(e.undo.is_empty());

        // Truncate: always confirmed.
        let job = service.submit(
            s,
            Job::Destroy {
                table: TableRef::new("t"),
                kind: TableKind::Table,
                op: Destroy::Truncate,
            },
        );
        confirmed(service, events, job).await;
        let got = taken(service, &mut seen);
        assert_eq!(got[0].source, AuditSource::Truncate);
        assert!(got[0].confirmed);
    });
}

#[test]
fn kept_values_give_the_undo_sql() {
    on_sqlite(true, async |service, events, c| {
        let s = service.open_session(c);
        let mut seen = 0;
        let job = service.submit(
            s,
            Job::Commit {
                table: TableRef::new("t"),
                columns: columns(service, events, c).await,
                changes: revision(),
                only_if_unchanged: true,
            },
        );
        confirmed(service, events, job).await;
        let got = taken(service, &mut seen);
        let e = &got[0];
        assert!(e.values_kept);
        let update = e
            .statements
            .iter()
            .find(|s| s.sql.starts_with("UPDATE"))
            .unwrap();
        assert!(
            update
                .values
                .as_ref()
                .is_some_and(|v| v.contains(&Value::text("z"))),
            "{update:?}"
        );
        assert_eq!(
            e.undo,
            [
                "INSERT INTO \"t\" (\"id\", \"name\") VALUES (2, 'b')",
                "UPDATE \"t\" SET \"name\" = 'a' WHERE \"id\" = 1 \
                 AND CAST(\"name\" AS TEXT) = 'z' COLLATE BINARY",
                "DELETE FROM \"t\" WHERE \"id\" = 3",
            ]
        );
        // The undo puts the table back.
        for sql in &e.undo {
            until_end(events, service.submit(s, query(sql))).await;
        }
        let job = service.submit(
            s,
            query("SELECT group_concat(id || name) FROM t ORDER BY id"),
        );
        let kinds = until_end(events, job).await;
        let rows: Vec<_> = kinds
            .iter()
            .filter_map(|k| match k {
                EventKind::Rows(r) => Some(r.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(rows, [vec![Value::text("1a,2b")]]);
    });
}

/// A user's password reaches the session through the secret source only;
/// no entry holds it, values kept or not.
#[test]
fn passwords_never_reach_the_log() {
    let Some(db) = rt_testutil::pg(17) else {
        return;
    };
    const PASSWORD: &str = "rt-audit-password-never-logged";
    let n = db.name();
    let user = format!("a{}", &n[n.len().saturating_sub(10)..]);
    db.exec(&format!(
        "CREATE ROLE {user} LOGIN PASSWORD '{PASSWORD}';
         GRANT ALL ON SCHEMA public TO {user};"
    ))
    .unwrap();
    let (mut cfg, password) = db.as_user(&user, PASSWORD).unwrap();
    cfg.keep_audit_values = true;
    let (service, events) = SessionService::new(
        Arc::new(rt_service::Drivers::default()),
        Arc::new(common::real::Password(password)),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let c = service.connect(cfg);
        until_end(&events, c.job).await;
        let s = service.open_session(c.connection);
        for sql in [
            "CREATE TABLE audit_pw (id int PRIMARY KEY, v text)",
            "INSERT INTO audit_pw VALUES (1, 'x')",
        ] {
            until_end(&events, service.submit(s, query(sql))).await;
        }
        let json = serde_json::to_string(&service.audit_since(0)).unwrap();
        assert!(json.contains("audit_pw"), "{json}");
        assert!(!json.contains(PASSWORD), "the password leaked");
    });
    drop(service);
    db.exec(&format!("DROP OWNED BY {user}; DROP ROLE {user};"))
        .unwrap();
}
