//! `SessionService`: the one API the UI calls. Everything runs on its own
//! runtime and answers through events.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rt_core::{CatalogData, CatalogRequest, ConnectionConfig, DbError, TableKind, TableRef};
use tokio::sync::mpsc;

use crate::events::{ConnectionHandle, Event, EventKind, EventRx, JobId, SessionId};
use crate::jobs::{Job, JobState, Queued, RowGate, Shared, Worker, emit};
use crate::log::{LogEntry, QueryLog};
use crate::schema_cache::SchemaCache;
use crate::sessions::{Connector, Opener, SecretSource};
use crate::tunnels::Tunnels;

/// Events held for a UI that is busy; a job waits (and so its driver read
/// pauses) rather than buffer more.
const EVENT_CHANNEL: usize = 64;

/// What `connect` returns: the connection, its metadata session, and the job
/// opening it (its `Connected` or `Failed` event tells the outcome).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Connecting {
    pub connection: ConnectionHandle,
    pub metadata: SessionId,
    pub job: JobId,
}

#[derive(Default)]
struct Registry {
    connections: HashMap<ConnectionHandle, ConnectionConfig>,
    metadata: HashMap<ConnectionHandle, SessionId>,
    sessions: HashMap<SessionId, (ConnectionHandle, mpsc::UnboundedSender<Queued>)>,
    /// Retired one-job sessions (export, import) whose job may still run:
    /// closing their connection stops it.
    retired: HashMap<SessionId, ConnectionHandle>,
}

pub struct SessionService {
    runtime: tokio::runtime::Runtime,
    events: async_channel::Sender<Event>,
    registry: Mutex<Registry>,
    shared: Arc<Shared>,
    cache: Arc<SchemaCache>,
    log: Arc<QueryLog>,
    audit: Arc<crate::audit::AuditLog>,
    connector: Arc<dyn Connector>,
    secrets: Arc<dyn SecretSource>,
    tunnels: Arc<Tunnels>,
    next_id: AtomicU64,
}

impl SessionService {
    /// The service and the one receiver of its events. `connector` is
    /// [`crate::Drivers`] in the app.
    pub fn new(
        connector: Arc<dyn Connector>,
        secrets: Arc<dyn SecretSource>,
    ) -> Result<(SessionService, EventRx), DbError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("rt-service")
            .enable_all()
            .build()
            .map_err(|e| DbError::other(format!("could not start the service runtime: {e}")))?;
        let (events, rx) = async_channel::bounded(EVENT_CHANNEL);
        Ok((
            SessionService {
                runtime,
                events,
                registry: Mutex::default(),
                shared: Arc::default(),
                cache: Arc::default(),
                log: Arc::default(),
                audit: Arc::default(),
                connector,
                secrets,
                tunnels: Arc::default(),
                next_id: AtomicU64::new(1),
            },
            rx,
        ))
    }

    /// Opens a connection: its metadata session, connected right away.
    pub fn connect(&self, cfg: ConnectionConfig) -> Connecting {
        let connection = ConnectionHandle(self.next());
        self.lock_registry().connections.insert(connection, cfg);
        let metadata = self.open_session(connection);
        self.lock_registry().metadata.insert(connection, metadata);
        let job = self.submit(metadata, Job::Connect);
        Connecting {
            connection,
            metadata,
            job,
        }
    }

    /// A new session on `connection` (an object tab's), opened by its first
    /// job. On an unknown or closed connection, its jobs fail `ConnectionLost`.
    pub fn open_session(&self, connection: ConnectionHandle) -> SessionId {
        let id = SessionId(self.next());
        let mut registry = self.lock_registry();
        let Some(cfg) = registry.connections.get(&connection).cloned() else {
            return id;
        };
        let worker = Worker::new(
            Opener {
                cfg,
                connector: self.connector.clone(),
                secrets: self.secrets.clone(),
                tunnels: self.tunnels.clone(),
                log: self.log.clone(),
                audit: self.audit.clone(),
                connection,
            },
            self.events.clone(),
            self.shared.clone(),
            self.cache.clone(),
        );
        let (queue, incoming) = mpsc::unbounded_channel();
        self.runtime.spawn(worker.run(incoming));
        registry.sessions.insert(id, (connection, queue));
        id
    }

    /// Closes a session once its queued jobs are done; `stop_closed` says
    /// which are stopped instead.
    pub fn close_session(&self, session: SessionId) {
        self.retire(session);
        self.stop_closed(&[session]);
    }

    /// Closes a one-job session (export, import) once that job is done:
    /// the job itself may still ask, the user hasn't closed anything.
    fn retire(&self, session: SessionId) {
        let running: Vec<SessionId> = self.shared.jobs().values().map(|j| j.session).collect();
        let mut registry = self.lock_registry();
        if let Some((connection, _)) = registry.sessions.remove(&session) {
            registry.retired.retain(|s, _| running.contains(s));
            registry.retired.insert(session, connection);
        }
    }

    /// Closes the connection and all its sessions, as `close_session` does.
    pub fn close_connection(&self, connection: ConnectionHandle) {
        let (closed, retired): (Vec<SessionId>, Vec<SessionId>) = {
            let mut registry = self.lock_registry();
            registry.connections.remove(&connection);
            registry.metadata.remove(&connection);
            let closed: Vec<SessionId> = registry
                .sessions
                .iter()
                .filter(|(_, (c, _))| *c == connection)
                .map(|(s, _)| *s)
                .collect();
            registry.sessions.retain(|_, (c, _)| *c != connection);
            let retired: Vec<SessionId> = registry
                .retired
                .iter()
                .filter(|(_, c)| **c == connection)
                .map(|(s, _)| *s)
                .collect();
            registry.retired.retain(|_, c| *c != connection);
            (closed, retired)
        };
        self.cache.forget(connection);
        self.stop_closed(&closed);
        // An export or import of the connection stops (an import rolls
        // back): its connection is gone.
        let jobs: Vec<JobId> = (self.shared.jobs().iter())
            .filter(|(_, j)| retired.contains(&j.session))
            .map(|(id, _)| *id)
            .collect();
        for job in jobs {
            self.cancel(job);
        }
    }

    /// Stops what the closed `sessions` can't finish: capped jobs (their
    /// rows have nowhere to go, and one paused at its cap would never end)
    /// and jobs waiting for a confirmation no one will give. The others
    /// run, but are kept from asking.
    fn stop_closed(&self, sessions: &[SessionId]) {
        let jobs: Vec<JobId> = {
            let mut all = self.shared.jobs();
            all.iter_mut()
                .filter(|(_, s)| sessions.contains(&s.session))
                .filter_map(|(id, s)| {
                    s.closing = true;
                    (s.capped || s.answer.is_some()).then_some(*id)
                })
                .collect()
        };
        for job in jobs {
            self.cancel(job);
        }
    }

    /// What the catalog said about `request`, if it has been loaded since the
    /// last invalidation.
    pub fn cached(
        &self,
        connection: ConnectionHandle,
        request: &CatalogRequest,
    ) -> Option<CatalogData> {
        self.cache.get(connection, request)
    }

    /// Reads `request` from the catalog on the connection's metadata session
    /// (again, if cached: this is refresh). The job's `Catalog` event carries
    /// the answer, which is cached by then.
    pub fn load(&self, connection: ConnectionHandle, request: CatalogRequest) -> JobId {
        self.submit(self.metadata(connection), Job::Catalog(request))
    }

    /// The server's answer to the smallest query on `session` (a
    /// connection test).
    pub fn ping(&self, session: SessionId) -> JobId {
        let sql = rt_sql::session::ping().to_string();
        let params = Vec::new();
        self.submit(session, Job::Query { sql, params })
    }

    /// Commits or rolls back the transaction the user opened on `session`,
    /// as their own `COMMIT` or `ROLLBACK` would (gated and logged so).
    pub fn end_transaction(&self, session: SessionId, commit: bool) -> JobId {
        let sql = rt_sql::session::end_transaction(commit).to_string();
        let params = Vec::new();
        self.submit(session, Job::Query { sql, params })
    }

    /// Runs `read` on the connection's metadata session (`Job::Read`): a
    /// cut cell's full value by row key, or a delete's reach.
    pub fn fetch(&self, connection: ConnectionHandle, read: crate::Read) -> JobId {
        self.submit(self.metadata(connection), Job::Read(read))
    }

    /// Empties or drops `table` on the connection's metadata session
    /// (`Job::Destroy`, the sidebar's): confirmed first, refused
    /// under Read only.
    pub fn destroy(
        &self,
        connection: ConnectionHandle,
        table: TableRef,
        kind: TableKind,
        op: crate::Destroy,
    ) -> JobId {
        self.submit(self.metadata(connection), Job::Destroy { table, kind, op })
    }

    /// Writes the first result of `sql` to the file at `path` (`Job::Export`),
    /// on a session of its own that closes when it ends, so a long
    /// export never holds up a tab or the sidebar.
    pub fn export(
        &self,
        connection: ConnectionHandle,
        sql: rt_sql::Sql,
        path: std::path::PathBuf,
        format: crate::formats::Format,
    ) -> JobId {
        let source = crate::Exported::Statement {
            sql: sql.text,
            params: sql.params,
        };
        self.export_from(connection, source, path, format)
    }

    /// As [`export`](Self::export), of `source`: the user's statement or a
    /// table's rows.
    pub fn export_from(
        &self,
        connection: ConnectionHandle,
        source: crate::Exported,
        path: std::path::PathBuf,
        format: crate::formats::Format,
    ) -> JobId {
        let session = self.open_session(connection);
        let job = self.submit(
            session,
            Job::Export {
                source,
                path,
                format,
            },
        );
        self.retire(session);
        job
    }

    /// Inserts a CSV file's rows into a table (`Job::Import`), on
    /// a session of its own, as [`export`](Self::export) runs.
    pub fn import(&self, connection: ConnectionHandle, plan: crate::import::Plan) -> JobId {
        let session = self.open_session(connection);
        let job = self.submit(session, Job::Import(plan));
        self.retire(session);
        job
    }

    /// Inserts a file's documents into a MongoDB collection
    /// (`Job::ImportDocuments`), on its own session.
    pub fn import_documents(
        &self,
        connection: ConnectionHandle,
        plan: crate::import::DocPlan,
    ) -> JobId {
        let session = self.open_session(connection);
        let job = self.submit(session, Job::ImportDocuments(plan));
        self.retire(session);
        job
    }

    /// The connection's metadata session. An unknown connection gets a
    /// session id nobody holds, which fails the job.
    fn metadata(&self, connection: ConnectionHandle) -> SessionId {
        let metadata = self.lock_registry().metadata.get(&connection).copied();
        metadata.unwrap_or_else(|| SessionId(self.next()))
    }

    /// Audit entries numbered past `after` (0 for all held), oldest first,
    /// with their numbers: every change a job made, for the app to store.
    pub fn audit_since(&self, after: u64) -> Vec<(u64, rt_core::AuditEntry)> {
        self.audit.since(after)
    }

    /// Query log entries newer than `after` (0 for all kept), oldest first.
    pub fn log_since(&self, after: u64) -> Vec<LogEntry> {
        self.log.since(after)
    }

    /// Drops the connection's cached catalog (the UI refreshing everything).
    pub fn invalidate(&self, connection: ConnectionHandle) {
        self.cache.invalidate(connection);
    }

    /// Queues `job` on `session`. An unknown or closed session fails the job
    /// with `ConnectionLost` (as an event, like every other outcome).
    pub fn submit(&self, session: SessionId, job: Job) -> JobId {
        self.submit_capped(session, job, u64::MAX)
    }

    /// As `submit`, the job pausing after `cap` rows (`EventKind::Paused`)
    /// with the server read paused, until [`Self::more`]; a cancel drops the
    /// rest.
    pub fn submit_capped(&self, session: SessionId, job: Job, cap: u64) -> JobId {
        let id = JobId(self.next());
        let cancelled = Arc::new(AtomicBool::new(false));
        self.shared.jobs().insert(
            id,
            JobState {
                rows: RowGate::new(cap, cancelled.clone()),
                capped: cap != u64::MAX,
                session,
                cancelled: cancelled.clone(),
                woken: Arc::new(tokio::sync::Notify::new()),
                answer: None,
                closing: false,
            },
        );
        let queued = Queued { id, job, cancelled };
        let sent = self
            .lock_registry()
            .sessions
            .get(&session)
            .map(|(_, q)| q.send(queued).is_ok())
            .unwrap_or(false);
        if !sent {
            self.shared.jobs().remove(&id);
            let events = self.events.clone();
            self.runtime.spawn(async move {
                emit(&events, id, EventKind::Failed(DbError::ConnectionLost)).await;
            });
        }
        id
    }

    /// Lets a job paused at its row cap send `rows` more (`u64::MAX`: all).
    /// Unknown or finished jobs: no-op.
    pub fn more(&self, job: JobId, rows: u64) {
        if let Some(state) = self.shared.jobs().get(&job) {
            state.rows.more(rows);
        }
    }

    /// Cancels a job: a queued one never starts; a running one is stopped
    /// through its session's cancel handle and reported `Cancelled` even if
    /// the server lets it complete (MySQL `SLEEP()`). A job still connecting
    /// is reported `Cancelled` once connected, before it runs anything.
    /// Unknown or finished jobs: no-op.
    pub fn cancel(&self, job: JobId) {
        let mut jobs = self.shared.jobs();
        let Some(state) = jobs.get_mut(&job) else {
            return;
        };
        state.cancelled.store(true, Ordering::SeqCst);
        // A job waiting on the safety gate: no answer is a no.
        state.answer = None;
        // A job paused at the row cap stops reading, and its driver stops
        // the server itself (and waits for it). A cancel request sent as
        // well could arrive after the job ends and stop the next one.
        if state.rows.is_paused() {
            state.rows.wake();
            return;
        }
        // The worker sends the request (and waits for it) while the job
        // runs; the job's own outcome reports the cancel.
        state.woken.notify_one();
    }

    /// Cancels a user statement still running after `timeout` and fails it
    /// `DbError::Timeout` (`None`, the default: no limit). Catalog reads and
    /// the app's own statements have none. Applies to statements that start
    /// after the call.
    pub fn set_query_timeout(&self, timeout: Option<std::time::Duration>) {
        self.shared.set_timeout(timeout);
    }

    /// Yes to a job's `ConfirmRequired`: it runs. Unknown jobs, or jobs not
    /// waiting: no-op.
    pub fn confirm(&self, job: JobId) {
        self.answer(job, true);
    }

    /// No to a job's `ConfirmRequired`: it fails `Cancelled` without running.
    pub fn reject(&self, job: JobId) {
        self.answer(job, false);
    }

    fn answer(&self, job: JobId, yes: bool) {
        let tx = self
            .shared
            .jobs()
            .get_mut(&job)
            .and_then(|s| s.answer.take());
        if let Some(tx) = tx {
            let _ = tx.send(yes);
        }
    }

    fn next(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn lock_registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|p| p.into_inner())
    }
}
