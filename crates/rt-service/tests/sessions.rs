//! Sessions per connection and per tab, startup SQL, database switch,
//! tunnels and secrets.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::{config, eventually, finals, names, next, pin, until_end, with_service};
use rt_core::{
    ConnectionConfig, DbError, Endpoint, Engine, Product, SecretRef, SshAuth, SshConfig, Value,
};
use rt_service::{Drivers, EventKind, Job, SecretFor, SecretSource, SessionService};

fn query(sql: &str) -> Job {
    Job::Query {
        sql: sql.into(),
        params: vec![],
    }
}

#[test]
fn connect_opens_the_metadata_session_and_tabs_open_on_their_first_job() {
    with_service(async |service, events, fakes| {
        let c = service.connect(config());
        assert_eq!(
            names(&until_end(events, c.job).await),
            ["Started", "Connected", "Finished"]
        );
        let tab = service.open_session(c.connection);
        assert_eq!(
            fakes.sessions_opened.load(Ordering::SeqCst),
            1,
            "tabs are lazy"
        );
        let job = service.submit(tab, query("UPDATE 1"));
        assert_eq!(
            names(&until_end(events, job).await),
            ["Started", "Connected", "ResultDone", "Finished"]
        );
        let job = service.submit(tab, query("UPDATE 1"));
        assert_eq!(
            names(&until_end(events, job).await),
            ["Started", "ResultDone", "Finished"]
        );
        assert_eq!(fakes.sessions_opened.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn two_tabs_run_concurrently_and_each_runs_its_jobs_in_order() {
    with_service(async |service, events, _| {
        let c = service.connect(config());
        let (a, b) = (
            service.open_session(c.connection),
            service.open_session(c.connection),
        );
        let sleeping = service.submit(a, query("SELECT sleep"));
        let behind = service.submit(a, query("UPDATE 1"));
        let first = service.submit(b, query("UPDATE 2"));
        let second = service.submit(b, query("UPDATE 3"));
        let mut finished = Vec::new();
        while finished.len() < 3 {
            let e = next(events).await;
            assert_ne!(
                e.job, behind,
                "a job ran before the one ahead of it in its tab"
            );
            if e.kind == EventKind::Finished {
                finished.push(e.job);
            }
        }
        // Tab b's jobs finished, in order, while tab a was busy (the metadata
        // session's connect may come anywhere among them).
        finished.retain(|j| *j != c.job);
        assert_eq!(finished, [first, second]);
        service.cancel(sleeping);
        assert_eq!(
            until_end(events, behind).await.last(),
            Some(&EventKind::Finished)
        );
    });
}

#[test]
fn startup_sql_runs_once_per_session_before_its_jobs() {
    with_service(async |service, events, fakes| {
        let c = service.connect(ConnectionConfig {
            startup_sql: Some("SET a = ';';\n-- comment\nSET b = 2;".into()),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        until_end(events, c.job).await;
        let tab = service.open_session(c.connection);
        for n in 1..=2 {
            let job = service.submit(tab, query(&format!("UPDATE {n}")));
            until_end(events, job).await;
        }
        let job = service.submit(c.metadata, query("UPDATE 9"));
        until_end(events, job).await;
        assert_eq!(
            *fakes.log.lock().unwrap(),
            [
                "SET a = ';'",
                "SET b = 2", // metadata session
                &pin(Product::Postgres),
                "SET a = ';'",
                "SET b = 2", // the tab, on its first job
                &pin(Product::Postgres),
                "UPDATE 1",
                "UPDATE 2",
                "UPDATE 9",
            ]
        );
    });
}

#[test]
fn failing_startup_sql_fails_the_open() {
    with_service(async |service, events, _| {
        let c = service.connect(ConnectionConfig {
            startup_sql: Some("SET a = 1; SELEC 2".into()),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        let kinds = until_end(events, c.job).await;
        assert!(
            matches!(kinds.last(), Some(EventKind::Failed(DbError::Other { message, .. }))
                if message.starts_with("startup SQL statement 2 failed: syntax error")),
            "{kinds:?}"
        );
    });
}

#[test]
fn a_failed_open_is_retried_by_the_next_job() {
    with_service(async |service, events, _| {
        let c = service.connect(ConnectionConfig {
            name: "refuses".into(),
            ..config()
        });
        assert_eq!(
            until_end(events, c.job).await,
            [EventKind::Started, EventKind::Failed(DbError::Auth)]
        );
        let job = service.submit(c.metadata, query("UPDATE 1"));
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Started, EventKind::Failed(DbError::Auth)]
        );
    });
}

#[test]
fn use_database_reconnects_on_postgres() {
    with_service(async |service, events, fakes| {
        let c = service.connect(ConnectionConfig {
            startup_sql: Some("SET x = 1".into()),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        until_end(events, c.job).await;
        let job = service.submit(c.metadata, Job::UseDatabase("other".into()));
        assert_eq!(
            names(&until_end(events, job).await),
            ["Started", "Connected", "Finished"]
        );
        assert_eq!(
            *fakes.databases.lock().unwrap(),
            [None, Some("other".into())]
        );
        // The new session ran the startup SQL too; nothing was sent as `USE`.
        let p = pin(Product::Postgres);
        assert_eq!(
            *fakes.log.lock().unwrap(),
            ["SET x = 1", &p, "SET x = 1", &p]
        );
        // Inside the user's transaction it is refused: connecting again
        // would end it unasked.
        until_end(events, service.submit(c.metadata, query("BEGIN"))).await;
        let job = service.submit(c.metadata, Job::UseDatabase("third".into()));
        assert!(matches!(
            until_end(events, job).await.last(),
            Some(EventKind::Failed(DbError::Other { .. }))
        ));
        assert_eq!(fakes.databases.lock().unwrap().len(), 2, "no new session");
    });
}

#[test]
fn use_database_is_a_statement_on_mysql_and_survives_a_reopen() {
    with_service(async |service, events, fakes| {
        *fakes.product.lock().unwrap() = Some(Product::MySql);
        let c = service.connect(config());
        until_end(events, c.job).await;
        let job = service.submit(c.metadata, Job::UseDatabase("sh`op".into()));
        assert_eq!(
            names(&until_end(events, job).await),
            ["Started", "ResultDone", "Finished"]
        );
        assert_eq!(
            *fakes.log.lock().unwrap(),
            [pin(Product::MySql).as_str(), "USE `sh``op`"]
        );
        assert_eq!(fakes.sessions_opened.load(Ordering::SeqCst), 1);
        // A tab opened later starts on the connection's database, not the switched one.
        let tab = service.open_session(c.connection);
        until_end(events, service.submit(tab, Job::Connect)).await;
        assert_eq!(*fakes.databases.lock().unwrap(), [None, None]);
    });
}

#[test]
fn one_tunnel_per_profile_closes_with_its_last_session() {
    with_service(async |service, events, fakes| {
        let cfg = ConnectionConfig {
            ssh: Some(SshConfig {
                host: "bastion".into(),
                port: 22,
                user: "me".into(),
                auth: SshAuth::Agent,
                secret: SecretRef::None,
                use_system_ssh: false,
            }),
            ..config()
        };
        let c = service.connect(cfg.clone());
        // Two tabs opening at the same time as the metadata session.
        let tabs = [
            service.open_session(c.connection),
            service.open_session(c.connection),
        ];
        let jobs = tabs.map(|t| service.submit(t, Job::Connect));
        assert_eq!(
            finals(events, &[c.job, jobs[0], jobs[1]]).await,
            [
                EventKind::Finished,
                EventKind::Finished,
                EventKind::Finished
            ]
        );
        assert_eq!(fakes.tunnels_opened.load(Ordering::SeqCst), 1);
        assert_eq!(fakes.sessions_opened.load(Ordering::SeqCst), 3);
        assert!(
            fakes
                .vias
                .lock()
                .unwrap()
                .iter()
                .all(|v| v.is_some_and(|a| a.port() == 40_000))
        );
        // A switch that reconnects keeps the tunnel.
        let job = service.submit(tabs[0], Job::UseDatabase("other".into()));
        until_end(events, job).await;
        assert_eq!(fakes.tunnels_opened.load(Ordering::SeqCst), 1);
        // A tunnel that died (the Mac slept) isn't lent to a new session,
        // though others still hold it.
        fakes.tunnels_dead.store(true, Ordering::SeqCst);
        let fresh = service.open_session(c.connection);
        until_end(events, service.submit(fresh, Job::Connect)).await;
        assert_eq!(fakes.tunnels_opened.load(Ordering::SeqCst), 2);
        service.close_session(fresh);
        service.close_session(tabs[0]);
        service.close_session(tabs[1]);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            fakes.tunnels_live.load(Ordering::SeqCst),
            1,
            "metadata still holds it"
        );
        service.close_connection(c.connection);
        eventually(|| fakes.tunnels_live.load(Ordering::SeqCst) == 0).await;
        // Opening the profile again opens a new tunnel.
        let again = service.connect(cfg);
        assert_eq!(
            until_end(events, again.job).await.last(),
            Some(&EventKind::Finished)
        );
        assert_eq!(fakes.tunnels_opened.load(Ordering::SeqCst), 3);
        assert_eq!(fakes.tunnels_live.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn secrets_are_read_on_the_service_not_the_caller() {
    with_service(async |service, events, fakes| {
        let c = service.connect(ConnectionConfig {
            secret: SecretRef::Keychain,
            ..config()
        });
        until_end(events, c.job).await;
        let asked = fakes.secrets_asked.lock().unwrap().clone();
        assert_eq!(asked, [(SecretFor::Database, "rt-service".to_string())]);
    });
}

#[test]
fn closed_connections_fail_new_sessions() {
    with_service(async |service, events, _| {
        let c = service.connect(config());
        until_end(events, c.job).await;
        service.close_connection(c.connection);
        let tab = service.open_session(c.connection);
        let job = service.submit(tab, query("UPDATE 1"));
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Failed(DbError::ConnectionLost)]
        );
        let job = service.submit(c.metadata, query("UPDATE 1"));
        assert_eq!(
            until_end(events, job).await,
            [EventKind::Failed(DbError::ConnectionLost)]
        );
    });
}

/// No secrets: for the real-driver test.
struct NoSecrets;

impl SecretSource for NoSecrets {
    fn secret(
        &self,
        _: &ConnectionConfig,
        _: SecretFor,
    ) -> Result<Option<rt_core::Secret>, DbError> {
        Ok(None)
    }
}

/// Startup SQL on a real engine: a temp table exists only in the session that
/// made it, and making it twice would fail, so a passing query in each session
/// shows the startup SQL ran there exactly once.
#[test]
fn startup_sql_runs_once_per_session_on_sqlite() {
    let db = rt_testutil::sqlite();
    db.exec("CREATE TABLE t (x int)").unwrap();
    let (service, events) =
        SessionService::new(Arc::new(Drivers::default()), Arc::new(NoSecrets)).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let c = service.connect(ConnectionConfig {
            engine: Engine::Sqlite,
            endpoint: Endpoint::File(db.name.clone().into()),
            startup_sql: Some(
                "CREATE TEMP TABLE started (n int); INSERT INTO started VALUES (1);".into(),
            ),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        let kinds = until_end(&events, c.job).await;
        assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
        let tab = service.open_session(c.connection);
        for s in [c.metadata, tab, tab] {
            let job = service.submit(s, query("SELECT count(*) FROM temp.started"));
            let kinds = until_end(&events, job).await;
            let rows: Vec<_> = kinds
                .iter()
                .filter_map(|k| match k {
                    EventKind::Rows(r) => Some(r.clone()),
                    _ => None,
                })
                .flatten()
                .collect();
            assert_eq!(rows, [vec![Value::text("1")]], "{kinds:?}");
        }
    });
}

/// Another session's DDL: a statement here gives the columns as they are now,
/// with rows or without (`SELECT *` missed a column added elsewhere).
#[test]
fn sqlite_columns_follow_another_sessions_ddl() {
    let db = rt_testutil::sqlite();
    db.exec("CREATE TABLE t (x int); INSERT INTO t VALUES (1); CREATE TABLE e (x int)")
        .unwrap();
    let (service, events) =
        SessionService::new(Arc::new(Drivers::default()), Arc::new(NoSecrets)).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let c = service.connect(ConnectionConfig {
            engine: Engine::Sqlite,
            endpoint: Endpoint::File(db.name.clone().into()),
            ..config()
        });
        until_end(&events, c.job).await;
        let (a, b) = (
            service.open_session(c.connection),
            service.open_session(c.connection),
        );
        let columns = async |s, sql: &str| {
            let job = service.submit(s, query(sql));
            let kinds = until_end(&events, job).await;
            kinds
                .iter()
                .find_map(|k| match k {
                    EventKind::ResultStarted(c) => {
                        Some(c.iter().map(|m| m.name.clone()).collect::<Vec<_>>())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{kinds:?}"))
        };
        for table in ["t", "e"] {
            let sql = format!("SELECT * FROM {table}");
            assert_eq!(columns(b, &sql).await, ["x"]);
            let alter = format!("ALTER TABLE {table} ADD COLUMN y int");
            let kinds = until_end(&events, service.submit(a, query(&alter))).await;
            assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
            assert_eq!(columns(b, &sql).await, ["x", "y"], "{table}");
        }
    });
}
