//! Jobs: every request runs as a `Job` on one session, in submission order
//! per session, with an id, events and cancel handled the same way for all.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rt_core::{
    AuditSource, CatalogRequest, ChangeSet, Column, ConnectionConfig, DbError, TableKind, TableRef,
    Value,
};
use rt_driver::{Session, Tunnel};
use rt_sql::Dialect;
use rt_sql::classify::{StatementKind, classify_script, explain_runs, reaches_outside};
use rt_sql::dialect::DatabaseSwitch;
use rt_sql::session::TxEffect;
use rt_sql::write::{ChangeStatement, ReadBack, change_set_sql};
use tokio::sync::mpsc;

use crate::events::{ConnectionHandle, Event, EventKind, JobId};
use crate::safety::{self, Decision, Gated};
use crate::schema_cache::SchemaCache;
use crate::sessions::{
    LogTo, Opener, Sink, collect_documents, collect_rows, execute, execute_statement, run,
};

/// The review sheet's note for a revision on a standalone MongoDB server.
const STANDALONE: &str = "This server is standalone, without transactions: these changes \
     are saved one document at a time and can't be rolled back together.";

/// How often a cancelled job that still runs is cancelled again.
const RECANCEL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Opens the session if it isn't open; nothing else.
    Connect,
    /// One statement, every result streamed as events.
    Query { sql: String, params: Vec<Value> },
    /// Makes `database` the session's current one, the way the engine does it
    /// (`USE`, or a new connection); later reopens keep it.
    UseDatabase(String),
    /// Reads the catalog; the answer comes as one `Catalog` event and is
    /// cached for the connection.
    Catalog(CatalogRequest),
    /// A read built here (`Read::statement`): a page or count runs as the
    /// user's statement would, a value or reach count with its values
    /// whole (`Query` cuts text over `Value::CUT_OVER` bytes) and internal
    /// in the query log.
    Read(crate::reads::Read),
    /// A table's pending edits, issued as one revision: their
    /// statements (`change_set_sql`; `columns` are the table's, in the
    /// change set's order) are confirmed, then run in one transaction,
    /// each UPDATE and DELETE changing exactly one row, new rows read back
    /// (`Committed`). Any failure rolls it all back (`CommitStopped`).
    /// Refused while the session has a transaction the user opened.
    Commit {
        table: TableRef,
        columns: Vec<Column>,
        changes: ChangeSet,
        only_if_unchanged: bool,
    },
    /// Empties or drops `table`, a `kind` (the sidebar's):
    /// always confirmed, refused under Read only. A drop reads the catalog
    /// afresh (`SchemaChanged`).
    Destroy {
        table: TableRef,
        kind: TableKind,
        op: Destroy,
    },
    /// The first result of `source` written to the file at `path` as
    /// `format`, row batch by row batch, with `Progress` events.
    /// Gated as the same statement in `Query` would be; not under the
    /// query timeout. On failure or cancel the partial file is removed.
    Export {
        source: Exported,
        path: PathBuf,
        format: crate::formats::Format,
    },
    /// A CSV file's rows inserted into a table, one bound INSERT
    /// per row, on the job's own session: in one transaction, or committed
    /// every `batch` rows. Gated as `Gated::Import`: under Confirm writes
    /// the INSERT is shown with its placeholders after `Counted`. Sends
    /// `Progress`, then `Imported`, or `ImportStopped` and rolls the open
    /// transaction back on a failure or cancel. Not under the query
    /// timeout. Its rows are internal in the query log (one entry per row
    /// would bury the user's own statements).
    Import(crate::import::Plan),
    /// A file's documents inserted into a MongoDB collection, in order,
    /// [`DOC_BATCH`](crate::import::DOC_BATCH) to a command. Gated as an
    /// import; `Counted`, `Progress`, then `Imported`, or `ImportStopped`
    /// naming the document it stopped at and how many went in (there is
    /// no transaction: the documents before it stay).
    ImportDocuments(crate::import::DocPlan),
}

/// What [`Job::Export`] writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exported {
    /// The user's statement, as typed.
    Statement { sql: String, params: Vec<Value> },
    /// A table's rows, as browsed, unpaged.
    Table(crate::reads::Rows),
}

/// What [`Job::Destroy`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destroy {
    Truncate,
    Drop,
}

pub(crate) struct Queued {
    pub id: JobId,
    pub job: Job,
    pub cancelled: Arc<AtomicBool>,
}

/// How many rows a job may send before it pauses. While it waits,
/// it doesn't read the driver's bounded channel, so the driver blocks and
/// the server read pauses.
pub(crate) struct RowGate {
    allowed: AtomicU64,
    wake: tokio::sync::Notify,
    cancelled: Arc<AtomicBool>,
    /// Waiting at the cap: the query timeout doesn't run out meanwhile.
    paused: AtomicBool,
}

impl RowGate {
    pub fn new(cap: u64, cancelled: Arc<AtomicBool>) -> Arc<RowGate> {
        Arc::new(RowGate {
            allowed: AtomicU64::new(cap),
            wake: tokio::sync::Notify::new(),
            cancelled,
            paused: AtomicBool::new(false),
        })
    }

    pub fn allowed(&self) -> u64 {
        self.allowed.load(Ordering::SeqCst)
    }

    /// `rows` more may be sent (`u64::MAX`: all).
    pub fn more(&self, rows: u64) {
        let _ = self
            .allowed
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |a| {
                Some(a.saturating_add(rows))
            });
        self.wake.notify_one();
    }

    /// Wakes a paused job to see its cancel.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Waits until more than `sent` rows are allowed: `true`; or the job is
    /// cancelled: `false`.
    pub async fn wait(&self, sent: u64) -> bool {
        self.paused.store(true, Ordering::SeqCst);
        let go = loop {
            if self.cancelled.load(Ordering::SeqCst) {
                break false;
            }
            if self.allowed() > sent {
                break true;
            }
            // `notify_one` keeps a permit when nobody waits: no lost wake.
            self.wake.notified().await;
        };
        self.paused.store(false, Ordering::SeqCst);
        go
    }
}

pub(crate) struct JobState {
    pub cancelled: Arc<AtomicBool>,
    pub rows: Arc<RowGate>,
    /// Submitted with a row cap: closing its session drops it.
    pub capped: bool,
    pub session: crate::events::SessionId,
    /// Set while the job waits for the user's answer to `ConfirmRequired`;
    /// dropped (a no) when the job is cancelled.
    pub answer: Option<tokio::sync::oneshot::Sender<bool>>,
    /// Its session was closed while it waited its turn: it runs, but never
    /// asks (no one is there to answer), so a write it would confirm fails
    /// as cancelled.
    pub closing: bool,
    /// Woken by a cancel: the worker sends the server's cancel request
    /// itself, and has its answer before the session's next job starts (a
    /// request sent from outside could arrive late and stop that one).
    pub woken: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
pub(crate) struct Shared {
    jobs: Mutex<HashMap<JobId, JobState>>,
    /// The query timeout in milliseconds; 0 is off.
    timeout_ms: AtomicU64,
}

impl Shared {
    pub fn set_timeout(&self, timeout: Option<Duration>) {
        let ms = timeout.map_or(0, |t| {
            u64::try_from(t.as_millis()).unwrap_or(u64::MAX).max(1)
        });
        self.timeout_ms.store(ms, Ordering::Relaxed);
    }

    fn timeout(&self) -> Option<Duration> {
        match self.timeout_ms.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(Duration::from_millis(ms)),
        }
    }

    /// A poisoned lock means a panic elsewhere; the map itself is still sound.
    pub fn jobs(&self) -> MutexGuard<'_, HashMap<JobId, JobState>> {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub(crate) async fn emit(events: &async_channel::Sender<Event>, job: JobId, kind: EventKind) {
    // No receiver: the UI is gone and nobody is listening.
    let _ = events.send(Event { job, kind }).await;
}

/// One session's state.
enum Slot {
    /// Not opened yet, lost (the next job reconnects), or closed for a
    /// reconnecting database switch.
    Closed,
    Open {
        session: Box<dyn Session>,
        /// Dropped with the session: the tunnel closes after its last session.
        _tunnel: Option<Arc<dyn Tunnel>>,
    },
}

/// What runs on the session, in its own task.
enum Work {
    Statement {
        sql: String,
        params: Vec<Value>,
        /// Sent by the app, not the user (`USE`): flagged in the query log.
        internal: bool,
        /// Long text is cut (`Value::cut`).
        cut: bool,
        /// Run inside the dialect's read-only transaction (Read-only safe
        /// mode), unless a transaction is already open.
        read_only: bool,
    },
    Catalog(CatalogRequest),
    /// A MongoDB command that reads (`Job::Read` of a collection).
    Document {
        command: rt_core::MongoCommand,
        /// As `Statement`'s.
        internal: bool,
        cut: bool,
        /// It may change collections or indexes: the cached catalog is
        /// dropped after it (`SchemaChanged`).
        schema: bool,
    },
    /// `Job::ImportDocuments`, after its gate.
    DocImport(crate::import::DocPlan),
    /// An export on a document session: `command`'s documents to `path`.
    DocExport {
        command: rt_core::MongoCommand,
        path: PathBuf,
        format: crate::formats::Format,
    },
    /// A revision's statements, in one transaction (`Job::Commit`).
    Commit(Vec<ChangeStatement>),
    /// A revision of documents: in one transaction where the server has
    /// them (`transactions`), else one document at a time. `names` are the
    /// grid's fields, for the new documents read back.
    DocCommit {
        commands: Vec<rt_nosql::write::DocChange>,
        names: Vec<String>,
        transactions: bool,
    },
    Export {
        sql: String,
        params: Vec<Value>,
        read_only: bool,
        path: PathBuf,
        format: crate::formats::Format,
    },
    Import(crate::import::Plan),
}

/// What the task needs to report: cloned into it.
#[derive(Clone)]
struct Out {
    events: async_channel::Sender<Event>,
    id: JobId,
    rows: Arc<RowGate>,
    connection: ConnectionHandle,
    cache: Arc<SchemaCache>,
    log: LogTo,
    /// A committed revision's rows as read back, for its audit entry.
    inserted: Arc<Mutex<Vec<Vec<Value>>>>,
}

/// Runs one session's jobs in order, opening the session for the first one.
/// Each job runs in its own task, so a panic in a driver fails that job only.
/// A job that loses the connection (or panics) closes the session with a
/// `Disconnected` event; the next job opens a new one. An open transaction is
/// lost with it and never replayed: the event says whether there was one.
pub(crate) struct Worker {
    opener: Opener,
    events: async_channel::Sender<Event>,
    shared: Arc<Shared>,
    cache: Arc<SchemaCache>,
    slot: Slot,
    /// The transaction status from the statements run, for drivers that
    /// don't report it (`Session::in_transaction` is `None`: Postgres).
    tracked_transaction: bool,
    /// The job's change, recorded in the audit log when it ends.
    pending: Option<crate::audit::Pending>,
    inserted: Arc<Mutex<Vec<Vec<Value>>>>,
}

impl Worker {
    pub fn new(
        opener: Opener,
        events: async_channel::Sender<Event>,
        shared: Arc<Shared>,
        cache: Arc<SchemaCache>,
    ) -> Worker {
        Worker {
            opener,
            events,
            shared,
            cache,
            slot: Slot::Closed,
            tracked_transaction: false,
            pending: None,
            inserted: Arc::default(),
        }
    }

    pub async fn run(mut self, mut incoming: mpsc::UnboundedReceiver<Queued>) {
        while let Some(Queued { id, job, cancelled }) = incoming.recv().await {
            let outcome = if cancelled.load(Ordering::SeqCst) {
                EventKind::Failed(DbError::Cancelled)
            } else {
                emit(&self.events, id, EventKind::Started).await;
                let written = written_when_ok(&job);
                // A panic here, outside the job's own task, would end the
                // worker and leave every later job of the session waiting:
                // it fails the job and closes the
                // session instead.
                let stepped = CatchPanic(Box::pin(self.step(job, id, &cancelled))).await;
                let stepped = match stepped {
                    Some(r) => r,
                    None => {
                        let in_transaction = self.tracked_transaction;
                        self.slot = Slot::Closed;
                        self.tracked_transaction = false;
                        emit(&self.events, id, EventKind::Disconnected { in_transaction }).await;
                        Err(DbError::other(
                            "internal error: the job panicked; the session was closed",
                        ))
                    }
                };
                match stepped {
                    // A revision or import that committed stays committed:
                    // a cancel that came too late doesn't undo it, and the
                    // app mustn't keep its lines to issue them again.
                    Ok(()) if written => EventKind::Finished,
                    _ if cancelled.load(Ordering::SeqCst) => EventKind::Failed(DbError::Cancelled),
                    Ok(()) => EventKind::Finished,
                    Err(e) => EventKind::Failed(e),
                }
            };
            self.audit(id, &outcome);
            self.shared.jobs().remove(&id);
            emit(&self.events, id, outcome).await;
        }
    }

    /// Records the job's change, if it was one and ran any statement.
    fn audit(&mut self, id: JobId, outcome: &EventKind) {
        let inserted = self.inserted_take();
        let Some(p) = self.pending.take() else {
            return;
        };
        let lines = self.opener.log.of_job(id);
        if lines.is_empty() {
            return;
        }
        let result = match outcome {
            EventKind::Failed(e) => Err(e.clone()),
            _ => Ok(()),
        };
        let in_transaction = match &self.slot {
            Slot::Open { session, .. } => self.in_transaction(session.as_ref()),
            Slot::Closed => false,
        };
        let d = p.dialect;
        let entry = crate::audit::entry(
            p,
            &self.opener.cfg,
            d.as_ref(),
            &lines,
            &result,
            in_transaction,
            &inserted,
        );
        self.opener.audit.record(entry);
    }

    fn inserted_take(&self) -> Vec<Vec<Value>> {
        std::mem::take(&mut *self.inserted.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// One started job: open the session if needed, then do the job.
    /// (`CatchPanic` around it.)
    async fn step(&mut self, job: Job, id: JobId, cancelled: &AtomicBool) -> Result<(), DbError> {
        if matches!(self.slot, Slot::Closed) {
            self.open(id).await?;
        }
        let Slot::Open { session, .. } = &self.slot else {
            return Err(DbError::ConnectionLost);
        };
        let info = *session.server();
        let Some(d) = Dialect::for_server(&info) else {
            let work = match job {
                Job::Commit {
                    table,
                    columns,
                    changes,
                    only_if_unchanged,
                } => {
                    let revision = (table, columns, changes, only_if_unchanged);
                    self.document_commit(&info, revision, id, cancelled).await?
                }
                Job::Query { sql, .. } => self.document_query(&info, sql, id, cancelled).await?,
                Job::ImportDocuments(plan) => {
                    self.document_import(&info, plan, id, cancelled).await?
                }
                Job::Destroy { table, op, .. } => {
                    self.document_destroy(&info, table, op, id, cancelled)
                        .await?
                }
                job => self.document_work(job, &info)?,
            };
            return match work {
                Some(work) => self.run_work(work, id, cancelled).await,
                None => Ok(()),
            };
        };
        let work = match job {
            Job::Connect => return Ok(()),
            Job::Query { sql, params } => {
                let fields = (&*self.shared, &self.events, &self.opener.cfg);
                let read_only = Self::gate(fields, &d, &sql, id, cancelled).await?;
                let kind = classify_script(&d, &sql);
                let ends = matches!(
                    rt_sql::session::script_transaction_effect(&d, &sql),
                    Some(TxEffect::Commit | TxEffect::Rollback)
                );
                if !kind.is_read() && (kind != StatementKind::Transaction || ends) {
                    let gated = Gated::Statement {
                        kind,
                        analyze: explain_runs(&d, &sql),
                        outside: reaches_outside(&d, &sql),
                        destroys: false,
                    };
                    let server = &info;
                    let mut p = self.pending(Some(d), server, AuditSource::Sql, None, gated);
                    if self.opener.cfg.keep_audit_values {
                        p.values.push((sql.clone(), params.clone()));
                    }
                    self.pending = Some(p);
                }
                Work::Statement {
                    sql,
                    params,
                    internal: false,
                    cut: true,
                    read_only,
                }
            }
            Job::Read(read) => {
                let rt_core::Statement::Sql { text: sql, params } = read.statement(&info)? else {
                    return Err(DbError::other("a read was built for another engine"));
                };
                // Built by rt-sql as a SELECT; checked all the same, so no
                // write gets past the gate this way.
                if classify_script(&d, &sql) != StatementKind::Read {
                    return Err(DbError::other("a read was built that may write"));
                }
                if read.internal() {
                    Work::Statement {
                        sql,
                        params,
                        internal: true,
                        cut: false,
                        read_only: false,
                    }
                } else {
                    let fields = (&*self.shared, &self.events, &self.opener.cfg);
                    let read_only = Self::gate(fields, &d, &sql, id, cancelled).await?;
                    Work::Statement {
                        sql,
                        params,
                        internal: false,
                        cut: true,
                        read_only,
                    }
                }
            }
            Job::Catalog(request) => Work::Catalog(request),
            Job::Commit {
                table,
                columns,
                changes,
                only_if_unchanged,
            } => {
                // Its BEGIN would nest in (or end) the user's transaction.
                if self.in_transaction(session.as_ref()) {
                    return Err(DbError::other(
                        "a transaction is open on this tab: commit or roll it back \
                                  before issuing edits",
                    ));
                }
                let statements = change_set_sql(&d, &table, &columns, &changes, only_if_unchanged)
                    .map_err(|e| DbError::other(e.to_string()))?;
                if statements.is_empty() {
                    let inserted = Vec::new();
                    emit(&self.events, id, EventKind::Committed { inserted }).await;
                    return Ok(());
                }
                match decided(&self.opener.cfg, Gated::Commit)? {
                    Decision::Refuse | Decision::Run | Decision::RunReadOnly => {}
                    Decision::Confirm | Decision::ConfirmTyped => {
                        let shown = statements.iter().map(|s| s.sql.text.clone()).collect();
                        ask(&self.shared, &self.events, id, shown, None, None, cancelled).await?;
                    }
                }
                let server = &info;
                let gated = Gated::Commit;
                let mut p =
                    self.pending(Some(d), server, AuditSource::Revision, Some(table), gated);
                if self.opener.cfg.keep_audit_values {
                    p.values = statements
                        .iter()
                        .map(|s| (s.sql.text.clone(), s.sql.params.clone()))
                        .collect();
                    p.revision = Some((columns, changes));
                }
                self.pending = Some(p);
                Work::Commit(statements)
            }
            Job::Export {
                source,
                path,
                format,
            } => {
                let (sql, params) = match source {
                    Exported::Statement { sql, params } => (sql, params),
                    Exported::Table(rows) => match rows.statement(&info)? {
                        rt_core::Statement::Sql { text, params } => (text, params),
                        rt_core::Statement::Mongo(_) => {
                            return Err(DbError::other("a read was built for another engine"));
                        }
                    },
                };
                let fields = (&*self.shared, &self.events, &self.opener.cfg);
                let read_only = Self::gate(fields, &d, &sql, id, cancelled).await?;
                Work::Export {
                    sql,
                    params,
                    read_only,
                    path,
                    format,
                }
            }
            Job::ImportDocuments(_) => {
                return Err(DbError::other("documents go into a MongoDB collection"));
            }
            Job::Import(plan) => {
                let decision = decided(&self.opener.cfg, Gated::Import)?;
                let unreadable = |e: crate::import::ReadError| {
                    DbError::other(format!("couldn't read {}: {e}", plan.path.display()))
                };
                let counting = plan.clone();
                let rows = tokio::task::spawn_blocking(move || counting.count())
                    .await
                    .map_err(|_| {
                        DbError::other("internal error: counting the file's rows stopped")
                    })?
                    .map_err(unreadable)?;
                emit(&self.events, id, EventKind::Counted { rows }).await;
                if matches!(decision, Decision::Confirm | Decision::ConfirmTyped) {
                    // Then, before the COMMIT, the sequences it moves
                    // (Postgres): every statement it runs, shown.
                    let mut shown = vec![crate::import::template(&d, &plan)?];
                    shown.extend(rt_sql::write::sequence_catch_up(
                        &d,
                        &plan.table,
                        &plan.columns,
                    ));
                    ask(&self.shared, &self.events, id, shown, None, None, cancelled).await?;
                }
                let (server, table) = (&info, Some(plan.table.clone()));
                let p = self.pending(Some(d), server, AuditSource::Import, table, Gated::Import);
                self.pending = Some(p);
                Work::Import(plan)
            }
            Job::Destroy { table, kind, op } => {
                let sql = match op {
                    Destroy::Truncate => rt_sql::ddl::truncate(&d, &table),
                    Destroy::Drop => rt_sql::ddl::drop(&d, &table, kind),
                };
                match decided(&self.opener.cfg, Gated::TruncateDrop)? {
                    // The gate never runs one unasked; were it to say so,
                    // it is asked all the same.
                    Decision::Refuse
                    | Decision::Run
                    | Decision::RunReadOnly
                    | Decision::Confirm => {
                        let asked = vec![sql.clone()];
                        ask(&self.shared, &self.events, id, asked, None, None, cancelled).await?;
                    }
                    Decision::ConfirmTyped => {
                        let (asked, typed) = (vec![sql.clone()], Some(table.name.clone()));
                        ask(
                            &self.shared,
                            &self.events,
                            id,
                            asked,
                            typed,
                            None,
                            cancelled,
                        )
                        .await?;
                    }
                }
                let source = match op {
                    Destroy::Truncate => AuditSource::Truncate,
                    Destroy::Drop => AuditSource::Drop,
                };
                let server = &info;
                let gated = Gated::TruncateDrop;
                let mut p = self.pending(Some(d), server, source, Some(table), gated);
                // Always asked.
                p.confirmed = true;
                self.pending = Some(p);
                Work::Statement {
                    sql,
                    params: vec![],
                    internal: false,
                    cut: true,
                    read_only: false,
                }
            }
            Job::UseDatabase(database) => match d.database_switch {
                DatabaseSwitch::UseStatement => {
                    let sql = rt_sql::session::use_database(&d, &database)
                        .ok_or(DbError::ConnectionLost)?;
                    let work = Work::Statement {
                        sql,
                        params: vec![],
                        internal: true,
                        cut: true,
                        read_only: false,
                    };
                    self.run_work(work, id, cancelled).await?;
                    self.opener.cfg.database = Some(database);
                    return Ok(());
                }
                DatabaseSwitch::Reconnect => {
                    // Connecting again would end the user's transaction
                    // unasked: refused, as a revision is.
                    if self.in_transaction(session.as_ref()) {
                        return Err(DbError::other(
                            "a transaction is open on this tab: commit or roll it back \
                                      before switching database",
                        ));
                    }
                    let previous = self.opener.cfg.database.replace(database);
                    // The old session (and its tunnel lease) closes once the
                    // new one is open, so the tunnel isn't torn down between.
                    let _old = std::mem::replace(&mut self.slot, Slot::Closed);
                    let opened = self.open(id).await;
                    if opened.is_err() {
                        // Keep the database that worked for the next open.
                        self.opener.cfg.database = previous;
                    }
                    return opened;
                }
                DatabaseSwitch::Attached => {
                    return Err(DbError::other(
                        "SQLite has one database per file; attached ones are schemas",
                    ));
                }
            },
        };
        self.run_work(work, id, cancelled).await
    }

    /// A job on a document session (MongoDB): what it runs, if anything.
    /// Its reads are `find` and `count` commands, which change nothing.
    fn document_work(
        &mut self,
        job: Job,
        server: &rt_core::ServerInfo,
    ) -> Result<Option<Work>, DbError> {
        Ok(match job {
            Job::Connect => None,
            Job::Read(read) => {
                let rt_core::Statement::Mongo(command) = read.statement(server)? else {
                    return Err(DbError::other("a read was built for another engine"));
                };
                let internal = read.internal();
                Some(Work::Document {
                    command,
                    internal,
                    cut: !internal,
                    schema: false,
                })
            }
            Job::Catalog(request) => Some(Work::Catalog(request)),
            // Every command names its database: nothing to tell the server.
            Job::UseDatabase(database) => {
                self.opener.cfg.database = Some(database);
                None
            }
            Job::Commit { .. } => return Err(DbError::other("a revision reached the wrong step")),
            Job::Query { .. } => return Err(DbError::other("a query reached the wrong step")),
            Job::Export {
                source,
                path,
                format,
            } => {
                let command = match source {
                    // JSON keeps each document whole; CSV takes the
                    // fields of the first documents read.
                    Exported::Table(rows) => match format {
                        crate::formats::Format::Json | crate::formats::Format::JsonLines => {
                            rt_nosql::browse::whole(&rows.table, &rows.filters, &rows.sort)?
                        }
                        _ => rt_nosql::browse::rows(&rows.table, &rows.filters, &rows.sort)?,
                    },
                    Exported::Statement { sql, .. } => {
                        let database = self.opener.cfg.database.clone().unwrap_or_default();
                        let call = rt_nosql::shell::parse(&sql, &database)?;
                        if !call.kind.is_read() {
                            return Err(DbError::other("only a read is exported"));
                        }
                        call.command
                    }
                };
                Some(Work::DocExport {
                    command,
                    path,
                    format,
                })
            }
            Job::ImportDocuments(_) => {
                return Err(DbError::other("an import reached the wrong step"));
            }
            Job::Import(_) => {
                return Err(DbError::other(format!(
                    "{} takes documents: JSON, JSON Lines or CSV",
                    server.product.name()
                )));
            }
            Job::Destroy { .. } => {
                return Err(DbError::other("a drop reached the wrong step"));
            }
        })
    }

    /// Truncate… (every document deleted) or Drop… of a collection or
    /// view: always asked, the name typed where truncate and drop ask for
    /// it, as on a table.
    async fn document_destroy(
        &mut self,
        server: &rt_core::ServerInfo,
        table: rt_core::TableRef,
        op: Destroy,
        id: JobId,
        cancelled: &AtomicBool,
    ) -> Result<Option<Work>, DbError> {
        let command = match op {
            Destroy::Truncate => rt_nosql::write::delete_all(&table)?,
            Destroy::Drop => rt_nosql::write::drop(&table)?,
        };
        let typed = match decided(&self.opener.cfg, Gated::TruncateDrop)? {
            Decision::ConfirmTyped => Some(table.name.clone()),
            _ => None,
        };
        let asked = vec![command.text()];
        ask(
            &self.shared,
            &self.events,
            id,
            asked,
            typed,
            None,
            cancelled,
        )
        .await?;
        let source = match op {
            Destroy::Truncate => AuditSource::Truncate,
            Destroy::Drop => AuditSource::Drop,
        };
        let mut p = self.pending(None, server, source, Some(table), Gated::TruncateDrop);
        // Always asked.
        p.confirmed = true;
        self.pending = Some(p);
        Ok(Some(Work::Document {
            command,
            internal: false,
            cut: true,
            schema: op == Destroy::Drop,
        }))
    }

    /// `Job::ImportDocuments`' gate: the file's documents counted, then
    /// asked about as an import is.
    async fn document_import(
        &mut self,
        server: &rt_core::ServerInfo,
        plan: crate::import::DocPlan,
        id: JobId,
        cancelled: &AtomicBool,
    ) -> Result<Option<Work>, DbError> {
        let decision = decided(&self.opener.cfg, Gated::Import)?;
        let counting = plan.clone();
        let rows = tokio::task::spawn_blocking(move || counting.count())
            .await
            .map_err(|_| DbError::other("internal error: counting the documents stopped"))?
            .map_err(|e| DbError::other(format!("couldn't read {}: {e}", plan.path.display())))?;
        emit(&self.events, id, EventKind::Counted { rows }).await;
        if matches!(decision, Decision::Confirm | Decision::ConfirmTyped) {
            let shown = vec![rt_nosql::write::insert_many_shown(
                &plan.collection,
                crate::import::DOC_BATCH,
            )?];
            ask(&self.shared, &self.events, id, shown, None, None, cancelled).await?;
        }
        let table = Some(plan.collection.clone());
        let p = self.pending(None, server, AuditSource::Import, table, Gated::Import);
        self.pending = Some(p);
        Ok(Some(Work::DocImport(plan)))
    }

    /// A statement of the query tab on a document session: the shell call
    /// as its command (`rt_nosql::shell`), through the gate as a statement
    /// of its kind; dropping a collection or a database, or an admin
    /// command, is asked about in every mode but Read only.
    async fn document_query(
        &mut self,
        server: &rt_core::ServerInfo,
        text: String,
        id: JobId,
        cancelled: &AtomicBool,
    ) -> Result<Option<Work>, DbError> {
        let database = self.opener.cfg.database.clone().ok_or_else(|| {
            DbError::other("pick a database first: the statement runs in the one shown")
        })?;
        let call = rt_nosql::shell::parse(&text, &database)?;
        let gated = Gated::Statement {
            kind: call.kind,
            analyze: false,
            outside: false,
            destroys: call.destroys,
        };
        match decided(&self.opener.cfg, gated)? {
            Decision::Refuse | Decision::Run | Decision::RunReadOnly => {}
            Decision::Confirm | Decision::ConfirmTyped => {
                let shown = vec![call.command.text()];
                ask(&self.shared, &self.events, id, shown, None, None, cancelled).await?;
            }
        }
        if !call.kind.is_read() {
            let mut p = self.pending(None, server, AuditSource::Sql, None, gated);
            if self.opener.cfg.keep_audit_values {
                p.values.push(call.command.logged());
            }
            self.pending = Some(p);
        }
        Ok(Some(Work::Document {
            command: call.command,
            internal: false,
            cut: true,
            // A write may make a collection (an insert or upsert into a new
            // one, `$out`, `$merge`): the catalog is read again after any.
            schema: !call.kind.is_read(),
        }))
    }

    /// A revision of a collection's documents (`Job::Commit` on a
    /// document session): its commands, confirmed with the note that a
    /// standalone server can't roll them back together.
    async fn document_commit(
        &mut self,
        server: &rt_core::ServerInfo,
        (table, columns, changes, only_if_unchanged): (TableRef, Vec<Column>, ChangeSet, bool),
        id: JobId,
        cancelled: &AtomicBool,
    ) -> Result<Option<Work>, DbError> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let commands = rt_nosql::write::change_set(&table, &names, &changes, only_if_unchanged)?;
        if commands.is_empty() {
            let inserted = Vec::new();
            emit(&self.events, id, EventKind::Committed { inserted }).await;
            return Ok(None);
        }
        let log = LogTo {
            log: self.opener.log.clone(),
            connection: self.opener.connection,
            job: id,
            internal: true,
        };
        let Slot::Open { session, .. } = &mut self.slot else {
            return Err(DbError::ConnectionLost);
        };
        let hello = collect_documents(session.as_mut(), rt_nosql::write::hello(), &log).await?;
        let transactions = hello.first().is_some_and(rt_nosql::write::transactions);
        match decided(&self.opener.cfg, Gated::Commit)? {
            Decision::Refuse | Decision::Run | Decision::RunReadOnly => {}
            Decision::Confirm | Decision::ConfirmTyped => {
                let shown = commands.iter().map(|c| c.command.text()).collect();
                let note = (!transactions).then(|| STANDALONE.to_string());
                ask(&self.shared, &self.events, id, shown, None, note, cancelled).await?;
            }
        }
        let gated = Gated::Commit;
        let mut p = self.pending(None, server, AuditSource::Revision, Some(table), gated);
        if self.opener.cfg.keep_audit_values {
            p.values = commands.iter().map(|c| c.command.logged()).collect();
            p.revision = Some((columns, changes));
        }
        self.pending = Some(p);
        Ok(Some(Work::DocCommit {
            commands,
            names,
            transactions,
        }))
    }

    /// A change about to run, for the audit log: confirmed where the gate
    /// asks for `gated` (it was asked, and said yes, to get here).
    fn pending(
        &self,
        d: Option<Dialect>,
        server: &rt_core::ServerInfo,
        source: AuditSource,
        table: Option<TableRef>,
        gated: Gated,
    ) -> crate::audit::Pending {
        let confirmed = matches!(
            decided(&self.opener.cfg, gated),
            Ok(Decision::Confirm | Decision::ConfirmTyped)
        );
        let v = server.version;
        let server = format!("{} {}.{}", server.product.name(), v.major, v.minor);
        crate::audit::Pending::new(source, table, confirmed, d, server)
    }

    /// The user's statement through the gate (`Job::Query`, `Job::Export`):
    /// asked about where it says so; whether to run it read-only.
    /// (An associated fn of the fields: `&self` would hold the session,
    /// which isn't `Sync`, across the wait.)
    async fn gate(
        (shared, events, cfg): (&Shared, &async_channel::Sender<Event>, &ConnectionConfig),
        d: &Dialect,
        sql: &str,
        id: JobId,
        cancelled: &AtomicBool,
    ) -> Result<bool, DbError> {
        let kind = classify_script(d, sql);
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::gate(sql);
        #[cfg(feature = "test-hooks")]
        let kind = crate::test_hooks::classified(kind);
        let gated = Gated::Statement {
            kind,
            analyze: explain_runs(d, sql),
            outside: reaches_outside(d, sql),
            destroys: false,
        };
        match decided(cfg, gated)? {
            Decision::Run | Decision::Refuse => Ok(false),
            Decision::RunReadOnly => Ok(true),
            Decision::Confirm | Decision::ConfirmTyped => {
                let asked = vec![sql.to_string()];
                ask(shared, events, id, asked, None, None, cancelled).await?;
                Ok(false)
            }
        }
    }

    async fn open(&mut self, id: JobId) -> Result<(), DbError> {
        let opened = self.opener.open(id).await?;
        emit(
            &self.events,
            id,
            EventKind::Connected(*opened.session.server()),
        )
        .await;
        self.slot = Slot::Open {
            session: opened.session,
            _tunnel: opened.tunnel,
        };
        self.tracked_transaction = false;
        Ok(())
    }

    fn in_transaction(&self, session: &dyn Session) -> bool {
        session.in_transaction().unwrap_or(self.tracked_transaction)
    }

    /// Runs `work` on the open session, in its own task.
    async fn run_work(
        &mut self,
        work: Work,
        id: JobId,
        cancelled: &AtomicBool,
    ) -> Result<(), DbError> {
        // A revision is the user's: logged as such, under the timeout.
        let internal = matches!(
            work,
            Work::Statement { internal: true, .. }
                | Work::Document { internal: true, .. }
                | Work::Catalog(_)
        );
        // The user's statements only; the clock starts once the gate has
        // let it through. An export takes as long as the rows do.
        let exporting = matches!(work, Work::Export { .. } | Work::Import(_));
        let committed_when_ok = matches!(
            work,
            Work::Commit(_) | Work::DocCommit { .. } | Work::Import(_)
        );
        let mut deadline = (!internal && !exporting)
            .then(|| self.shared.timeout())
            .flatten()
            .map(|t| tokio::time::Instant::now() + t);
        let mut timed_out = false;
        let Slot::Open { session, _tunnel } = std::mem::replace(&mut self.slot, Slot::Closed)
        else {
            return Err(DbError::ConnectionLost);
        };
        let in_transaction_before = self.in_transaction(session.as_ref());
        // Inside the user's own transaction, a read runs as it is.
        let mut work = work;
        if let Work::Statement { read_only, .. } = &mut work {
            *read_only &= !in_transaction_before;
        }
        let dialect = Dialect::for_server(session.server());
        let effect = match (&work, &dialect) {
            (Work::Statement { sql, .. }, Some(d)) => {
                rt_sql::session::script_transaction_effect(d, sql)
            }
            _ => None,
        };
        // A COMMIT that would roll back a failed transaction: found out first.
        let probe = effect == Some(TxEffect::Commit)
            && in_transaction_before
            && dialect.is_some_and(|d| d.failed_transaction.is_some());
        // Check the flag under the lock `cancel` takes: a cancel either
        // stops the start or wakes the loop below (the wake is kept until
        // it is waited on).
        let handle = session.cancel_handle();
        let (go, rows, woken) = {
            let jobs = self.shared.jobs();
            let (rows, woken) = match jobs.get(&id) {
                Some(state) => (state.rows.clone(), state.woken.clone()),
                None => (
                    RowGate::new(u64::MAX, Arc::new(AtomicBool::new(false))),
                    Arc::new(tokio::sync::Notify::new()),
                ),
            };
            (!cancelled.load(Ordering::SeqCst), rows, woken)
        };
        if !go {
            self.slot = Slot::Open { session, _tunnel };
            return Err(DbError::Cancelled);
        }
        let out = Out {
            events: self.events.clone(),
            id,
            rows: rows.clone(),
            connection: self.opener.connection,
            cache: self.cache.clone(),
            log: LogTo {
                log: self.opener.log.clone(),
                connection: self.opener.connection,
                job: id,
                internal,
            },
            inserted: self.inserted.clone(),
        };
        let mut task = tokio::spawn(perform(session, work, out, probe));
        // A cancel that reaches the server before the statement does is a no-op
        // there, so while a cancelled job still runs, ask again.
        let joined = loop {
            tokio::select! {
                joined = &mut task => break joined,
                () = woken.notified() => {
                    if cancelled.load(Ordering::SeqCst) {
                        let _ = handle.cancel().await;
                    }
                }
                () = tokio::time::sleep(RECANCEL) => {
                    if cancelled.load(Ordering::SeqCst) || timed_out {
                        let _ = handle.cancel().await;
                    }
                }
                () = tokio::time::sleep_until(deadline.unwrap_or_else(tokio::time::Instant::now)),
                    if deadline.is_some() && !timed_out =>
                {
                    // Paused at the row cap, the statement isn't running:
                    // the timeout no longer applies.
                    if rows.is_paused() {
                        deadline = None;
                    } else {
                        timed_out = true;
                        let _ = handle.cancel().await;
                    }
                }
            }
        };
        let (result, in_transaction) = match joined {
            Ok((session, Err(e @ (DbError::ConnectionLost | DbError::CommitUnknown)), _)) => (
                Err(e),
                in_transaction_before || self.in_transaction(session.as_ref()),
            ),
            // A revision whose ROLLBACK failed: closing the session is what
            // ends its transaction unwritten.
            Ok((_, result, Close::Yes)) => (result, true),
            Ok((session, result, Close::No)) => {
                // Past the timeout: reported as such, even if the server let
                // the statement finish (MySQL `SLEEP()`).
                let result = if timed_out && !(committed_when_ok && result.is_ok()) {
                    Err(DbError::Timeout)
                } else {
                    result
                };
                // A failed BEGIN starts nothing; COMMIT and ROLLBACK end the
                // transaction even when they fail (Postgres rolls back).
                match effect {
                    Some(TxEffect::Begin) if result.is_ok() => self.tracked_transaction = true,
                    Some(TxEffect::Commit | TxEffect::Rollback) => self.tracked_transaction = false,
                    _ => {}
                }
                // The tab shows whether a transaction is open.
                let open = self.in_transaction(session.as_ref());
                self.slot = Slot::Open { session, _tunnel };
                if open != in_transaction_before && !internal {
                    emit(&self.events, id, EventKind::TxState { open }).await;
                }
                return result;
            }
            Err(e) => (
                Err(DbError::other(if e.is_panic() {
                    "internal error: the job panicked; the session was closed"
                } else {
                    "internal error: the job was stopped"
                })),
                in_transaction_before,
            ),
        };
        // The slot stays `Closed`: the session (and its tunnel lease) is gone.
        emit(&self.events, id, EventKind::Disconnected { in_transaction }).await;
        result
    }
}

/// The safety gate's answer for `gated` on this connection; a refusal is
/// the read-only failure, so `Refuse` never comes back (every gated job
/// starts here).
fn decided(cfg: &ConnectionConfig, gated: Gated) -> Result<Decision, DbError> {
    match safety::decide(gated, cfg.safe_mode, cfg.env) {
        Decision::Refuse => Err(DbError::ReadOnly(safety::refused(gated))),
        d => Ok(d),
    }
}

/// Shows `statements` (`ConfirmRequired`) and waits for the answer: Ok
/// on `confirm`, `Cancelled` on `reject` or a cancel.
async fn ask(
    shared: &Shared,
    events: &async_channel::Sender<Event>,
    id: JobId,
    statements: Vec<String>,
    typed: Option<String>,
    note: Option<String>,
    cancelled: &AtomicBool,
) -> Result<(), DbError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        // Under the lock `cancel` takes: it either finds the answer to
        // drop or has already set the flag.
        let mut jobs = shared.jobs();
        let state = jobs.get_mut(&id).ok_or(DbError::Cancelled)?;
        if cancelled.load(Ordering::SeqCst) || state.closing {
            return Err(DbError::Cancelled);
        }
        state.answer = Some(tx);
    }
    emit(
        events,
        id,
        EventKind::ConfirmRequired {
            statements,
            typed,
            note,
        },
    )
    .await;
    match rx.await {
        Ok(true) => Ok(()),
        _ => Err(DbError::Cancelled),
    }
}

/// A job whose `Ok` means its transaction committed: the result stands
/// even if a cancel or the timeout came while COMMIT was finishing.
fn written_when_ok(job: &Job) -> bool {
    matches!(
        job,
        Job::Commit { .. } | Job::Import(_) | Job::ImportDocuments(_)
    )
}

/// Whether a job's session must close after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Close {
    Yes,
    No,
}

async fn perform(
    mut session: Box<dyn Session>,
    work: Work,
    out: Out,
    probe: bool,
) -> (Box<dyn Session>, Result<(), DbError>, Close) {
    let Some(d) = Dialect::for_server(session.server()) else {
        let (result, close) = match work {
            Work::DocCommit {
                commands,
                names,
                transactions,
            } => commit_documents(session.as_mut(), &commands, &names, transactions, &out).await,
            work => (documents(session.as_mut(), work, &out).await, Close::No),
        };
        return (session, result, close);
    };
    // Run inside the app's own read-only transaction (never the user's: it
    // is only used when none is open).
    let mut close = Close::No;
    let result = match work {
        Work::Commit(statements) => {
            let (result, close) = commit(session.as_mut(), &statements, &out).await;
            return (session, result, close);
        }
        Work::Import(plan) => {
            let (result, close) = import(session.as_mut(), &d, &plan, &out).await;
            return (session, result, close);
        }
        Work::DocCommit { .. } => Err(DbError::other("a document revision on a SQL session")),
        Work::Statement {
            sql,
            params,
            cut,
            read_only,
            ..
        } => {
            let r = match d.begin_read_only.filter(|_| read_only) {
                Some(begin) => {
                    let sink = emitted(&out, cut);
                    let (r, c) =
                        read_only_stream(session.as_mut(), begin, &sql, &params, &out, sink).await;
                    close = c;
                    r
                }
                None => {
                    let failed = if probe {
                        match failed_transaction(session.as_mut(), &d, &out).await {
                            Ok(failed) => failed,
                            Err(e) => return (session, Err(e), Close::No),
                        }
                    } else {
                        false
                    };
                    let sink = emitted(&out, cut);
                    let r = execute(session.as_mut(), &sql, &params, &out.log, sink)
                        .await
                        .map(|_| ());
                    // The server answered COMMIT with ROLLBACK, not an error.
                    if failed {
                        r.and(Err(DbError::RolledBack))
                    } else {
                        r
                    }
                }
            };
            // Whether it worked or not: a failed or cancelled DDL may have
            // changed something (MySQL DDL isn't transactional).
            schema_may_have_changed(&out, &d, &sql).await;
            r
        }
        Work::Export {
            sql,
            params,
            read_only,
            path,
            format,
        } => {
            let begin = d.begin_read_only.filter(|_| read_only);
            let statement = rt_core::Statement::sql(sql.clone(), params);
            let (r, c) = export(
                session.as_mut(),
                Some(&d),
                begin,
                &statement,
                &path,
                format,
                &out,
            )
            .await;
            close = c;
            // An exported statement that changed the schema (a function
            // creating a table, say): read the schema again.
            schema_may_have_changed(&out, &d, &sql).await;
            r
        }
        Work::Catalog(request) => {
            let generation = out.cache.generation(out.connection);
            let read = read_catalog(session.as_mut(), &d, &request, &out.log).await;
            catalog_read(&out, generation, request, read).await
        }
        Work::Document { .. } | Work::DocExport { .. } | Work::DocImport(_) => {
            Err(DbError::other("a document command on a SQL session"))
        }
    };
    (session, result, close)
}

/// Work on a document session: its reads and its catalog.
async fn documents(session: &mut dyn Session, work: Work, out: &Out) -> Result<(), DbError> {
    match work {
        Work::Document {
            command,
            cut,
            schema,
            ..
        } => {
            let statement = rt_core::Statement::Mongo(command);
            let r = execute_statement(session, &statement, &out.log, emitted(out, cut))
                .await
                .map(|_| ());
            if schema {
                out.cache.invalidate(out.connection);
                emit(&out.events, out.id, EventKind::SchemaChanged).await;
            }
            r
        }
        Work::Catalog(request) => {
            let generation = out.cache.generation(out.connection);
            let read = async {
                let mut results = Vec::new();
                let first = rt_nosql::catalog::queries(&request)?;
                let n = first.len();
                let mut commands: std::collections::VecDeque<_> = first.into();
                while let Some(command) = commands.pop_front() {
                    let tolerated = rt_nosql::catalog::tolerated(&command);
                    match collect_documents(session, command, &out.log).await {
                        Ok(docs) => results.push(docs),
                        // A view's indexes: there are none.
                        Err(e) if tolerated && e != DbError::ConnectionLost => {
                            results.push(Vec::new())
                        }
                        Err(e) => return Err(e),
                    }
                    // The first commands' documents in: what follows them.
                    if results.len() == n {
                        commands.extend(rt_nosql::catalog::then(&request, &results));
                    }
                }
                rt_nosql::catalog::parse(&request, &results)
            }
            .await;
            catalog_read(out, generation, request, read).await
        }
        Work::DocImport(plan) => import_documents(session, &plan, out).await,
        Work::DocExport {
            command,
            path,
            format,
        } => {
            let statement = rt_core::Statement::Mongo(command);
            let (r, _) = export(session, None, None, &statement, &path, format, out).await;
            r
        }
        Work::Statement { .. }
        | Work::Commit(_)
        | Work::DocCommit { .. }
        | Work::Export { .. }
        | Work::Import(_) => Err(DbError::other("SQL work on a document session")),
    }
}

/// A revision of documents: in one transaction where the server has
/// them, else one document at a time. Each update and delete must match
/// exactly one document; new documents are read back once saved. On any
/// failure `CommitStopped` names where; a transaction is aborted, while on
/// a standalone server the documents before it stay saved and the error
/// says so.
async fn commit_documents(
    session: &mut dyn Session,
    commands: &[rt_nosql::write::DocChange],
    names: &[String],
    transactions: bool,
    out: &Out,
) -> (Result<(), DbError>, Close) {
    use rt_core::Statement;
    use rt_nosql::write::{begin, end};
    let log = &out.log;
    let send = |c: rt_core::MongoCommand| Statement::Mongo(c);
    if transactions
        && let Err(e) = execute_statement(session, &send(begin()), log, Sink::Drop).await
    {
        return (Err(e), Close::No);
    }
    let mut failed = None;
    for (i, c) in commands.iter().enumerate() {
        if out.rows.is_cancelled() {
            failed = Some((Some(i), DbError::Cancelled));
            break;
        }
        match execute_statement(session, &send(c.command.clone()), log, Sink::Drop).await {
            Ok(n) if c.one && n != Some(1) => {
                let affected = n.unwrap_or(0);
                failed = Some((Some(i), DbError::NotOneRow { affected }));
                break;
            }
            Ok(_) => {}
            Err(e) => {
                failed = Some((Some(i), e));
                break;
            }
        }
    }
    if failed.is_none() && transactions {
        match execute_statement(session, &send(end(true)), log, Sink::Drop).await {
            Ok(_) => {}
            // Lost while committing: saved or not, no one can say.
            Err(DbError::ConnectionLost) => return (Err(DbError::CommitUnknown), Close::No),
            Err(e) => failed = Some((None, e)),
        }
    }
    if let Some((at, e)) = failed {
        if e == DbError::ConnectionLost {
            return (Err(e), Close::No);
        }
        emit(
            &out.events,
            out.id,
            EventKind::CommitStopped { statement: at },
        )
        .await;
        if !transactions {
            let saved = at.unwrap_or(0);
            if saved == 0 {
                return (Err(e), Close::No);
            }
            return (
                Err(DbError::other(format!(
                    "{e}. The {saved} change{} before it stay saved: a standalone server \
                     can't roll them back",
                    if saved == 1 { "" } else { "s" }
                ))),
                Close::No,
            );
        }
        let aborted = execute_statement(session, &send(end(false)), log, Sink::Drop).await;
        return (
            Err(e),
            if aborted.is_ok() {
                Close::No
            } else {
                Close::Yes
            },
        );
    }
    let mut inserted = Vec::new();
    for c in commands {
        if let Some(find) = &c.read_back {
            let found = collect_documents(session, find.clone(), log).await;
            inserted.push(found.ok().and_then(|docs| {
                let d = docs.first()?;
                Some(
                    names
                        .iter()
                        .map(|n| rt_core::document::field_value(d.get(n)))
                        .collect(),
                )
            }));
        }
    }
    out.inserted
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(inserted.iter().flatten().cloned());
    emit(&out.events, out.id, EventKind::Committed { inserted }).await;
    (Ok(()), Close::No)
}

/// A catalog read's end: cached (unless the schema changed meanwhile) and
/// sent to the app.
async fn catalog_read(
    out: &Out,
    generation: u64,
    request: CatalogRequest,
    read: Result<rt_core::CatalogData, DbError>,
) -> Result<(), DbError> {
    let data = read?;
    out.cache
        .put(out.connection, generation, request, data.clone());
    emit(&out.events, out.id, EventKind::Catalog(data)).await;
    Ok(())
}

/// A revision's statements in one transaction: each UPDATE and
/// DELETE must change exactly one row; new rows are read back. On any
/// failure, `CommitStopped` names where, and everything is rolled back.
async fn commit(
    session: &mut dyn Session,
    statements: &[ChangeStatement],
    out: &Out,
) -> (Result<(), DbError>, Close) {
    let log = &out.log;
    let begin = rt_sql::session::begin_transaction();
    // A failed BEGIN started nothing.
    if let Err(e) = run(session, begin, log).await {
        return (Err(e), Close::No);
    }
    let mut inserted = Vec::new();
    let mut failed = None;
    for (i, statement) in statements.iter().enumerate() {
        // A cancel stops the revision between statements; one
        // in flight is the server's to stop.
        if out.rows.is_cancelled() {
            failed = Some((Some(i), DbError::Cancelled));
            break;
        }
        match change(session, statement, log).await {
            Ok(row) => {
                if statement.read_back.is_some() {
                    inserted.push(row);
                }
            }
            Err(e) => {
                failed = Some((Some(i), e));
                break;
            }
        }
    }
    let (at, e) = match failed {
        None => {
            let end = rt_sql::session::end_transaction(true);
            match run(session, end, log).await {
                Ok(_) => {
                    out.inserted
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .extend(inserted.iter().flatten().cloned());
                    emit(&out.events, out.id, EventKind::Committed { inserted }).await;
                    return (Ok(()), Close::No);
                }
                // Lost while committing: saved or not, no one can say.
                Err(DbError::ConnectionLost) => return (Err(DbError::CommitUnknown), Close::No),
                Err(e) => (None, e),
            }
        }
        Some(failed) => failed,
    };
    // The server ends a lost session's transaction; the worker closes it.
    if e == DbError::ConnectionLost {
        return (Err(e), Close::No);
    }
    emit(
        &out.events,
        out.id,
        EventKind::CommitStopped { statement: at },
    )
    .await;
    roll_back(session, e, log).await
}

/// Ends a stopped commit's or import's transaction: fails with `e`, and
/// closes the session if the ROLLBACK itself failed. A lost session's
/// transaction the server ends; the worker closes it.
async fn roll_back(
    session: &mut dyn Session,
    e: DbError,
    log: &LogTo,
) -> (Result<(), DbError>, Close) {
    if matches!(e, DbError::ConnectionLost | DbError::CommitUnknown) {
        return (Err(e), Close::No);
    }
    let end = rt_sql::session::end_transaction(false);
    match run(session, end, log).await {
        Ok(_) => (Err(e), Close::No),
        Err(_) => (Err(e), Close::Yes),
    }
}

/// `Job::Import`'s rows, after its gate. Returns the cause of a stop and
/// whether its ROLLBACK failed (the session must close).
async fn import(
    session: &mut dyn Session,
    d: &Dialect,
    plan: &crate::import::Plan,
    out: &Out,
) -> (Result<(), DbError>, Close) {
    use rt_sql::session::{RowSavepoint, begin_transaction, end_transaction, row_savepoint};
    let log = &out.log.quiet();
    let unreadable = |e: crate::import::ReadError| {
        DbError::other(format!("couldn't read {}: {e}", plan.path.display()))
    };
    // The file is read on this thread: the runtime moves its other tasks
    // off it while it does.
    let mut reader = match tokio::task::block_in_place(|| plan.open()) {
        Ok(r) => r,
        Err(e) => return (Err(unreadable(e)), Close::No),
    };
    // The header's width is the rows'; without one, the first row's.
    let mut width = None;
    if plan.csv.header {
        match tokio::task::block_in_place(|| reader.record()) {
            Ok(first) => width = first.map(|f| f.len()),
            Err(e) => return (Err(unreadable(e)), Close::No),
        }
    }
    if let Err(e) = run(session, begin_transaction(), log).await {
        return (Err(e), Close::No);
    }
    let columns: Vec<&rt_core::Column> = plan.columns.iter().collect();
    let (mut done, mut kept, mut skipped) = (0u64, 0u64, 0u64);
    let mut reported = std::time::Instant::now();
    // Where and why it stopped, if it did.
    let stop: Option<(u64, DbError)> = loop {
        let next = reader.row() + 1;
        if out.rows.is_cancelled() {
            break Some((next, DbError::Cancelled));
        }
        let row = match tokio::task::block_in_place(|| reader.record()) {
            Ok(Some(row)) => row,
            Ok(None) => break None,
            Err(e) => break Some((next, unreadable(e))),
        };
        let at = reader.row();
        let width = *width.get_or_insert(row.len());
        let values = (row.len() == width)
            .then(|| plan.values(&row, d.loose_affinity))
            .flatten();
        let Some(values) = values else {
            if plan.skip_bad {
                skipped += 1;
                continue;
            }
            let message = crate::import::misfit(at, row.len(), width);
            break Some((at, DbError::other(message)));
        };
        let sql = match rt_sql::write::insert(
            d,
            &plan.table,
            &columns,
            &[values],
            rt_sql::write::ValueMode::Params,
        ) {
            Ok(sql) => sql,
            Err(e) => {
                let message = e.to_string();
                break Some((at, DbError::other(message)));
            }
        };
        if plan.skip_bad
            && let Err(e) = run(session, row_savepoint(RowSavepoint::Set), log).await
        {
            break Some((at, e));
        }
        match execute(session, &sql.text, &sql.params, log, Sink::Drop).await {
            Ok(_) if plan.skip_bad => {
                if let Err(e) = run(session, row_savepoint(RowSavepoint::Keep), log).await {
                    break Some((at, e));
                }
                done += 1;
            }
            Ok(_) => done += 1,
            // A cancel stops the row in flight: that is a cancel, not a
            // bad row.
            Err(_) if out.rows.is_cancelled() => break Some((at, DbError::Cancelled)),
            Err(e @ DbError::ConnectionLost) => break Some((at, e)),
            Err(_) if plan.skip_bad => {
                if let Err(e) = run(session, row_savepoint(RowSavepoint::Undo), log).await {
                    break Some((at, e));
                }
                skipped += 1;
            }
            Err(e) => break Some((at, e)),
        }
        if plan.batch.is_some_and(|b| done - kept >= b) {
            if let Err(e) = catch_up(session, d, plan, log).await {
                break Some((at, e));
            }
            if let Err(e) = run(session, end_transaction(true), log).await {
                break Some((at, commit_lost(e)));
            }
            kept = done;
            if let Err(e) = run(session, begin_transaction(), log).await {
                // Nothing is open to roll back.
                emit(
                    &out.events,
                    out.id,
                    EventKind::ImportStopped { row: at, kept },
                )
                .await;
                return (Err(e), Close::No);
            }
        }
        if reported.elapsed() >= PROGRESS_EVERY {
            reported = std::time::Instant::now();
            emit(&out.events, out.id, EventKind::Progress { rows: done }).await;
        }
    };
    let (row, e) = match stop {
        None if let Err(e) = catch_up(session, d, plan, log).await => (reader.row(), e),
        None => match run(session, end_transaction(true), log).await {
            Ok(_) => {
                emit(&out.events, out.id, EventKind::Progress { rows: done }).await;
                let rows = done;
                emit(&out.events, out.id, EventKind::Imported { rows, skipped }).await;
                return (Ok(()), Close::No);
            }
            Err(e) => (reader.row(), commit_lost(e)),
        },
        Some(stop) => stop,
    };
    emit(&out.events, out.id, EventKind::ImportStopped { row, kept }).await;
    roll_back(session, e, log).await
}

/// `Job::ImportDocuments`' documents, after its gate: read a batch at a
/// time, each batch one ordered `insert`. On a failure the collection is
/// counted again to know how many went in (the server stops at the
/// document it refused, keeping those before).
async fn import_documents(
    session: &mut dyn Session,
    plan: &crate::import::DocPlan,
    out: &Out,
) -> Result<(), DbError> {
    let log = &out.log.quiet();
    let unreadable =
        |e: String| DbError::other(format!("couldn't read {}: {e}", plan.path.display()));
    let counted = |n: Vec<bson::Document>| {
        n.first()
            .and_then(|d| match d.get("n") {
                Some(bson::Bson::Int32(n)) => u64::try_from(*n).ok(),
                Some(bson::Bson::Int64(n)) => u64::try_from(*n).ok(),
                _ => None,
            })
            .unwrap_or(0)
    };
    let count = rt_nosql::browse::count(&plan.collection, &Default::default())?;
    let before = counted(collect_documents(session, count.clone(), log).await?);
    let mut reader = tokio::task::block_in_place(|| plan.open()).map_err(unreadable)?;
    let mut done = 0u64;
    let mut reported = std::time::Instant::now();
    let stop: Option<(u64, DbError)> = loop {
        if out.rows.is_cancelled() {
            break Some((done + 1, DbError::Cancelled));
        }
        let mut batch = Vec::new();
        let mut ended = false;
        let read = tokio::task::block_in_place(|| {
            while batch.len() < crate::import::DOC_BATCH {
                match reader.next()? {
                    Some(d) => batch.push(d),
                    None => {
                        ended = true;
                        break;
                    }
                }
            }
            Ok::<(), String>(())
        });
        let failed = read.err().map(unreadable);
        if !batch.is_empty() {
            let n = batch.len() as u64;
            let command = rt_nosql::write::insert_many(&plan.collection, batch)?;
            let statement = rt_core::Statement::Mongo(command);
            match execute_statement(session, &statement, log, Sink::Drop).await {
                Ok(_) => done += n,
                Err(e) => {
                    // How many of this batch went in: counted again.
                    let now = collect_documents(session, count.clone(), log).await;
                    if let Ok(now) = now {
                        done = counted(now).saturating_sub(before);
                    }
                    break Some((done + 1, e));
                }
            }
        }
        if let Some(e) = failed {
            break Some((reader.read + 1, e));
        }
        if ended {
            break None;
        }
        if reported.elapsed() >= PROGRESS_EVERY {
            reported = std::time::Instant::now();
            emit(&out.events, out.id, EventKind::Progress { rows: done }).await;
        }
    };
    match stop {
        None => {
            emit(&out.events, out.id, EventKind::Progress { rows: done }).await;
            emit(
                &out.events,
                out.id,
                EventKind::Imported {
                    rows: done,
                    skipped: 0,
                },
            )
            .await;
            Ok(())
        }
        Some((row, e)) => {
            emit(
                &out.events,
                out.id,
                EventKind::ImportStopped { row, kept: done },
            )
            .await;
            Err(e)
        }
    }
}

/// Moves the table's sequences past the ids the import wrote (Postgres),
/// in the transaction about to commit: otherwise the next row
/// added without an id would take one of them.
async fn catch_up(
    session: &mut dyn Session,
    d: &Dialect,
    plan: &crate::import::Plan,
    log: &LogTo,
) -> Result<(), DbError> {
    for sql in rt_sql::write::sequence_catch_up(d, &plan.table, &plan.columns) {
        run(session, &sql, log).await?;
    }
    Ok(())
}

/// A COMMIT that lost the connection may or may not have committed.
fn commit_lost(e: DbError) -> DbError {
    match e {
        DbError::ConnectionLost => DbError::CommitUnknown,
        e => e,
    }
}

/// How often an import reports its rows.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// One statement of a revision; its new row, read back, for an INSERT.
async fn change(
    session: &mut dyn Session,
    statement: &ChangeStatement,
    log: &LogTo,
) -> Result<Option<Vec<Value>>, DbError> {
    let mut rows = Vec::new();
    let sql = &statement.sql;
    let affected = execute(
        session,
        &sql.text,
        &sql.params,
        log,
        Sink::Collect(&mut rows),
    )
    .await?;
    if statement.one_row && affected != Some(1) {
        return Err(DbError::NotOneRow {
            affected: affected.unwrap_or(0),
        });
    }
    Ok(match &statement.read_back {
        Some(ReadBack::Returning) => rows.into_iter().next(),
        Some(ReadBack::Query(q)) => collect_rows(session, &q.text, &q.params, log)
            .await?
            .into_iter()
            .next(),
        Some(ReadBack::Unknown) | None => None,
    })
}

async fn read_catalog(
    session: &mut dyn Session,
    d: &Dialect,
    request: &CatalogRequest,
    to: &LogTo,
) -> Result<rt_core::CatalogData, DbError> {
    let queries = rt_sql::catalog::queries(d, request)?;
    let started = std::time::SystemTime::now();
    let clock = std::time::Instant::now();
    // Sent together where the engine can (one round trip, not one or two per
    // statement); each is still logged, with the batch's time.
    let results = match session.read_all(&queries).await {
        Some(all) => {
            let duration = clock.elapsed();
            let mut results = Vec::with_capacity(all.len());
            for (q, r) in queries.iter().zip(all) {
                to.record(
                    &q.text,
                    started,
                    duration,
                    r.as_ref().map_or(0, |rows| rows.len() as u64),
                    None,
                    r.as_ref().err().cloned(),
                );
                results.push(r);
            }
            results.into_iter().collect::<Result<Vec<_>, _>>()?
        }
        None => {
            let mut results = Vec::new();
            for q in &queries {
                results.push(collect_rows(session, &q.text, &q.params, to).await?);
            }
            results
        }
    };
    rt_sql::catalog::parse(d, request, &results)
}

/// `sql` inside `begin` … `ROLLBACK` (Read-only safe mode's second layer).
/// The two are internal in the query log and send no events.
/// Whether the session's transaction has failed, so that COMMIT would
/// roll it back (`Dialect::failed_transaction`): a probe that fails with
/// that SQLSTATE. Other failures are the session's own (connection lost).
async fn failed_transaction(
    session: &mut dyn Session,
    d: &Dialect,
    out: &Out,
) -> Result<bool, DbError> {
    let quiet = out.log.quiet();
    let probe = rt_sql::session::failed_transaction_probe();
    match run(session, probe, &quiet).await {
        Ok(_) => Ok(false),
        Err(DbError::Other { code: Some(c), .. }) if Some(c.as_str()) == d.failed_transaction => {
            Ok(true)
        }
        Err(DbError::ConnectionLost) => Err(DbError::ConnectionLost),
        // Anything else: COMMIT will say what it says.
        Err(_) => Ok(false),
    }
}

async fn read_only_stream(
    session: &mut dyn Session,
    begin: &str,
    sql: &str,
    params: &[Value],
    out: &Out,
    sink: Sink<'_>,
) -> (Result<(), DbError>, Close) {
    let quiet = out.log.quiet();
    if let Err(e) = run(session, begin, &quiet).await {
        return (Err(e), Close::No);
    }
    let r = execute(session, sql, params, &out.log, sink)
        .await
        .map(|_| ());
    if matches!(r, Err(DbError::ConnectionLost)) {
        return (r, Close::No);
    }
    let end = rt_sql::session::end_read_only();
    match run(session, end, &quiet).await {
        Ok(_) => (r, Close::No),
        // Its ROLLBACK failed (after a cancel, say): the transaction would
        // stay open, aborted, and every later read fail. Closing the
        // session ends it.
        Err(DbError::ConnectionLost) => (r.and(Err(DbError::ConnectionLost)), Close::No),
        Err(e) => (r.and(Err(e)), Close::Yes),
    }
}

/// After DDL ran (or tried to): the cached schema is dropped and the app
/// told to read it again.
async fn schema_may_have_changed(out: &Out, d: &Dialect, sql: &str) {
    if classify_script(d, sql) == StatementKind::Ddl {
        out.cache.invalidate(out.connection);
        emit(&out.events, out.id, EventKind::SchemaChanged).await;
    }
}

/// Every result forwarded as events of the job.
fn emitted(out: &Out, cut: bool) -> Sink<'_> {
    Sink::Emit {
        events: &out.events,
        job: out.id,
        cut,
        rows: &out.rows,
    }
}

/// The table's columns, and its CREATE text if asked, for an INSERT export.
async fn insert_plan(
    session: &mut dyn Session,
    d: &Dialect,
    opts: &crate::formats::InsertOptions,
    out: &Out,
) -> Result<crate::formats::InsertPlan, DbError> {
    let quiet = out.log.quiet();
    let table = CatalogRequest::Table(opts.table.clone());
    let rt_core::CatalogData::Table(schema) = read_catalog(session, d, &table, &quiet).await?
    else {
        return Err(DbError::other(format!(
            "{} has no columns to export as INSERTs",
            opts.table.name
        )));
    };
    let (ddl, after) = if opts.create_table {
        let request = CatalogRequest::Ddl(opts.table.clone());
        let server = match read_catalog(session, d, &request, &quiet).await? {
            rt_core::CatalogData::Ddl(server) => server,
            _ => None,
        };
        // Our own CREATE (Postgres) makes new sequences: they are set past
        // the rows loaded. The server's own (MySQL, SQLite) moves on by itself.
        let after = if server.is_none() {
            rt_sql::ddl::sequence_resets(d, &schema)
        } else {
            Vec::new()
        };
        (Some(rt_sql::ddl::text(d, &schema, server)?), after)
    } else {
        (None, Vec::new())
    };
    Ok(crate::formats::InsertPlan {
        d: *d,
        known: schema.columns.clone(),
        ddl,
        after,
    })
}

/// `Job::Export`: the statement's first result into the file at `path`
/// (inside the read-only transaction `begin` opens, if any). The file is
/// removed unless every row reached it.
#[allow(clippy::too_many_arguments)]
async fn export(
    session: &mut dyn Session,
    d: Option<&Dialect>,
    begin: Option<&str>,
    statement: &rt_core::Statement,
    path: &std::path::Path,
    format: crate::formats::Format,
    out: &Out,
) -> (Result<(), DbError>, Close) {
    let mut close = Close::No;
    let r = export_into(session, d, begin, statement, path, format, out, &mut close).await;
    (r, close)
}

/// `export`'s work; `close` is set when its read-only transaction's
/// ROLLBACK failed. `d`: `None` on a document session, which writes no
/// INSERTs; a whole-document read (`rt_nosql::browse::whole`) is written
/// as its documents.
#[allow(clippy::too_many_arguments)]
async fn export_into(
    session: &mut dyn Session,
    d: Option<&Dialect>,
    begin: Option<&str>,
    statement: &rt_core::Statement,
    path: &std::path::Path,
    format: crate::formats::Format,
    out: &Out,
    close: &mut Close,
) -> Result<(), DbError> {
    let unwritable =
        |e: std::io::Error| DbError::other(format!("couldn't write {}: {e}", path.display()));
    // INSERTs need the table's columns, and its DDL when asked: read
    // before the file is made, so a failure leaves none.
    let plan = match (&format, d) {
        (crate::formats::Format::Insert(opts), Some(d)) => {
            Some(insert_plan(session, d, opts, out).await?)
        }
        (crate::formats::Format::Insert(_), None) => {
            return Err(DbError::other("documents aren't exported as SQL"));
        }
        _ => None,
    };
    let whole = match statement {
        rt_core::Statement::Mongo(c) => {
            c.name() == "aggregate"
                && c.command.get_array("pipeline").is_ok_and(|p| {
                    p.last()
                        .and_then(|s| s.as_document()?.get_document("$project").ok())
                        .is_some_and(|p| p.contains_key(rt_nosql::browse::WHOLE))
                })
        }
        rt_core::Statement::Sql { .. } => false,
    };
    // Written beside it under another name, and put in its place only once
    // whole: a failed or cancelled export leaves a file already there as
    // it was.
    let partial = partial_path(path);
    let file = std::fs::File::create(&partial).map_err(unwritable)?;
    let out_file = Box::new(std::io::BufWriter::new(file));
    let mut to = crate::formats::Export::new(out_file, format, plan, whole);
    if let Err(e) = to.start() {
        drop(to);
        let _ = std::fs::remove_file(&partial);
        return Err(unwritable(e));
    }
    let mut error = None;
    let sink = Sink::Export {
        to: &mut to,
        events: &out.events,
        job: out.id,
        error: &mut error,
    };
    let r = match (begin, statement) {
        (Some(begin), rt_core::Statement::Sql { text, params }) => {
            let (r, c) = read_only_stream(session, begin, text, params, out, sink).await;
            *close = c;
            r
        }
        _ => execute_statement(session, statement, &out.log, sink)
            .await
            .map(|_| ()),
    };
    // A write error stopped the read: it is the cause, whatever the driver
    // made of the stop.
    let r = match error {
        Some(e) => Err(unwritable(e)),
        None => r.and_then(|()| tokio::task::block_in_place(|| to.finish()).map_err(unwritable)),
    };
    // Cancelled as the last rows arrived: the job reports a cancel, so no file.
    let r = r.and_then(|()| {
        if out.rows.is_cancelled() {
            Err(DbError::Cancelled)
        } else {
            Ok(())
        }
    });
    // `Ok` here means `finish` has written and closed the file.
    let r = r.and_then(|()| std::fs::rename(&partial, path).map_err(unwritable));
    if r.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    r
}

/// `report.csv` → `.report.csv.partial`, in the same folder (so the rename
/// stays on one volume).
fn partial_path(path: &std::path::Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.partial"))
}

/// Polls a future, `None` if it panicked (unwinding stops here).
struct CatchPanic<'a, T>(std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>);

impl<T> std::future::Future for CatchPanic<'_, T> {
    type Output = Option<T>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<T>> {
        let inner = self.0.as_mut();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(std::task::Poll::Ready(v)) => std::task::Poll::Ready(Some(v)),
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Err(_) => std::task::Poll::Ready(None),
        }
    }
}
