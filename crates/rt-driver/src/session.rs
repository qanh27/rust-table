//! The one interface every engine implements.
//! Catalog reads, transactions, `USE` and startup SQL are statements built by
//! `rt-sql` and run through [`Session::execute`] like any other.

use std::sync::Arc;

use rt_core::{ColumnMeta, DbError, ServerInfo, Statement, Value};

/// Rows per [`ResultEvent::Rows`] batch.
pub const BATCH_ROWS: usize = 1_000;

/// Events the channel holds before a session waits for its reader. Small, so a
/// reader that stops at the row cap pauses the server read instead of buffering it.
pub const CHANNEL_EVENTS: usize = 2;

pub type RowBatch = Vec<Vec<Value>>;

/// Bytes of values per batch: a batch of large values is sent sooner, so a
/// paused reader holds a few batches of them, not a thousand rows' worth.
pub const BATCH_BYTES: usize = 4 << 20;

/// Rows gathered for the next [`ResultEvent::Rows`]: full at
/// [`BATCH_ROWS`] rows or [`BATCH_BYTES`] of values.
#[derive(Default)]
pub(crate) struct Batch {
    rows: RowBatch,
    bytes: usize,
}

impl Batch {
    /// Adds `row`; the batch to send when it is full.
    pub(crate) fn push(&mut self, row: Vec<Value>) -> Option<RowBatch> {
        self.bytes += row.iter().map(value_bytes).sum::<usize>();
        self.rows.push(row);
        (self.rows.len() >= BATCH_ROWS || self.bytes >= BATCH_BYTES).then(|| self.take())
    }

    /// What is left to send, if anything.
    pub(crate) fn rest(&mut self) -> Option<RowBatch> {
        (!self.rows.is_empty()).then(|| self.take())
    }

    fn take(&mut self) -> RowBatch {
        self.bytes = 0;
        std::mem::take(&mut self.rows)
    }
}

/// The reader dropped its receiver: stop reading and report `Abandoned`.
#[derive(Debug)]
pub(crate) struct Gone;

/// One statement's results on their way out: columns, rows gathered into
/// batches, then `Done` after the last batch. Each send is `Err(Gone)` once
/// nobody reads. The `_blocking` twins are for the SQLite thread.
pub(crate) struct Sender<'a> {
    out: &'a ResultTx,
    batch: Batch,
}

impl<'a> Sender<'a> {
    pub(crate) fn new(out: &'a ResultTx) -> Self {
        Sender {
            out,
            batch: Batch::default(),
        }
    }

    pub(crate) async fn columns(&self, columns: Vec<ColumnMeta>) -> Result<(), Gone> {
        self.send(ResultEvent::Columns(columns.into())).await
    }

    /// Adds a row, sending the batch once it is full.
    pub(crate) async fn row(&mut self, cells: Vec<Value>) -> Result<(), Gone> {
        match self.batch.push(cells) {
            Some(full) => self.send(ResultEvent::Rows(full)).await,
            None => Ok(()),
        }
    }

    /// Sends the rows left, then `Done`.
    pub(crate) async fn done(&mut self, affected: Option<u64>) -> Result<(), Gone> {
        if let Some(rest) = self.batch.rest() {
            self.send(ResultEvent::Rows(rest)).await?;
        }
        self.send(ResultEvent::Done { affected }).await
    }

    pub(crate) fn columns_blocking(&self, columns: Vec<ColumnMeta>) -> Result<(), Gone> {
        self.send_blocking(ResultEvent::Columns(columns.into()))
    }

    pub(crate) fn row_blocking(&mut self, cells: Vec<Value>) -> Result<(), Gone> {
        match self.batch.push(cells) {
            Some(full) => self.send_blocking(ResultEvent::Rows(full)),
            None => Ok(()),
        }
    }

    pub(crate) fn done_blocking(&mut self, affected: Option<u64>) -> Result<(), Gone> {
        if let Some(rest) = self.batch.rest() {
            self.send_blocking(ResultEvent::Rows(rest))?;
        }
        self.send_blocking(ResultEvent::Done { affected })
    }

    async fn send(&self, event: ResultEvent) -> Result<(), Gone> {
        self.out.send(event).await.map_err(|_| Gone)
    }

    fn send_blocking(&self, event: ResultEvent) -> Result<(), Gone> {
        self.out.send_blocking(event).map_err(|_| Gone)
    }
}

/// A SQL session's statement: its text and values; any other family's is
/// refused, naming the server.
pub(crate) fn sql_of<'a>(
    statement: &'a Statement,
    server: &ServerInfo,
) -> Result<(&'a str, &'a [Value]), DbError> {
    match statement {
        Statement::Sql { text, params } => Ok((text, params)),
        Statement::Mongo(_) => Err(DbError::other(format!(
            "{} doesn't run MongoDB commands",
            server.product.name()
        ))),
    }
}

fn value_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Missing => 0,
        Value::Bson(b) => b.shell().len(),
        Value::Text(t) => t.len(),
        Value::Bytes(b) => b.len(),
        Value::Truncated { prefix, .. } => prefix.len(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultEvent {
    /// Sent once, before any rows, for a statement that returns rows.
    Columns(Arc<[ColumnMeta]>),
    Rows(RowBatch),
    Notice(String),
    /// Always the last event of a completed statement.
    Done {
        affected: Option<u64>,
    },
}

/// Runtime-agnostic: async drivers `send().await`, the SQLite thread `send_blocking`.
pub type ResultTx = async_channel::Sender<ResultEvent>;
pub type ResultRx = async_channel::Receiver<ResultEvent>;

/// The bounded channel one statement's results go through.
pub fn result_channel() -> (ResultTx, ResultRx) {
    async_channel::bounded(CHANNEL_EVENTS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecOutcome {
    /// Every event, ending with `Done`, was sent.
    Completed,
    /// The reader dropped the receiver; the rest was discarded without reading it.
    Abandoned,
}

#[async_trait::async_trait]
pub trait Session: Send {
    fn server(&self) -> &ServerInfo;

    /// Runs ONE statement (the service splits scripts with `rt-sql::split`) and
    /// streams its results into `out`. A statement of another family than
    /// the session's is refused.
    async fn execute(
        &mut self,
        statement: &Statement,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError>;

    /// Stops whatever runs on this session, from another task, without
    /// depending on any other session.
    fn cancel_handle(&self) -> CancelHandle;

    /// Reads whose rows are wanted whole (catalog statements), for an
    /// engine that can send them together: each one's rows or error, in
    /// order. `None`: it can't, and the service runs them one by one through
    /// [`Session::execute`].
    async fn read_all(
        &mut self,
        _: &[rt_sql::Sql],
    ) -> Option<Vec<Result<Vec<Vec<Value>>, DbError>>> {
        None
    }

    /// Transaction status where the driver exposes it (SQLite). `None`: the
    /// service tracks it from the classifier.
    fn in_transaction(&self) -> Option<bool>;
}

/// How one engine stops a running statement: a cancel token, `KILL QUERY` on a
/// short-lived connection, or an interrupt handle.
#[async_trait::async_trait]
pub trait Cancel: Send + Sync {
    async fn cancel(&self) -> Result<(), DbError>;
}

#[derive(Clone)]
pub struct CancelHandle(Arc<dyn Cancel>);

impl CancelHandle {
    pub fn new(cancel: impl Cancel + 'static) -> Self {
        CancelHandle(Arc::new(cancel))
    }

    /// Asks the server to stop the running statement. Returns once the request
    /// is sent; `execute` then ends with `DbError::Cancelled` (or, for a MySQL
    /// `SLEEP()`, completes: the service marks it cancelled because it asked).
    pub async fn cancel(&self) -> Result<(), DbError> {
        self.0.cancel().await
    }
}

impl std::fmt::Debug for CancelHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelHandle")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A batch is full at `BATCH_ROWS` rows or at
    /// `BATCH_BYTES` of values, whichever comes first.
    #[test]
    fn batches_by_rows_and_bytes() {
        let mut b = Batch::default();
        let small = || vec![Value::text("x"), Value::Null];
        for _ in 1..BATCH_ROWS {
            assert!(b.push(small()).is_none());
        }
        assert_eq!(b.push(small()).map(|r| r.len()), Some(BATCH_ROWS));
        assert!(b.rest().is_none());
        let big = || vec![Value::Bytes(vec![0u8; BATCH_BYTES / 3 + 1].into())];
        assert!(b.push(big()).is_none());
        assert!(b.push(big()).is_none());
        assert_eq!(b.push(big()).map(|r| r.len()), Some(3));
        assert!(b.push(small()).is_none());
        assert_eq!(b.rest().map(|r| r.len()), Some(1));
    }
}
