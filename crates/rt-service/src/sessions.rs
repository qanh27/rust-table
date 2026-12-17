//! Opening sessions: secret, tunnel, connect, startup SQL, in that order, on
//! the service runtime (never the UI thread). Used for a session's first job,
//! for a reconnecting database switch, and later for reconnect.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use rt_core::{ConnectionConfig, DbError, SafeMode, Secret, SecretRef, Statement, Value};
use rt_driver::{ResultEvent, Session, Tunnel, result_channel};
use rt_sql::{Dialect, split};

use crate::events::{ConnectionHandle, Event, EventKind, JobId};
use crate::jobs::{RowGate, emit};
use crate::log::{LogEntry, QueryLog};
use crate::tunnels::Tunnels;

/// Which secret of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretFor {
    Database,
    Ssh,
}

/// Reads secrets: the Keychain, or a prompt for "ask every time" (`rt-app`
/// implements it and keeps asked secrets for the app session). Called on a
/// blocking thread of the service, so it may wait for the user.
pub trait SecretSource: Send + Sync {
    fn secret(&self, cfg: &ConnectionConfig, which: SecretFor) -> Result<Option<Secret>, DbError>;
}

/// Opens sessions and tunnels: [`Drivers`] in the app, a fake in tests.
#[async_trait::async_trait]
pub trait Connector: Send + Sync {
    async fn session(
        &self,
        cfg: &ConnectionConfig,
        secret: Option<&Secret>,
        via: Option<SocketAddr>,
    ) -> Result<Box<dyn Session>, DbError>;

    async fn tunnel(
        &self,
        cfg: &ConnectionConfig,
        secret: Option<&Secret>,
    ) -> Result<Box<dyn Tunnel>, DbError>;
}

/// The real engines, through `rt-driver`.
#[derive(Default)]
pub struct Drivers {
    /// Host keys and the agent for SSH tunnels.
    pub ssh: rt_driver::tunnel::SshEnv,
}

impl Drivers {
    /// Records a host key the user trusted (from `SshError::UnknownHost`) in
    /// our known_hosts file; the next connect accepts it.
    pub fn trust_host(&self, host: &str, port: u16, key: &str) -> Result<(), DbError> {
        let path =
            self.ssh.known_hosts.as_deref().ok_or_else(|| {
                DbError::other("there is no known_hosts file to record the key in")
            })?;
        rt_driver::tunnel::trust_host(path, host, port, key)
    }

    /// The user's SSH setup, with our known_hosts in `app_dir`.
    pub fn for_app(app_dir: &std::path::Path) -> Drivers {
        Drivers {
            ssh: rt_driver::tunnel::SshEnv::from_system(app_dir.join("known_hosts")),
        }
    }
}

#[async_trait::async_trait]
impl Connector for Drivers {
    async fn session(
        &self,
        cfg: &ConnectionConfig,
        secret: Option<&Secret>,
        via: Option<SocketAddr>,
    ) -> Result<Box<dyn Session>, DbError> {
        rt_driver::connect(cfg, secret, via).await
    }

    async fn tunnel(
        &self,
        cfg: &ConnectionConfig,
        secret: Option<&Secret>,
    ) -> Result<Box<dyn Tunnel>, DbError> {
        rt_driver::tunnel::open(cfg, secret, &self.ssh).await
    }
}

/// What a session needs to open (and open again).
pub(crate) struct Opener {
    /// This session's copy: a database switch changes `database` here only.
    pub cfg: ConnectionConfig,
    pub connector: Arc<dyn Connector>,
    pub secrets: Arc<dyn SecretSource>,
    pub tunnels: Arc<Tunnels>,
    pub log: Arc<QueryLog>,
    pub audit: Arc<crate::audit::AuditLog>,
    pub connection: ConnectionHandle,
}

/// An open session and its lease on the connection's tunnel, if any: the
/// tunnel closes when the last session holding it does.
pub(crate) struct Opened {
    pub session: Box<dyn Session>,
    pub tunnel: Option<Arc<dyn Tunnel>>,
}

impl Opener {
    /// Opens the session for `job` (its startup SQL is logged under it).
    pub async fn open(&self, job: JobId) -> Result<Opened, DbError> {
        let tunnel = match &self.cfg.ssh {
            Some(ssh) => {
                let lease = self
                    .tunnels
                    .lease(&self.cfg, async {
                        let secret = self.secret(SecretFor::Ssh, ssh.secret).await?;
                        self.connector.tunnel(&self.cfg, secret.as_ref()).await
                    })
                    .await?;
                Some(lease)
            }
            None => None,
        };
        let secret = self.secret(SecretFor::Database, self.cfg.secret).await?;
        let via = tunnel.as_ref().map(|t| t.local_addr());
        let mut session = self
            .connector
            .session(&self.cfg, secret.as_ref(), via)
            .await?;
        let to = LogTo {
            log: self.log.clone(),
            connection: self.connection,
            job,
            internal: true,
        };
        // Safe mode Read only's second layer: below the safety
        // gate, the server refuses writes for the whole session, the
        // startup SQL's included (SQLite's file is opened read-only).
        // A document session has no SQL to set it up.
        let Some(d) = Dialect::for_server(session.server()) else {
            return Ok(Opened { session, tunnel });
        };
        if self.cfg.safe_mode == SafeMode::ReadOnly
            && let Some(sql) = d.read_only_session
        {
            run(session.as_mut(), sql, &to).await?;
        }
        if let Some(startup) = self.cfg.startup_sql.as_deref() {
            run_startup(session.as_mut(), &d, startup, &to).await?;
        }
        if let Some(sql) = d.lexical_session {
            run(session.as_mut(), sql, &to).await?;
        }
        Ok(Opened { session, tunnel })
    }

    async fn secret(&self, which: SecretFor, how: SecretRef) -> Result<Option<Secret>, DbError> {
        if how == SecretRef::None {
            return Ok(None);
        }
        let secrets = self.secrets.clone();
        let cfg = self.cfg.clone();
        tokio::task::spawn_blocking(move || secrets.secret(&cfg, which))
            .await
            .map_err(|_| DbError::other("internal error: reading the secret failed"))?
    }
}

/// Runs the connection's startup SQL, statement by statement; the first
/// failure fails the open, with the statement's number in the message.
async fn run_startup(
    session: &mut dyn Session,
    d: &Dialect,
    startup: &str,
    to: &LogTo,
) -> Result<(), DbError> {
    for (n, span) in split(d, startup).into_iter().enumerate() {
        run(session, &startup[span.sql], to)
            .await
            .map_err(|e| DbError::other(format!("startup SQL statement {} failed: {e}", n + 1)))?;
    }
    Ok(())
}

/// Where a statement's log entry goes.
#[derive(Clone)]
pub(crate) struct LogTo {
    pub log: Arc<QueryLog>,
    pub connection: ConnectionHandle,
    pub job: JobId,
    pub internal: bool,
}

impl LogTo {
    /// The same, marked as the app's own statements.
    pub fn quiet(&self) -> Self {
        Self {
            internal: true,
            ..self.clone()
        }
    }

    /// Logs one statement this connection's job ran.
    pub fn record(
        &self,
        sql: &str,
        started: SystemTime,
        duration: Duration,
        rows: u64,
        affected: Option<u64>,
        error: Option<DbError>,
    ) {
        self.log.record(LogEntry {
            seq: 0,
            connection: self.connection,
            job: self.job,
            sql: sql.to_string(),
            internal: self.internal,
            started,
            duration,
            rows,
            affected,
            error,
        });
    }
}

/// Where a statement's results go.
pub(crate) enum Sink<'a> {
    Drop,
    Collect(&'a mut Vec<Vec<Value>>),
    /// The rows and their columns' names (a document command's reply).
    Named(&'a mut Vec<String>, &'a mut Vec<Vec<Value>>),
    /// As events of `job`, long text cut when `cut` (`Value::cut`).
    Emit {
        events: &'a async_channel::Sender<Event>,
        job: JobId,
        cut: bool,
        /// Where it pauses at the row cap.
        rows: &'a RowGate,
    },
    /// Into an export's file, with `Progress` events of `job`. A
    /// write error stops the statement and is kept in `error`.
    Export {
        to: &'a mut crate::formats::Export,
        events: &'a async_channel::Sender<Event>,
        job: JobId,
        error: &'a mut Option<std::io::Error>,
    },
}

/// Runs `sql` for its effect: rows, if any, are dropped.
pub(crate) async fn run(session: &mut dyn Session, sql: &str, to: &LogTo) -> Result<(), DbError> {
    execute(session, sql, &[], to, Sink::Drop).await.map(|_| ())
}

/// Runs one statement, sends its results to `sink`, and logs it; the rows
/// it changed, where the server says. Every statement the service sends
/// goes through here.
pub(crate) async fn execute(
    session: &mut dyn Session,
    sql: &str,
    params: &[Value],
    to: &LogTo,
    sink: Sink<'_>,
) -> Result<Option<u64>, DbError> {
    let statement = Statement::sql(sql, params.to_vec());
    execute_statement(session, &statement, to, sink).await
}

/// As [`execute`], of a statement of either family.
pub(crate) async fn execute_statement(
    session: &mut dyn Session,
    statement: &Statement,
    to: &LogTo,
    mut sink: Sink<'_>,
) -> Result<Option<u64>, DbError> {
    let started = SystemTime::now();
    let clock = Instant::now();
    let (tx, rx) = result_channel();
    let run = async {
        let r = session.execute(statement, &tx).await;
        drop(tx);
        r
    };
    let forward = async {
        // Owned here: when forwarding stops early (a cancel at the cap), the
        // channel closes and the driver stops.
        let rx = rx;
        let (mut rows, mut affected) = (0u64, None::<u64>);
        // Rows sent as events, for the row cap.
        let mut sent = 0u64;
        // Cancelled while paused at the cap: the driver may still end
        // without an error, but the statement was cancelled (without
        // this, the log, and so ⌘Y, recorded it as a success).
        let mut cancelled = false;
        'events: while let Ok(event) = rx.recv().await {
            match &event {
                ResultEvent::Rows(batch) => rows += batch.len() as u64,
                ResultEvent::Done { affected: Some(n) } => {
                    affected = Some(affected.unwrap_or(0) + n);
                }
                _ => {}
            }
            match &mut sink {
                Sink::Drop => {}
                Sink::Collect(rows) => {
                    if let ResultEvent::Rows(batch) = event {
                        rows.extend(batch);
                    }
                }
                Sink::Named(names, rows) => match event {
                    ResultEvent::Columns(c) => **names = c.iter().map(|c| c.name.clone()).collect(),
                    ResultEvent::Rows(batch) => rows.extend(batch),
                    _ => {}
                },
                Sink::Export {
                    to,
                    events,
                    job,
                    error,
                } => {
                    // File writes: the runtime moves its other tasks off
                    // this thread meanwhile.
                    let written = tokio::task::block_in_place(|| match event {
                        ResultEvent::Columns(c) => to.columns(c).map(|()| false),
                        ResultEvent::Rows(batch) => to.rows(&batch),
                        ResultEvent::Done { .. } => {
                            to.result_done();
                            Ok(false)
                        }
                        ResultEvent::Notice(_) => Ok(false),
                    });
                    match written {
                        Ok(true) => {
                            let rows = to.rows;
                            emit(events, *job, EventKind::Progress { rows }).await;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            **error = Some(e);
                            break 'events;
                        }
                    }
                }
                Sink::Emit {
                    events,
                    job,
                    cut,
                    rows: gate,
                } => {
                    let ResultEvent::Rows(mut batch) = event else {
                        emit(events, *job, EventKind::from(event)).await;
                        continue;
                    };
                    // Up to the cap, then pause until more are allowed.
                    while !batch.is_empty() {
                        let allowed = gate.allowed();
                        if sent >= allowed {
                            emit(events, *job, EventKind::Paused { rows: sent }).await;
                            if !gate.wait(sent).await {
                                cancelled = true;
                                break 'events;
                            }
                            continue;
                        }
                        let take = usize::try_from(allowed - sent)
                            .unwrap_or(usize::MAX)
                            .min(batch.len());
                        let rest = batch.split_off(take);
                        if *cut {
                            for row in &mut batch {
                                for v in row.iter_mut() {
                                    *v = std::mem::replace(v, Value::Null).cut();
                                }
                            }
                        }
                        sent += take as u64;
                        emit(events, *job, EventKind::Rows(batch)).await;
                        batch = rest;
                    }
                }
            }
        }
        (rows, affected, cancelled)
    };
    let (r, (rows, affected, cancelled)) = tokio::join!(run, forward);
    let r = match r {
        Ok(_) if cancelled => Err(DbError::Cancelled),
        r => r.map(|_| affected),
    };
    to.record(
        &statement.text(),
        started,
        clock.elapsed(),
        rows,
        affected,
        r.as_ref().err().cloned(),
    );
    r
}

/// Runs a MongoDB command and returns its documents.
pub(crate) async fn collect_documents(
    session: &mut dyn Session,
    command: rt_core::MongoCommand,
    to: &LogTo,
) -> Result<Vec<bson::Document>, DbError> {
    let (mut names, mut rows) = (Vec::new(), Vec::new());
    let statement = Statement::Mongo(command);
    execute_statement(session, &statement, to, Sink::Named(&mut names, &mut rows)).await?;
    Ok(rows
        .iter()
        .map(|r| rt_core::document::row_document(&names, r))
        .collect())
}

/// Runs one statement and returns the rows of all its results.
pub(crate) async fn collect_rows(
    session: &mut dyn Session,
    sql: &str,
    params: &[Value],
    to: &LogTo,
) -> Result<Vec<Vec<Value>>, DbError> {
    let mut rows = Vec::new();
    execute(session, sql, params, to, Sink::Collect(&mut rows)).await?;
    Ok(rows)
}
