//! SQLite session: the `Connection` lives on
//! one dedicated thread; `execute` sends it a request and awaits the reply,
//! while rows stream back through the bounded result channel. When the reader
//! stops, `send_blocking` blocks and SQLite stops stepping.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;

use rt_core::{
    ColumnMeta, ColumnOrigin, ColumnType, ConnectionConfig, DbError, Endpoint, Product, SafeMode,
    ServerInfo, TableRef, Value, Version,
};
use rt_sql::Dialect;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle, OpenFlags};

use crate::errors::from_sqlite;
use crate::session::{Cancel, CancelHandle, ExecOutcome, ResultTx, Sender, Session};

struct Request {
    sql: String,
    params: Vec<Value>,
    out: ResultTx,
    /// The result, and whether the connection is in autocommit mode afterwards.
    reply: async_channel::Sender<(Result<ExecOutcome, DbError>, bool)>,
}

pub(crate) struct SqliteSession {
    server: ServerInfo,
    requests: mpsc::Sender<Request>,
    interrupt: Arc<InterruptHandle>,
    in_transaction: bool,
}

/// Opens the file (never creates it: a new database is its own action). Safe
/// mode Read-only opens it `SQLITE_OPEN_READONLY`, so SQLite itself refuses writes.
pub(crate) async fn connect(cfg: &ConnectionConfig) -> Result<Box<dyn Session>, DbError> {
    let Endpoint::File(path) = &cfg.endpoint else {
        return Err(DbError::Connect(
            "a SQLite connection needs a database file".into(),
        ));
    };
    let flags = if cfg.safe_mode == SafeMode::ReadOnly {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let path: PathBuf = path.clone();
    let n = u32::try_from(rusqlite::version_number()).unwrap_or(0);
    let server = ServerInfo {
        product: Product::Sqlite,
        version: Version::new(n / 1_000_000, n / 1_000 % 1_000, n % 1_000),
    };
    let dialect = Dialect::sql(&server)?;
    let (requests, incoming) = mpsc::channel::<Request>();
    let (ready_tx, ready_rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("rt-sqlite-session".into())
        .spawn(move || match open(&path, flags) {
            Ok(conn) => {
                if ready_tx
                    .send_blocking(Ok(conn.get_interrupt_handle()))
                    .is_ok()
                {
                    serve(&conn, &incoming, &dialect);
                }
            }
            Err(e) => {
                let _ = ready_tx.send_blocking(Err(e));
            }
        })
        .map_err(|e| DbError::Connect(e.to_string()))?;
    let interrupt = ready_rx
        .recv()
        .await
        .map_err(|_| DbError::ConnectionLost)??;
    Ok(Box::new(SqliteSession {
        server,
        requests,
        interrupt: Arc::new(interrupt),
        in_transaction: false,
    }))
}

/// Opens and reads the schema once, so a file that isn't a database (or is
/// encrypted) fails here rather than at the first query.
fn open(path: &PathBuf, flags: OpenFlags) -> Result<Connection, DbError> {
    let connect_error = |e: rusqlite::Error| crate::errors::as_connect(from_sqlite(&e));
    let conn = Connection::open_with_flags(path, flags).map_err(connect_error)?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
        .map_err(connect_error)?;
    Ok(conn)
}

fn serve(conn: &Connection, incoming: &mpsc::Receiver<Request>, dialect: &Dialect) {
    // Ends when the session (the only sender) is dropped.
    while let Ok(req) = incoming.recv() {
        let result = run(conn, &req.sql, &req.params, &req.out, dialect);
        let _ = req.reply.send_blocking((result, conn.is_autocommit()));
    }
}

fn run(
    conn: &Connection,
    sql: &str,
    params: &[Value],
    out: &ResultTx,
    dialect: &Dialect,
) -> Result<ExecOutcome, DbError> {
    let mut stmt = conn.prepare(sql).map_err(|e| match from_sqlite(&e) {
        // SQLite gives no offset for this one: it is at the end.
        DbError::Syntax {
            message,
            code,
            position: None,
        } if message.contains("incomplete input") => DbError::Syntax {
            position: u32::try_from(sql.trim_end().chars().count() + 1).ok(),
            message,
            code,
        },
        other => other,
    })?;
    if stmt.parameter_count() != params.len() {
        return Err(DbError::other(format!(
            "the statement has {} parameters but {} values were given",
            stmt.parameter_count(),
            params.len()
        )));
    }
    for (i, p) in params.iter().enumerate() {
        let bound = match p {
            Value::Null | Value::Missing => stmt.raw_bind_parameter(i + 1, rusqlite::types::Null),
            Value::Bson(_) => return Err(crate::errors::document_param()),
            Value::Text(t) => stmt.raw_bind_parameter(i + 1, &**t),
            Value::Bytes(b) => stmt.raw_bind_parameter(i + 1, &**b),
            Value::Truncated { .. } => {
                return Err(crate::errors::truncated_param());
            }
        };
        bound.map_err(|e| from_sqlite(&e))?;
    }
    let readonly = stmt.readonly();
    let total_before = conn.total_changes();
    let column_count = stmt.column_count();
    let mut to = Sender::new(out);

    if column_count == 0 {
        stmt.raw_execute().map_err(|e| from_sqlite(&e))?;
    } else {
        // The columns are read after the first step: a statement prepared
        // before another connection's DDL is prepared again there, and
        // before it gives the old columns (`SELECT *` after `ALTER TABLE …
        // ADD COLUMN` missed the new one).
        let mut sent: Option<usize> = None;
        let mut rows = stmt.raw_query();
        while let Some(row) = rows.next().map_err(|e| from_sqlite(&e))? {
            let count = match sent {
                Some(n) => n,
                None => {
                    let s: &rusqlite::Statement<'_> = row.as_ref();
                    let n = s.column_count();
                    if to.columns_blocking(columns(s, dialect)).is_err() {
                        return Ok(ExecOutcome::Abandoned);
                    }
                    sent = Some(n);
                    n
                }
            };
            let mut cells = Vec::with_capacity(count);
            for i in 0..count {
                cells.push(value(conn, row.get_ref(i).map_err(|e| from_sqlite(&e))?)?);
            }
            if to.row_blocking(cells).is_err() {
                // Dropping `rows` resets the statement: SQLite reads no further.
                return Ok(ExecOutcome::Abandoned);
            }
        }
        drop(rows);
        // No rows: the statement, stepped once, has its columns now.
        if sent.is_none() && to.columns_blocking(columns(&stmt, dialect)).is_err() {
            return Ok(ExecOutcome::Abandoned);
        }
    }
    // `changes()` keeps the last DML's count through DDL and BEGIN, so it is
    // read only when this statement changed rows (trigger changes count in the
    // total, not in `changes()`).
    let affected = if readonly {
        None
    } else if conn.total_changes() == total_before {
        Some(0)
    } else {
        Some(conn.changes())
    };
    // The rows left, then `Done`.
    if to.done_blocking(affected).is_err() {
        return Ok(ExecOutcome::Abandoned);
    }
    Ok(ExecOutcome::Completed)
}

fn columns(stmt: &rusqlite::Statement<'_>, dialect: &Dialect) -> Vec<ColumnMeta> {
    stmt.columns()
        .zip(stmt.columns_with_metadata())
        .map(|(c, m)| {
            let declared = c.decl_type().unwrap_or("");
            let origin = match (m.database_name(), m.table_name(), m.origin_name()) {
                (Some(db), Some(table), Some(column)) => Some(ColumnOrigin::Named {
                    table: TableRef {
                        database: Some(db.to_string()),
                        schema: None,
                        name: table.to_string(),
                    },
                    column: column.to_string(),
                }),
                _ => None,
            };
            ColumnMeta {
                name: c.name().to_string(),
                ty: ColumnType {
                    engine_name: declared.to_string(),
                    category: dialect.type_category(declared),
                },
                origin,
                // Result metadata doesn't say; the catalog does.
                nullable: None,
            }
        })
        .collect()
}

/// Text-first. A REAL is printed by SQLite itself, as
/// `sqlite3_column_text` and the `sqlite3` CLI of the same version print it
/// (`3.0`, `1.0e+17`, `Inf`, up to 17 significant digits): its rules are
/// too intricate to copy.
fn value(conn: &Connection, v: ValueRef<'_>) -> Result<Value, DbError> {
    Ok(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::text(&i.to_string()),
        ValueRef::Real(f) => {
            let text: String = conn
                .prepare_cached(rt_sql::engines::sqlite::REAL_TEXT)
                .and_then(|mut s| s.query_row([f], |r| r.get(0)))
                .map_err(|e| from_sqlite(&e))?;
            Value::text(&text)
        }
        ValueRef::Text(t) => Value::text(&String::from_utf8_lossy(t)),
        ValueRef::Blob(b) => Value::Bytes(b.into()),
    })
}

struct SqliteCancel(Arc<InterruptHandle>);

#[async_trait::async_trait]
impl Cancel for SqliteCancel {
    async fn cancel(&self) -> Result<(), DbError> {
        self.0.interrupt();
        Ok(())
    }
}

#[async_trait::async_trait]
impl Session for SqliteSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    async fn execute(
        &mut self,
        statement: &rt_core::Statement,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        let (sql, params) = crate::session::sql_of(statement, &self.server)?;
        let (reply, replies) = async_channel::bounded(1);
        self.requests
            .send(Request {
                sql: sql.to_string(),
                params: params.to_vec(),
                out: out.clone(),
                reply,
            })
            .map_err(|_| DbError::ConnectionLost)?;
        let (result, autocommit) = replies.recv().await.map_err(|_| DbError::ConnectionLost)?;
        self.in_transaction = !autocommit;
        result
    }

    fn cancel_handle(&self) -> CancelHandle {
        CancelHandle::new(SqliteCancel(self.interrupt.clone()))
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.in_transaction)
    }
}
