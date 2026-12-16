//! The app's side of `rt-service`: one `SessionService` for the app,
//! its events routed to whoever submitted the job, and "ask every time"
//! secrets asked for in a sheet.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{App, Global};
use rt_core::{ConnectionConfig, DbError, Secret, ServerInfo};
use rt_service::{Drivers, EventKind, Job, JobId, SecretFor, SecretSource, SessionService};

use crate::storage::secrets::{Prompt, Secrets};

type Routes = Rc<RefCell<HashMap<JobId, async_channel::Sender<EventKind>>>>;

pub struct Backend {
    pub service: Arc<SessionService>,
    pub drivers: Arc<Drivers>,
    /// `None` when the Keychain couldn't be opened (`secrets_error` says why).
    pub secrets: Option<Arc<Secrets>>,
    pub secrets_error: Option<String>,
    routes: Routes,
    prompts: async_channel::Receiver<PromptRequest>,
    /// The last audit entry stored.
    audit_seen: std::cell::Cell<u64>,
    /// Why the last change couldn't be recorded in the audit log; shown in
    /// the Audit Log window. The change itself stands.
    pub audit_failed: std::cell::RefCell<Option<String>>,
}

impl Global for Backend {}

impl Backend {
    /// Stores the audit entries the service recorded since the last call
    /// (`History`'s `audit` table). Without a history (tests that make
    /// none), they stay with the service.
    pub fn store_audit(cx: &App) {
        let (Some(b), Some(h)) = (
            cx.try_global::<Backend>(),
            cx.try_global::<crate::storage::history::History>(),
        ) else {
            return;
        };
        for (seq, entry) in b.service.audit_since(b.audit_seen.get()) {
            b.audit_seen.set(seq);
            if let Err(e) = h.add_audit(&entry) {
                tracing::warn!("couldn't record a change in the audit log: {e:#}");
                *b.audit_failed.borrow_mut() = Some(format!(
                    "Couldn't record a change on {} in the audit log: {e}",
                    entry.connection_name
                ));
            }
        }
    }
}

/// A secret the service is waiting for; answer it once (dropping it answers
/// `None`, which the connect reports as "no password given").
pub struct PromptRequest {
    pub cfg: ConnectionConfig,
    pub which: SecretFor,
    reply: async_channel::Sender<Option<Secret>>,
}

impl PromptRequest {
    /// A request and where its answer arrives (`UiPrompt`; snapshots).
    pub fn new(
        cfg: ConnectionConfig,
        which: SecretFor,
    ) -> (PromptRequest, async_channel::Receiver<Option<Secret>>) {
        let (reply, answer) = async_channel::bounded(1);
        (PromptRequest { cfg, which, reply }, answer)
    }

    pub fn answer(self, secret: Option<Secret>) {
        let _ = self.reply.try_send(secret);
    }
}

/// Sends the request to the UI and waits (on the service's blocking thread).
struct UiPrompt(async_channel::Sender<PromptRequest>);

impl Prompt for UiPrompt {
    fn ask(&self, cfg: &ConnectionConfig, which: SecretFor) -> Option<Secret> {
        let (request, answer) = PromptRequest::new(cfg.clone(), which);
        self.0.send_blocking(request).ok()?;
        answer.recv_blocking().ok().flatten()
    }
}

/// Stands in for the Keychain when it couldn't be opened.
struct NoKeychain(DbError);

impl SecretSource for NoKeychain {
    fn secret(&self, _: &ConnectionConfig, _: SecretFor) -> Result<Option<Secret>, DbError> {
        Err(self.0.clone())
    }
}

impl Backend {
    /// Starts the service and routes its events; `secrets` builds the
    /// secret store around the prompt that shows the sheet.
    pub fn install(
        cx: &mut App,
        drivers: Drivers,
        secrets: impl FnOnce(Arc<dyn Prompt>) -> Result<Secrets, DbError>,
    ) -> Result<(), DbError> {
        let (ask, prompts) = async_channel::unbounded();
        let (secrets, secrets_error, source): (_, _, Arc<dyn SecretSource>) =
            match secrets(Arc::new(UiPrompt(ask))) {
                Ok(s) => {
                    let s = Arc::new(s);
                    (Some(s.clone()), None, s)
                }
                Err(e) => (None, Some(e.to_string()), Arc::new(NoKeychain(e))),
            };
        let drivers = Arc::new(drivers);
        let (service, events) = SessionService::new(drivers.clone(), source)?;
        let routes = Routes::default();
        let pump = routes.clone();
        cx.spawn(async move |cx| {
            while let Ok(ev) = events.recv().await {
                let done = matches!(ev.kind, EventKind::Finished | EventKind::Failed(_));
                {
                    let mut routes = pump.borrow_mut();
                    if let Some(tx) = routes.get(&ev.job) {
                        let _ = tx.try_send(ev.kind);
                    }
                    if done {
                        routes.remove(&ev.job);
                    }
                }
                // A job's audit entry is recorded before its last event.
                if done {
                    cx.update(|cx| Backend::store_audit(cx));
                }
            }
        })
        .detach();
        cx.set_global(Backend {
            service: Arc::new(service),
            drivers,
            secrets,
            secrets_error,
            routes,
            prompts,
            audit_seen: Default::default(),
            audit_failed: Default::default(),
        });
        Ok(())
    }

    /// The job's events from now on. Call it in the same step as `submit`:
    /// the pump runs on this thread, so nothing is missed.
    pub fn watch(&self, job: JobId) -> async_channel::Receiver<EventKind> {
        watch(&self.routes, job)
    }

    /// Reads `request` from the connection's catalog (again, if cached);
    /// the answer is the job's `Catalog` event.
    pub fn load(
        &self,
        connection: rt_service::ConnectionHandle,
        request: rt_core::CatalogRequest,
    ) -> async_channel::Receiver<EventKind> {
        let job = self.service.load(connection, request);
        self.watch(job)
    }

    /// Reads one value whole on the connection's metadata session
    /// (`Job::FetchValue`); the answer is the job's first result.
    pub fn fetch_value(
        &self,
        connection: rt_service::ConnectionHandle,
        sql: rt_sql::Sql,
    ) -> async_channel::Receiver<EventKind> {
        let job = self.service.fetch_value(connection, sql);
        self.watch(job)
    }

    /// Secrets the service is waiting for; a window shows each in a sheet.
    pub fn prompts(&self) -> async_channel::Receiver<PromptRequest> {
        self.prompts.clone()
    }

    /// Test: connects as Connect would, runs the ping and closes.
    /// The future runs on the UI thread (`cx.spawn`).
    pub fn check(
        &self,
        cfg: ConnectionConfig,
    ) -> impl Future<Output = Result<(ServerInfo, Duration), DbError>> + 'static {
        let id = cfg.id;
        let secrets = self.secrets.clone();
        let (service, routes) = (self.service.clone(), self.routes.clone());
        let started = Instant::now();
        let c = service.connect(cfg);
        let connecting = watch(&routes, c.job);
        async move {
            let result = async {
                let server = until_done(&connecting)
                    .await?
                    .ok_or(DbError::ConnectionLost)?;
                let ping = service.submit(
                    c.metadata,
                    Job::Query {
                        sql: rt_sql::session::ping().to_string(),
                        params: Vec::new(),
                    },
                );
                until_done(&watch(&routes, ping)).await?;
                Ok((server, started.elapsed()))
            }
            .await;
            service.close_connection(c.connection);
            if let (Err(e), Some(s)) = (&result, &secrets) {
                s.after_failed_connect(id, e);
            }
            result
        }
    }
}

/// Waits for a job's end, handing `on` every event before it: `Ok` when
/// it finished, its error when it failed, `ConnectionLost` when the
/// service went away first.
pub async fn follow(
    events: &async_channel::Receiver<EventKind>,
    mut on: impl FnMut(EventKind),
) -> Result<(), DbError> {
    loop {
        match events.recv().await {
            Ok(EventKind::Finished) => return Ok(()),
            Ok(EventKind::Failed(e)) => return Err(e),
            Ok(e) => on(e),
            Err(_) => return Err(DbError::ConnectionLost),
        }
    }
}

/// A catalog job's answer.
pub async fn catalog(
    events: &async_channel::Receiver<EventKind>,
) -> Result<rt_core::CatalogData, DbError> {
    let mut data = None;
    follow(events, |e| {
        if let EventKind::Catalog(d) = e {
            data = Some(d);
        }
    })
    .await?;
    data.ok_or(DbError::ConnectionLost)
}

/// The table's schema, from a `load` of `CatalogRequest::Table`.
pub async fn table_schema(
    events: &async_channel::Receiver<EventKind>,
) -> Result<std::sync::Arc<rt_core::TableSchema>, DbError> {
    match catalog(events).await? {
        rt_core::CatalogData::Table(s) => Ok(s),
        _ => Err(DbError::ConnectionLost),
    }
}

/// A query's results, in order, and the server's notices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fetched {
    pub results: Vec<ResultSet>,
    pub notices: Vec<String>,
}

/// One statement result: its columns and rows if it returned rows (no
/// columns: it didn't), and the rows it changed if the server says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResultSet {
    pub columns: Vec<rt_core::ColumnMeta>,
    pub rows: Vec<Vec<rt_core::Value>>,
    pub affected: Option<u64>,
}

impl Fetched {
    /// The first result's rows (none: empty).
    pub fn rows(&self) -> &[Vec<rt_core::Value>] {
        self.results.first().map_or(&[], |r| &r.rows)
    }

    /// The first result (none: an empty one).
    pub fn into_first(self) -> ResultSet {
        self.results.into_iter().next().unwrap_or_default()
    }
}

/// Waits for a query job's end, keeping its results.
pub async fn fetch(events: &async_channel::Receiver<EventKind>) -> Result<Fetched, DbError> {
    fetch_with(events, |_| {}).await
}

/// As `fetch`, handing `on` every event that isn't a result or the job's
/// end: the safety gate's `ConfirmRequired` (the job waits for
/// `SessionService::confirm` or `reject`), `Connected`, `TxState` and the
/// rest. Notices are kept and handed on too.
pub async fn fetch_with(
    events: &async_channel::Receiver<EventKind>,
    on: impl FnMut(EventKind),
) -> Result<Fetched, DbError> {
    fetch_events(events, true, on).await
}

/// As `fetch_with`; unless `keep`, the results (columns, rows, each
/// result's end, notices) go to `on` as they come instead of into the
/// `Fetched`, which stays empty: a SQL tab's streamed run. A pause
/// at the row cap always goes to `on`.
pub async fn fetch_events(
    events: &async_channel::Receiver<EventKind>,
    keep: bool,
    mut on: impl FnMut(EventKind),
) -> Result<Fetched, DbError> {
    let mut out = Fetched::default();
    // The result being read: started by its columns, or by its `Done` alone.
    let mut open: Option<ResultSet> = None;
    loop {
        match events.recv().await {
            Ok(
                e @ (EventKind::ResultStarted(_)
                | EventKind::Rows(_)
                | EventKind::ResultDone { .. }
                | EventKind::Notice(_)),
            ) if !keep => on(e),
            Ok(e @ EventKind::Paused { .. }) => on(e),
            Ok(EventKind::ResultStarted(c)) => {
                open = Some(ResultSet {
                    columns: c.to_vec(),
                    ..ResultSet::default()
                });
            }
            Ok(EventKind::Rows(r)) => open.get_or_insert_default().rows.extend(r),
            Ok(EventKind::ResultDone { affected }) => {
                let mut r = open.take().unwrap_or_default();
                r.affected = affected;
                out.results.push(r);
            }
            Ok(EventKind::Notice(n)) => {
                out.notices.push(n.clone());
                on(EventKind::Notice(n));
            }
            Ok(EventKind::Failed(e)) => return Err(e),
            Ok(EventKind::Finished) => return Ok(out),
            // Everything else (the gate's question, the session opening,
            // transaction state, progress): the caller ignores what it
            // doesn't need, so nothing is dropped here unseen.
            Ok(e) => on(e),
            Err(_) => return Err(DbError::ConnectionLost),
        }
    }
}

fn watch(routes: &Routes, job: JobId) -> async_channel::Receiver<EventKind> {
    let (tx, rx) = async_channel::unbounded();
    routes.borrow_mut().insert(job, tx);
    rx
}

/// Waits for the job's end; the server it connected to, if it opened one.
pub async fn until_done(
    events: &async_channel::Receiver<EventKind>,
) -> Result<Option<ServerInfo>, DbError> {
    let mut server = None;
    follow(events, |e| {
        if let EventKind::Connected(s) = e {
            server = Some(s);
        }
    })
    .await?;
    Ok(server)
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;

    /// Runs `f` to its end; every event is queued first, so it never waits.
    fn now<T>(f: impl Future<Output = T>) -> T {
        match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(t) => t,
            Poll::Pending => panic!("waited on an empty channel"),
        }
    }

    fn queued(events: Vec<EventKind>) -> async_channel::Receiver<EventKind> {
        let (tx, rx) = async_channel::unbounded();
        for e in events {
            tx.try_send(e).unwrap();
        }
        rx
    }

    fn server() -> ServerInfo {
        ServerInfo {
            product: rt_core::Product::Postgres,
            version: rt_core::Version {
                major: 17,
                minor: 0,
                patch: 0,
            },
        }
    }

    /// Every event that isn't a result reaches `on` (the session opening
    /// was once dropped here, so a first run's clock counted the connect).
    #[test]
    fn hands_on_every_event_but_results() {
        let rx = queued(vec![
            EventKind::Started,
            EventKind::Connected(server()),
            EventKind::ResultStarted(Arc::from(Vec::new())),
            EventKind::Rows(vec![vec![rt_core::Value::Null]]),
            EventKind::ResultDone { affected: None },
            EventKind::TxState { open: true },
            EventKind::Finished,
        ]);
        let mut seen = Vec::new();
        let fetched = now(fetch_events(&rx, true, |e| seen.push(e))).unwrap();
        assert!(matches!(
            seen.as_slice(),
            [
                EventKind::Started,
                EventKind::Connected(_),
                EventKind::TxState { open: true }
            ]
        ));
        assert_eq!(fetched.rows().len(), 1);
    }

    /// Streamed (`keep` false): results go to `on` too, and a failure ends it.
    #[test]
    fn streams_results_and_stops_at_a_failure() {
        let rx = queued(vec![
            EventKind::Rows(vec![]),
            EventKind::Failed(DbError::Cancelled),
            EventKind::Finished,
        ]);
        let mut seen = Vec::new();
        let result = now(fetch_events(&rx, false, |e| seen.push(e)));
        assert!(matches!(result, Err(DbError::Cancelled)));
        assert!(matches!(seen.as_slice(), [EventKind::Rows(_)]));
    }
}
