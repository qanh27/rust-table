//! Postgres session: each statement is
//! described with `prepare` (types, origins), then run as the same text with
//! `simple_query_raw`, so the server formats every value. The row stream is
//! fed through a bounded channel from the connection task: when our reader
//! stops, the server waits on `ClientWrite`.
//!
//! Statements with bound parameters (built by `rt-sql`, values as text with
//! `$n::text::<type>` casts) go through the extended protocol, whose rows are
//! binary: [`binary_cell`] prints the common types as the server's text
//! output would and refuses the rest. TLS: [`crate::tls`].

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt as _, pin_mut};
use rt_core::{
    ColumnMeta, ColumnOrigin, ColumnType, ConnectionConfig, DbError, Endpoint, Product, Secret,
    ServerInfo, TlsMode, TypeCategory, Value, Version,
};
use rt_sql::Dialect;
use tokio_postgres::config::SslMode;
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::{FromSql, Kind, ToSql, Type};
use tokio_postgres::{
    AsyncMessage, CancelToken, Client, Config, NoTls, SimpleQueryMessage, Socket, Statement,
};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::errors::from_sqlstate;
use crate::session::{Cancel, CancelHandle, ExecOutcome, ResultEvent, ResultTx, Sender, Session};
use crate::tls;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct PgSession {
    server: ServerInfo,
    client: Client,
    dialect: Dialect,
    /// For cancel requests, which open their own connection.
    tls: Option<PgTls>,
    /// Notices (`RAISE NOTICE`, warnings) from the connection task, in order.
    notices: async_channel::Receiver<String>,
    /// Cursors declared so far, to name the next (`run_bound_text`).
    cursors: u64,
}

/// Notices kept between reads; more are dropped (a loop raising thousands).
const NOTICES: usize = 256;

pub(crate) async fn connect(
    cfg: &ConnectionConfig,
    secret: Option<&Secret>,
    via: Option<SocketAddr>,
) -> Result<Box<dyn Session>, DbError> {
    let mut config = Config::new();
    match (via, &cfg.endpoint) {
        (Some(local), _) => {
            config.host(local.ip().to_string()).port(local.port());
        }
        (None, Endpoint::Tcp { host, port }) => {
            config.host(host).port(*port);
        }
        // A directory: the socket file is `<dir>/.s.PGSQL.<port>`.
        (None, Endpoint::Socket(dir)) => {
            config.host_path(dir);
        }
        (None, Endpoint::File(_)) => {
            return Err(DbError::Connect(
                "a Postgres connection needs a host or a socket directory".into(),
            ));
        }
    }
    let host = tls::cert_host(cfg);
    let tls = tls::client_config(&cfg.tls)?.map(|c| PgTls {
        connect: MakeRustlsConnect::new(c),
        host: host.clone(),
    });
    config.ssl_mode(match cfg.tls.mode {
        TlsMode::Disable => SslMode::Disable,
        TlsMode::Prefer => SslMode::Prefer,
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => SslMode::Require,
    });
    if let Some(user) = &cfg.user {
        config.user(user);
    }
    if let Some(db) = &cfg.database {
        config.dbname(db);
    }
    if let Some(secret) = secret {
        config.password(secret.expose());
    }
    config
        .application_name("rust-table")
        .connect_timeout(CONNECT_TIMEOUT);
    let started = match &tls {
        Some(t) => start(&config, t.clone()).await,
        None => start(&config, NoTls).await,
    };
    let (client, notices, reported) = started.map_err(|e| connect_error(e, &host))?;
    let server = match reported.as_deref().and_then(reported_version) {
        Some(version) => ServerInfo {
            product: Product::Postgres,
            version,
        },
        None => server_info(&client).await?,
    };
    Ok(Box::new(PgSession {
        dialect: Dialect::sql(&server)?,
        server,
        client,
        notices,
        tls,
        cursors: 0,
    }))
}

/// Connects, then drives the connection on a task that forwards its notices;
/// the task ends when the client is dropped or the server goes away.
async fn start<T>(
    config: &Config,
    tls: T,
) -> Result<(Client, async_channel::Receiver<String>, Option<String>), tokio_postgres::Error>
where
    T: MakeTlsConnect<Socket>,
    T::Stream: Send + 'static,
{
    let (client, mut connection) = config.connect(tls).await?;
    // Reported while connecting: no round trip to ask for it.
    let reported = connection.parameter("server_version").map(str::to_owned);
    let (notice_tx, notices) = async_channel::bounded(NOTICES);
    tokio::spawn(async move {
        let mut messages = futures_util::stream::poll_fn(move |cx| connection.poll_message(cx));
        while let Some(Ok(message)) = messages.next().await {
            if let AsyncMessage::Notice(n) = message {
                // Only the message: DETAIL can quote values.
                let _ = notice_tx.try_send(format!("{}: {}", n.severity(), n.message()));
            }
        }
    });
    Ok((client, notices, reported))
}

/// rustls for Postgres, checking the certificate against `host` rather than
/// the address connected to (a tunnel's local port).
#[derive(Clone)]
struct PgTls {
    connect: MakeRustlsConnect,
    host: String,
}

impl MakeTlsConnect<Socket> for PgTls {
    type Stream = <MakeRustlsConnect as MakeTlsConnect<Socket>>::Stream;
    type TlsConnect = <MakeRustlsConnect as MakeTlsConnect<Socket>>::TlsConnect;
    type Error = <MakeRustlsConnect as MakeTlsConnect<Socket>>::Error;

    fn make_tls_connect(&mut self, _address: &str) -> Result<Self::TlsConnect, Self::Error> {
        <MakeRustlsConnect as MakeTlsConnect<Socket>>::make_tls_connect(
            &mut self.connect,
            &self.host,
        )
    }
}

/// A cancel request opens a connection of its own, with the session's TLS.
async fn cancel(token: &CancelToken, tls: &Option<PgTls>) -> Result<(), tokio_postgres::Error> {
    match tls {
        Some(t) => token.cancel_query(t.clone()).await,
        None => token.cancel_query(NoTls).await,
    }
}

/// The version the server reported while connecting (`server_version`,
/// "17.2 (Debian 17.2-1.pgdg120+1)"), as `server_version_num` would give it:
/// major and minor, Postgres 10 and later. `None` for anything else (a
/// beta, an older server, a look-alike): then it is asked. Reading it here
/// saves a round trip on every session's connect.
fn reported_version(text: &str) -> Option<Version> {
    let number = text.split_whitespace().next()?;
    let mut parts = number.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    (major >= 10 && parts.next().is_none()).then(|| Version::new(major, minor, 0))
}

async fn server_info(client: &Client) -> Result<ServerInfo, DbError> {
    let rows = client
        .simple_query(rt_sql::engines::postgres::SERVER_VERSION)
        .await
        .map_err(|e| error(&e))?;
    let num: u32 = rows
        .iter()
        .find_map(|m| match m {
            SimpleQueryMessage::Row(r) => r.get(0).and_then(|v| v.parse().ok()),
            _ => None,
        })
        .ok_or_else(|| DbError::Connect("the server did not report its version".into()))?;
    // 170012 → 17.12 (Postgres 10 and later).
    Ok(ServerInfo {
        product: Product::Postgres,
        version: Version::new(num / 10_000, num % 10_000, 0),
    })
}

/// Errors while connecting: classified where the server said why (password,
/// unknown database), otherwise the client's reason (refused, timeout, DNS).
fn connect_error(e: tokio_postgres::Error, host: &str) -> DbError {
    if let Some(reason) = tls::failure(&e, host) {
        return reason;
    }
    match e.as_db_error() {
        Some(_) => crate::errors::as_connect(error(&e)),
        None => DbError::Connect(e.to_string()),
    }
}

/// The server's message only: `DETAIL` can quote row values ("Key (id)=(1)
/// already exists"), so it is never included.
fn error(e: &tokio_postgres::Error) -> DbError {
    if let Some(db) = e.as_db_error() {
        let mut err = from_sqlstate(db.code().code(), db.message());
        match &mut err {
            DbError::Syntax { position, .. } | DbError::Other { position, .. } => {
                if let Some(tokio_postgres::error::ErrorPosition::Original(p)) = db.position() {
                    *position = Some(*p);
                }
            }
            DbError::Constraint { constraint, .. } => {
                *constraint = db.constraint().map(str::to_string);
            }
            _ => {}
        }
        return err;
    }
    if e.is_closed() {
        return DbError::ConnectionLost;
    }
    DbError::other(e.to_string())
}

impl PgSession {
    async fn forward_notices(&self, out: &ResultTx) -> Result<(), ()> {
        while let Ok(n) = self.notices.try_recv() {
            out.send(ResultEvent::Notice(n)).await.map_err(|_| ())?;
        }
        Ok(())
    }

    /// One statement: described with `prepare`, then run as text (or bound).
    async fn execute_one(
        &mut self,
        sql: &str,
        params: &[Value],
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        // A session setting (`SET`, `RESET`) has no rows to describe: run
        // it at once, one round trip, not two (every session's
        // own `SET standard_conforming_strings` paid for a description).
        if params.is_empty() && !rt_sql::session::counts_rows(&self.dialect, sql) {
            let outcome = self.run_text(sql, None, out).await;
            if matches!(outcome, Ok(ExecOutcome::Completed))
                && self.forward_notices(out).await.is_err()
            {
                return Ok(ExecOutcome::Abandoned);
            }
            return outcome;
        }
        let described = self.client.prepare(sql).await;
        if !params.is_empty() {
            let stmt = described.map_err(|e| error(&e))?;
            return self.run_bound(sql, &stmt, params, out).await;
        }
        let outcome = match described {
            Ok(stmt) => {
                let columns = self.columns(&stmt);
                self.run_text(sql, Some(columns), out).await
            }
            // A lost connection or a syntax error: running it again says the same.
            Err(e)
                if e.is_closed() || e.as_db_error().is_some_and(|d| d.code().code() == "42601") =>
            {
                Err(error(&e))
            }
            // Some statements run but can't be described: names only. In a
            // transaction the failed description has already failed it, so
            // the run can only say so: the description's error is the one
            // that tells why.
            Err(e) => match self.run_text(sql, None, out).await {
                Err(DbError::Other { code: Some(c), .. })
                    if Some(c.as_str()) == self.dialect.failed_transaction =>
                {
                    Err(error(&e))
                }
                other => other,
            },
        };
        // A notice raised as the statement ended still belongs to it.
        if matches!(outcome, Ok(ExecOutcome::Completed)) && self.forward_notices(out).await.is_err()
        {
            return Ok(ExecOutcome::Abandoned);
        }
        outcome
    }

    fn columns(&self, stmt: &Statement) -> Vec<ColumnMeta> {
        stmt.columns()
            .iter()
            .map(|c| {
                let ty = c.type_();
                let category = if matches!(ty.kind(), Kind::Enum(_)) {
                    TypeCategory::Enum
                } else {
                    self.dialect.type_category(ty.name())
                };
                ColumnMeta {
                    name: c.name().to_string(),
                    ty: ColumnType {
                        engine_name: ty.name().to_string(),
                        category,
                    },
                    origin: match (c.table_oid(), c.column_id()) {
                        (Some(table_oid), Some(attnum)) => {
                            Some(ColumnOrigin::PgAttribute { table_oid, attnum })
                        }
                        _ => None,
                    },
                    nullable: None,
                }
            })
            .collect()
    }

    /// The statement as text, streamed: `described` are its columns from
    /// `prepare`, or `None` if it could not be described (names only then).
    async fn run_text(
        &mut self,
        sql: &str,
        described: Option<Vec<ColumnMeta>>,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let stream = self
            .client
            .simple_query_raw(sql)
            .await
            .map_err(|e| error(&e))?;
        pin_mut!(stream);
        let reads_only = rt_sql::session::reads_only(&self.dialect, sql);
        let mut described = described;
        let mut to = Sender::new(out);
        while let Some(message) = stream.next().await {
            // Notices the server sent before this message come first.
            if self.forward_notices(out).await.is_err() {
                let _ = cancel(&self.client.cancel_token(), &self.tls).await;
                return Ok(ExecOutcome::Abandoned);
            }
            let sent = match message.map_err(|e| error(&e))? {
                SimpleQueryMessage::RowDescription(cols) => {
                    let columns = match described.take() {
                        Some(c) if c.len() == cols.len() => c,
                        _ => cols
                            .iter()
                            .map(|c| ColumnMeta {
                                name: c.name().to_string(),
                                ty: ColumnType {
                                    engine_name: String::new(),
                                    category: TypeCategory::Other,
                                },
                                origin: None,
                                nullable: None,
                            })
                            .collect(),
                    };
                    to.columns(columns).await
                }
                SimpleQueryMessage::Row(row) => {
                    let mut cells = Vec::with_capacity(row.len());
                    for i in 0..row.len() {
                        let cell = row.try_get(i).map_err(|e| error(&e))?;
                        cells.push(cell.map_or(Value::Null, Value::text));
                    }
                    to.row(cells).await
                }
                SimpleQueryMessage::CommandComplete(n) => to.done((!reads_only).then_some(n)).await,
                _ => Ok(()),
            };
            if sent.is_err() {
                // Nobody reads: stop the server instead of reading the rest.
                let _ = cancel(&self.client.cancel_token(), &self.tls).await;
                return Ok(ExecOutcome::Abandoned);
            }
        }
        Ok(ExecOutcome::Completed)
    }

    /// A parameterised statement through the extended protocol: text values,
    /// typed by the `$n::text::<type>` casts `rt-sql` writes.
    async fn run_bound(
        &mut self,
        sql: &str,
        stmt: &Statement,
        params: &[Value],
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        // Rows of a type `binary_cell` can't print: read through a cursor.
        if !stmt.columns().iter().all(|c| prints_binary(c.type_())) {
            return self.run_bound_text(sql, stmt, params, out).await;
        }
        let bound = bind(params)?;
        let args = bound.iter().map(|b| &**b as &(dyn ToSql + Sync));
        if stmt.columns().is_empty() {
            let n = self
                .client
                .execute_raw(stmt, args)
                .await
                .map_err(|e| error(&e))?;
            let sent = Sender::new(out).done(Some(n)).await;
            return Ok(if sent.is_err() {
                ExecOutcome::Abandoned
            } else {
                ExecOutcome::Completed
            });
        }
        let types: Vec<Type> = stmt.columns().iter().map(|c| c.type_().clone()).collect();
        let stream = self
            .client
            .query_raw(stmt, args)
            .await
            .map_err(|e| error(&e))?;
        pin_mut!(stream);
        let mut to = Sender::new(out);
        let mut sent = to.columns(self.columns(stmt)).await;
        while sent.is_ok() {
            let Some(row) = stream.next().await else {
                break;
            };
            let row = row.map_err(|e| error(&e))?;
            let mut cells = Vec::with_capacity(types.len());
            for (i, ty) in types.iter().enumerate() {
                cells.push(binary_cell(&row, i, ty)?);
            }
            sent = to.row(cells).await;
        }
        if sent.is_ok() {
            sent = to.done(None).await;
        }
        if sent.is_err() {
            let _ = cancel(&self.client.cancel_token(), &self.tls).await;
            return Ok(ExecOutcome::Abandoned);
        }
        Ok(ExecOutcome::Completed)
    }

    /// A bound query whose rows are read as text: its values bound into a
    /// cursor, the cursor read with the simple protocol (`rt_sql::engines::
    /// postgres::cursor`). Columns are the statement's own, as described.
    async fn run_bound_text(
        &mut self,
        sql: &str,
        stmt: &Statement,
        params: &[Value],
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        use rt_sql::engines::postgres::cursor;
        self.cursors += 1;
        let name = format!("rt_bound_{}", self.cursors);
        let declare = self
            .client
            .prepare(&cursor::declare(&self.dialect, &name, sql))
            .await
            .map_err(|e| error(&e))?;
        let bound = bind(params)?;
        let args = bound.iter().map(|b| &**b as &(dyn ToSql + Sync));
        self.client
            .execute_raw(&declare, args)
            .await
            .map_err(|e| error(&e))?;
        let columns = self.columns(stmt);
        let outcome = self
            .run_text(&cursor::fetch_all(&self.dialect, &name), Some(columns), out)
            .await;
        // In an aborted transaction this fails too; the cursor goes with it.
        let _ = self
            .client
            .batch_execute(&cursor::close(&self.dialect, &name))
            .await;
        outcome
    }
}

/// The values as tokio-postgres binds them: text, bytes or NULL.
fn bind(params: &[Value]) -> Result<Vec<Box<dyn ToSql + Sync + Send + '_>>, DbError> {
    params
        .iter()
        .map(|p| -> Result<Box<dyn ToSql + Sync + Send + '_>, DbError> {
            Ok(match p {
                Value::Null | Value::Missing => Box::new(None::<&str>),
                Value::Bson(_) => return Err(crate::errors::document_param()),
                Value::Text(t) => Box::new(&**t),
                Value::Bytes(b) => Box::new(&**b),
                Value::Truncated { .. } => {
                    return Err(crate::errors::truncated_param());
                }
            })
        })
        .collect()
}

/// How [`binary_cell`] prints a type's binary form; `None` for a type it
/// doesn't print. Not floats: Postgres prints them its own way (`1e+20`, a
/// `real` as `1.1`), and the row key's text must be the server's for
/// `key_predicate` to find the row. One list (the check and the printer
/// each listed the types).
#[derive(Clone, Copy)]
enum Bin {
    Utf8,
    Bool,
    Char,
    I16,
    I32,
    I64,
    U32,
    Bytea,
}

fn binary_kind(ty: &Type) -> Option<Bin> {
    if matches!(ty.kind(), Kind::Enum(_)) {
        return Some(Bin::Utf8);
    }
    Some(match *ty {
        Type::TEXT | Type::VARCHAR | Type::NAME | Type::BPCHAR | Type::UNKNOWN => Bin::Utf8,
        Type::BOOL => Bin::Bool,
        Type::CHAR => Bin::Char,
        Type::INT2 => Bin::I16,
        Type::INT4 => Bin::I32,
        Type::INT8 => Bin::I64,
        Type::OID | Type::XID | Type::CID => Bin::U32,
        Type::BYTEA => Bin::Bytea,
        _ => return None,
    })
}

fn prints_binary(ty: &Type) -> bool {
    binary_kind(ty).is_some()
}

/// A column's bytes as sent, whatever its type.
struct Raw<'a>(&'a [u8]);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Raw(raw))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// One binary-format value as the server's text output prints it, for the
/// types catalog queries and `rt-sql`'s reads return; other types are
/// refused, to be cast to `text` in the SQL.
fn binary_cell(row: &tokio_postgres::Row, i: usize, ty: &Type) -> Result<Value, DbError> {
    let Some(Raw(b)) = row
        .try_get::<_, Option<Raw<'_>>>(i)
        .map_err(|e| error(&e))?
    else {
        return Ok(Value::Null);
    };
    let bad = || DbError::other(format!("the server sent a malformed {} value", ty.name()));
    let Some(kind) = binary_kind(ty) else {
        return Err(DbError::other(format!(
            "a statement with parameters can't return {} values yet; cast the column to text",
            ty.name()
        )));
    };
    let text = match kind {
        Bin::Utf8 => std::str::from_utf8(b).map_err(|_| bad())?.to_string(),
        Bin::Bool => if b.first().ok_or_else(bad)? != &0 {
            "t"
        } else {
            "f"
        }
        .to_string(),
        Bin::Char => char::from(*b.first().ok_or_else(bad)?).to_string(),
        Bin::I16 => i16::from_be_bytes(b.try_into().map_err(|_| bad())?).to_string(),
        Bin::I32 => i32::from_be_bytes(b.try_into().map_err(|_| bad())?).to_string(),
        Bin::I64 => i64::from_be_bytes(b.try_into().map_err(|_| bad())?).to_string(),
        Bin::U32 => u32::from_be_bytes(b.try_into().map_err(|_| bad())?).to_string(),
        Bin::Bytea => {
            let mut hex = String::with_capacity(2 + b.len() * 2);
            hex.push_str("\\x");
            for byte in b {
                hex.push_str(&format!("{byte:02x}"));
            }
            hex
        }
    };
    Ok(Value::text(&text))
}

/// Postgres' spelling of the special values; others print alike.
struct PgCancel(CancelToken, Option<PgTls>);

#[async_trait::async_trait]
impl Cancel for PgCancel {
    async fn cancel(&self) -> Result<(), DbError> {
        cancel(&self.0, &self.1).await.map_err(|e| error(&e))
    }
}

#[async_trait::async_trait]
impl Session for PgSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    async fn execute(
        &mut self,
        statement: &rt_core::Statement,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let (sql, params) = crate::session::sql_of(statement, &self.server)?;
        // Stale notices (startup SQL, an abandoned statement) aren't this one's.
        while self.notices.try_recv().is_ok() {}
        // `prepare` takes one statement: a script runs statement by statement,
        // one result each, stopping at the first error (as `psql -f` does).
        let parts = rt_sql::split(&self.dialect, sql);
        if parts.len() <= 1 || !params.is_empty() {
            return self.execute_one(sql, params, out).await;
        }
        for part in parts {
            if self.execute_one(&sql[part.sql], &[], out).await? == ExecOutcome::Abandoned {
                return Ok(ExecOutcome::Abandoned);
            }
        }
        Ok(ExecOutcome::Completed)
    }

    /// All sent before the first answer, each parsed, bound and run in one
    /// message (`query_typed`, its parameters text), so a table's structure
    /// costs one round trip, not two per statement (seven
    /// statements, 14 round trips). `None` when a parameter isn't text or a
    /// column has a type [`binary_cell`] doesn't print: one by one then.
    async fn read_all(
        &mut self,
        statements: &[rt_sql::Sql],
    ) -> Option<Vec<Result<Vec<Vec<Value>>, DbError>>> {
        let text = |v: &Value| matches!(v, Value::Null | Value::Text(_));
        if !statements.iter().all(|s| s.params.iter().all(text)) {
            return None;
        }
        let client = &self.client;
        let runs = statements.iter().map(|s| async move {
            let bound = bind(&s.params)?;
            let rows: Vec<tokio_postgres::Row> = client
                .query_typed_raw(&s.text, bound.into_iter().map(|b| (b, Type::TEXT)))
                .await
                .map_err(|e| error(&e))?
                .try_collect()
                .await
                .map_err(|e| error(&e))?;
            Ok::<_, DbError>(rows)
        });
        let mut results = Vec::with_capacity(statements.len());
        for rows in futures_util::future::join_all(runs).await {
            let rows = match rows {
                Ok(rows) => rows,
                Err(e) => {
                    results.push(Err(e));
                    continue;
                }
            };
            let mut values = Vec::with_capacity(rows.len());
            for row in &rows {
                let mut cells = Vec::with_capacity(row.len());
                for (i, c) in row.columns().iter().enumerate() {
                    if !prints_binary(c.type_()) {
                        return None;
                    }
                    cells.push(binary_cell(row, i, c.type_()));
                }
                values.push(cells.into_iter().collect::<Result<Vec<_>, _>>());
            }
            results.push(values.into_iter().collect());
        }
        Some(results)
    }

    fn cancel_handle(&self) -> CancelHandle {
        CancelHandle::new(PgCancel(self.client.cancel_token(), self.tls.clone()))
    }

    /// Not reported by `tokio-postgres`: the service tracks it from
    /// `rt_sql::session::transaction_effect`.
    fn in_transaction(&self) -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `server_version_num` would give: 170002 is 17.2.
    #[test]
    fn the_reported_version_reads_as_major_and_minor() {
        let v = |s| reported_version(s);
        assert_eq!(
            v("17.2 (Debian 17.2-1.pgdg120+1)"),
            Some(Version::new(17, 2, 0))
        );
        assert_eq!(v("14.15"), Some(Version::new(14, 15, 0)));
        for asked in ["16beta1", "9.6.24", "13.0.0", "", "PostgreSQL", "17"] {
            assert_eq!(v(asked), None, "{asked}");
        }
    }
}
