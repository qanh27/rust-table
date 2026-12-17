//! A connector that makes fake sessions and tunnels, counting both.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rt_core::{
    ConnectionConfig, ConnectionId, DbError, Endpoint, Engine, EnvTag, Product, SafeMode, Secret,
    SecretRef, TlsConfig,
};
use rt_driver::{Session, Tunnel};
use rt_service::{
    Connector, Event, EventKind, EventRx, JobId, SecretFor, SecretSource, SessionService,
};
use rt_testutil::fake::FakeSession;

pub mod real;

#[derive(Default)]
pub struct Fakes {
    /// Every statement any fake session ran, in order.
    pub log: Arc<Mutex<Vec<String>>>,
    pub sessions_opened: AtomicUsize,
    pub tunnels_opened: AtomicUsize,
    /// Tunnels opened and not yet dropped.
    pub tunnels_live: Arc<AtomicUsize>,
    /// Set: every tunnel open now has died (its SSH connection ended).
    pub tunnels_dead: Arc<std::sync::atomic::AtomicBool>,
    /// The `database` each session was opened with.
    pub databases: Mutex<Vec<Option<String>>>,
    /// The `via` address each session was given.
    pub vias: Mutex<Vec<Option<SocketAddr>>>,
    /// The product the fake sessions report (Postgres if unset).
    pub product: Mutex<Option<Product>>,
    /// Secrets asked for, and on which thread.
    pub secrets_asked: Mutex<Vec<(SecretFor, String)>>,
}

pub struct FakeConnector(pub Arc<Fakes>);

struct FakeTunnel(Arc<AtomicUsize>, Arc<std::sync::atomic::AtomicBool>);

impl Tunnel for FakeTunnel {
    fn local_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 40_000))
    }

    fn is_alive(&self) -> bool {
        !self.1.load(Ordering::SeqCst)
    }
}

impl Drop for FakeTunnel {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl Connector for FakeConnector {
    async fn session(
        &self,
        cfg: &ConnectionConfig,
        _secret: Option<&Secret>,
        via: Option<SocketAddr>,
    ) -> Result<Box<dyn Session>, DbError> {
        if cfg.name == "refuses" {
            return Err(DbError::Auth);
        }
        // Long enough for concurrent opens to overlap.
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.0.sessions_opened.fetch_add(1, Ordering::SeqCst);
        self.0.databases.lock().unwrap().push(cfg.database.clone());
        self.0.vias.lock().unwrap().push(via);
        let product = self.0.product.lock().unwrap().unwrap_or(Product::Postgres);
        Ok(Box::new(
            FakeSession::logging_to(self.0.log.clone()).with_product(product),
        ))
    }

    async fn tunnel(
        &self,
        _cfg: &ConnectionConfig,
        _secret: Option<&Secret>,
    ) -> Result<Box<dyn Tunnel>, DbError> {
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.0.tunnels_opened.fetch_add(1, Ordering::SeqCst);
        self.0.tunnels_live.fetch_add(1, Ordering::SeqCst);
        // A new tunnel is alive: what died was the one before it.
        self.0.tunnels_dead.store(false, Ordering::SeqCst);
        Ok(Box::new(FakeTunnel(
            self.0.tunnels_live.clone(),
            self.0.tunnels_dead.clone(),
        )))
    }
}

pub struct FakeSecrets(pub Arc<Fakes>);

impl SecretSource for FakeSecrets {
    fn secret(&self, _cfg: &ConnectionConfig, which: SecretFor) -> Result<Option<Secret>, DbError> {
        let thread = std::thread::current().name().unwrap_or("").to_string();
        self.0.secrets_asked.lock().unwrap().push((which, thread));
        Ok(Some(Secret::new("pw")))
    }
}

/// What every session runs at open, after its startup SQL, so the server
/// reads SQL as the splitter does (`Dialect::lexical_session`).
#[allow(dead_code)]
pub fn pin(product: rt_core::Product) -> String {
    let server = rt_core::ServerInfo {
        product,
        version: rt_core::Version::new(17, 0, 0),
    };
    rt_sql::Dialect::for_server(&server)
        .unwrap()
        .lexical_session
        .unwrap_or_default()
        .to_string()
}

pub fn config() -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "fake".into(),
        group: None,
        engine: Engine::Postgres,
        env: EnvTag::Local,
        safe_mode: SafeMode::default(),
        endpoint: Endpoint::File(PathBuf::from("unused")),
        user: None,
        database: None,
        secret: SecretRef::None,
        tls: TlsConfig::default(),
        ssh: None,
        startup_sql: None,
        keep_audit_values: false,
        deny_file_access: false,
        mongo: Default::default(),
    }
}

/// The service lives outside any async context (it owns a runtime); the test
/// awaits its events on a small runtime of its own.
pub fn with_service(test: impl AsyncFnOnce(&SessionService, &EventRx, &Fakes)) {
    let fakes = Arc::new(Fakes::default());
    let (service, events) = SessionService::new(
        Arc::new(FakeConnector(fakes.clone())),
        Arc::new(FakeSecrets(fakes.clone())),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(test(&service, &events, &fakes));
    drop(rt);
    drop(service);
}

pub async fn next(events: &EventRx) -> Event {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("an event within 5 s")
        .unwrap()
}

/// Every event of `job` up to its final one, skipping other jobs' events.
pub async fn until_end(events: &EventRx, job: JobId) -> Vec<EventKind> {
    let mut out = Vec::new();
    loop {
        let e = next(events).await;
        if e.job != job {
            continue;
        }
        let end = matches!(e.kind, EventKind::Finished | EventKind::Failed(_));
        out.push(e.kind);
        if end {
            return out;
        }
    }
}

/// The final event of each of `jobs`, in `jobs` order, however their events interleave.
pub async fn finals(events: &EventRx, jobs: &[JobId]) -> Vec<EventKind> {
    let mut out: Vec<Option<EventKind>> = vec![None; jobs.len()];
    while out.iter().any(Option::is_none) {
        let e = next(events).await;
        if let Some(i) = jobs.iter().position(|j| *j == e.job)
            && matches!(e.kind, EventKind::Finished | EventKind::Failed(_))
        {
            out[i] = Some(e.kind);
        }
    }
    out.into_iter().flatten().collect()
}

/// Waits until `check` holds, for up to 5 s.
pub async fn eventually(check: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !check() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "condition not reached in 5 s"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Event kinds without their payloads, for asserting a job's shape.
pub fn names(kinds: &[EventKind]) -> Vec<&'static str> {
    kinds
        .iter()
        .map(|k| match k {
            EventKind::Started => "Started",
            EventKind::Connected(_) => "Connected",
            EventKind::ConfirmRequired { .. } => "ConfirmRequired",
            EventKind::ResultStarted(_) => "ResultStarted",
            EventKind::Rows(_) => "Rows",
            EventKind::Notice(_) => "Notice",
            EventKind::ResultDone { .. } => "ResultDone",
            EventKind::Catalog(_) => "Catalog",
            EventKind::Committed { .. } => "Committed",
            EventKind::CommitStopped { .. } => "CommitStopped",
            EventKind::TxState { .. } => "TxState",
            EventKind::SchemaChanged => "SchemaChanged",
            EventKind::Paused { .. } => "Paused",
            EventKind::Progress { .. } => "Progress",
            EventKind::Counted { .. } => "Counted",
            EventKind::Imported { .. } => "Imported",
            EventKind::ImportStopped { .. } => "ImportStopped",
            EventKind::Disconnected { .. } => "Disconnected",
            EventKind::Finished => "Finished",
            EventKind::Failed(_) => "Failed",
        })
        .collect()
}

/// No secrets: for the real-driver tests.
pub struct NoSecrets;

impl SecretSource for NoSecrets {
    fn secret(&self, _: &ConnectionConfig, _: SecretFor) -> Result<Option<Secret>, DbError> {
        Ok(None)
    }
}

/// A connected service on a fresh SQLite file holding
/// `t (id integer PRIMARY KEY, name text NOT NULL)`, with `startup_sql`.
pub fn on_sqlite_with(
    startup_sql: Option<&str>,
    test: impl AsyncFnOnce(
        &SessionService,
        &EventRx,
        rt_service::ConnectionHandle,
        &rt_testutil::TestDb,
    ),
) {
    let db = rt_testutil::sqlite();
    db.exec("CREATE TABLE t (id integer PRIMARY KEY, name text NOT NULL)")
        .unwrap();
    let (service, events) = SessionService::new(
        Arc::new(rt_service::Drivers::default()),
        Arc::new(NoSecrets),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let c = service.connect(ConnectionConfig {
            engine: Engine::Sqlite,
            endpoint: Endpoint::File(db.name.clone().into()),
            startup_sql: startup_sql.map(str::to_string),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
            ..config()
        });
        assert_eq!(
            until_end(&events, c.job).await.last(),
            Some(&EventKind::Finished)
        );
        test(&service, &events, c.connection, &db).await;
    });
}

pub fn on_sqlite(
    test: impl AsyncFnOnce(
        &SessionService,
        &EventRx,
        rt_service::ConnectionHandle,
        &rt_testutil::TestDb,
    ),
) {
    on_sqlite_with(None, test);
}
