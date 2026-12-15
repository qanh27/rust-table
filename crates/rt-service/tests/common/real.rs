//! The service on a real server from `rt-testutil` (Postgres, MySQL).

use std::sync::Arc;

use rt_core::{ConnectionConfig, DbError, Secret};
use rt_service::{
    Connecting, EventRx, Job, JobId, SecretFor, SecretSource, SessionId, SessionService,
};
use rt_testutil::TestDb;

use super::{names, until_end};
use rt_service::EventKind;

/// The test database's password, for every session.
pub struct Password(pub Option<Secret>);

impl SecretSource for Password {
    fn secret(&self, _: &ConnectionConfig, _: SecretFor) -> Result<Option<Secret>, DbError> {
        Ok(self.0.clone())
    }
}

pub fn query(sql: &str) -> Job {
    Job::Query {
        sql: sql.into(),
        params: vec![],
    }
}

/// The single value a one-row, one-column job returned (`None` for NULL).
pub async fn value(events: &EventRx, job: JobId) -> Option<String> {
    let kinds = until_end(events, job).await;
    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{kinds:?}");
    kinds
        .iter()
        .find_map(|k| match k {
            EventKind::Rows(r) => r.first().and_then(|row| row.first()).cloned(),
            _ => None,
        })
        .and_then(|v| v.as_text().map(str::to_string))
}

/// Runs `sql` on `session` and asserts it finished.
pub async fn ok(service: &SessionService, events: &EventRx, session: SessionId, sql: &str) {
    let kinds = until_end(events, service.submit(session, query(sql))).await;
    assert_eq!(kinds.last(), Some(&EventKind::Finished), "{sql}: {kinds:?}");
}

/// Connects a service to `db` (with `startup_sql`) and runs `test` on it.
/// Does nothing when the server isn't configured.
pub fn on_server(
    db: Option<TestDb>,
    startup_sql: Option<&str>,
    test: impl AsyncFnOnce(&SessionService, &EventRx, Connecting, &TestDb),
) {
    let startup_sql = startup_sql.map(str::to_string);
    on_server_with(db, |cfg| cfg.startup_sql = startup_sql, test);
}

/// As `on_server`, with the connection's settings changed by `edit`.
pub fn on_server_with(
    db: Option<TestDb>,
    edit: impl FnOnce(&mut ConnectionConfig),
    test: impl AsyncFnOnce(&SessionService, &EventRx, Connecting, &TestDb),
) {
    let Some(db) = db else {
        return;
    };
    let (cfg, secret) = db.config().unwrap();
    let (service, events) = SessionService::new(
        Arc::new(rt_service::Drivers::default()),
        Arc::new(Password(secret)),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut cfg = cfg;
        edit(&mut cfg);
        let c = service.connect(cfg);
        let kinds = until_end(&events, c.job).await;
        assert_eq!(
            names(&kinds),
            ["Started", "Connected", "Finished"],
            "{kinds:?}"
        );
        test(&service, &events, c, &db).await;
    });
}
