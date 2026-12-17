//! What the service tells the UI. Plain data from `rt-core`, through a
//! runtime-agnostic channel: `rt-app` awaits it on GPUI's executor.

use std::sync::Arc;

use rt_core::{CatalogData, ColumnMeta, DbError, ServerInfo, Value};

/// Identifies one submitted job in every event about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(pub u64);

/// One open connection: its metadata session and its tabs' sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionHandle(pub u64);

/// One session the service holds (a connection's metadata session or a tab's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub job: JobId,
    pub kind: EventKind,
}

/// A job's events, in order: `Started`; `Connected` if the job opened its
/// session (the first job on it, or a reconnecting database switch);
/// `ConfirmRequired` if the safety gate asks first (nothing more until
/// `confirm` or `reject`); then for
/// each result `ResultStarted`, `Rows`… and `ResultDone` (or one `Catalog`
/// for a catalog job); `TxState` when a user statement opened or ended a
/// transaction; `SchemaChanged` after a schema-changing statement (the
/// connection's cached catalog is gone); `Committed` or `CommitStopped` for
/// a revision; `Progress` for an export or import, and `Counted` then
/// `Imported` or `ImportStopped` for an import; `Disconnected` if the job lost the
/// session (the next job reconnects); then exactly one of `Finished` or
/// `Failed`. A job cancelled while queued, or sent to a closed
/// or lost session, gets only `Failed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Started,
    Connected(ServerInfo),
    /// The safety gate wants the user to see these statements and say yes
    /// (`SessionService::confirm`) or no (`reject`, which fails the job
    /// `Cancelled`). The statements are exactly what will run. `typed`:
    /// the name the user types to say yes (truncate or drop on
    /// production, `Decision::ConfirmTyped`). `note`: what the user must
    /// know before saying yes (a revision a standalone MongoDB server
    /// can't roll back).
    ConfirmRequired {
        statements: Vec<String>,
        typed: Option<String>,
        note: Option<String>,
    },
    ResultStarted(Arc<[ColumnMeta]>),
    Rows(Vec<Vec<Value>>),
    Notice(String),
    ResultDone {
        affected: Option<u64>,
    },
    Catalog(CatalogData),
    /// The session's transaction opened (`BEGIN`) or ended (`COMMIT`,
    /// `ROLLBACK`, or an error that ended it).
    TxState {
        open: bool,
    },
    SchemaChanged,
    /// A revision (`Job::Commit`) committed. `inserted`: its new rows as
    /// read back, with what the server filled in, in the change set's
    /// order; `None` where the row can't be found (`ReadBack::Unknown`).
    Committed {
        inserted: Vec<Option<Vec<Value>>>,
    },
    /// A revision stopped and was rolled back: at statement `statement` of
    /// its `ConfirmRequired` list, or at the COMMIT itself (`None`). The
    /// job then fails with the cause. (On a standalone MongoDB server the
    /// statements before it stay saved, and the cause says so.)
    CommitStopped {
        statement: Option<usize>,
    },
    /// The job has sent `rows` rows, its cap (`SessionService::submit_capped`):
    /// the server read is paused until `SessionService::more`, or a cancel
    /// drops the rest.
    Paused {
        rows: u64,
    },
    /// An export has written `rows` rows to its file so far; an
    /// import has inserted them.
    Progress {
        rows: u64,
    },
    /// An import's file holds `rows` rows (its header not counted), read
    /// before it asks.
    Counted {
        rows: u64,
    },
    /// An import ended with every row in: `rows` inserted, `skipped` left
    /// out (bad rows, when skipping).
    Imported {
        rows: u64,
        skipped: u64,
    },
    /// An import stopped (a failure or a cancel) at the file's row `row`
    /// (from 1, a header row counted); its open transaction was rolled
    /// back, the `kept` rows of the batches committed before stay. The job
    /// then fails with the cause.
    ImportStopped {
        row: u64,
        kept: u64,
    },
    /// The session is gone. `in_transaction`: a transaction was open and is
    /// lost (it is never replayed on the new session).
    Disconnected {
        in_transaction: bool,
    },
    Finished,
    Failed(DbError),
}

pub type EventRx = async_channel::Receiver<Event>;

impl From<rt_driver::ResultEvent> for EventKind {
    fn from(event: rt_driver::ResultEvent) -> Self {
        use rt_driver::ResultEvent;
        match event {
            ResultEvent::Columns(c) => EventKind::ResultStarted(c),
            ResultEvent::Rows(r) => EventKind::Rows(r),
            ResultEvent::Notice(n) => EventKind::Notice(n),
            ResultEvent::Done { affected } => EventKind::ResultDone { affected },
        }
    }
}
