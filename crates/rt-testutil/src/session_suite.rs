//! The shared session suite: the behaviour every [`Session`] must have,
//! written once and run against the fake and each engine. Each
//! check takes the session and gives it back, so one session
//! goes through all of them and must stay usable after a cancel or an error.

use std::time::Duration;

use rt_core::DbError;
use rt_driver::{ExecOutcome, ResultEvent, ResultRx, Session, result_channel};
use tokio::time::timeout;

/// The engine's spelling of the statements the suite needs.
#[derive(Debug, Clone, Copy)]
pub struct SuiteSql {
    /// One column, rows `1..=n`.
    pub rows: fn(u64) -> String,
    /// Runs for well over a second unless cancelled.
    pub slow: &'static str,
    pub syntax_error: &'static str,
    /// A cancelled statement may complete instead of failing (MySQL `SLEEP()`
    /// returns 1); the check then only requires that it stops promptly.
    pub cancel_may_complete: bool,
}

type Boxed = Box<dyn Session>;

const DEADLINE: Duration = Duration::from_secs(10);

/// Every check in order. Panics on the first failure.
pub async fn run_all(session: Boxed, sql: &SuiteSql) -> Boxed {
    let s = stream(session, sql).await;
    let s = backpressure(s, sql).await;
    let s = abandon(s, sql).await;
    let s = cancel(s, sql).await;
    error_mapping(s, sql).await
}

/// Reads everything; returns the row count and whether `Done` came last.
async fn drain(rx: &ResultRx) -> (u64, bool) {
    let mut rows = 0;
    let mut done = false;
    while let Ok(event) = rx.recv().await {
        assert!(!done, "an event after Done: {event:?}");
        match event {
            ResultEvent::Rows(batch) => rows += batch.len() as u64,
            ResultEvent::Done { .. } => done = true,
            ResultEvent::Columns(_) | ResultEvent::Notice(_) => {}
        }
    }
    (rows, done)
}

async fn run(mut s: Boxed, sql: String) -> (Boxed, Result<ExecOutcome, DbError>, ResultRx) {
    let (tx, rx) = result_channel();
    let result = s
        .execute(&rt_core::Statement::sql(&sql, Vec::new()), &tx)
        .await;
    (s, result, rx)
}

/// Columns first, then every row in batches, then `Done`.
pub async fn stream(s: Boxed, sql: &SuiteSql) -> Boxed {
    let (tx, rx) = result_channel();
    let query = (sql.rows)(2_500);
    let task = tokio::spawn(async move {
        let mut s = s;
        let result = s
            .execute(&rt_core::Statement::sql(&query, Vec::new()), &tx)
            .await;
        (s, result)
    });
    let first = timeout(DEADLINE, rx.recv()).await;
    assert!(
        matches!(first, Ok(Ok(ResultEvent::Columns(ref c))) if c.len() == 1),
        "first event is the column list: {first:?}"
    );
    let (rows, done) = timeout(DEADLINE, drain(&rx)).await.unwrap_or_default();
    assert_eq!((rows, done), (2_500, true));
    let (s, result) = join(task).await;
    assert_eq!(result, Ok(ExecOutcome::Completed));
    s
}

/// A reader that stops reading stops the session: it neither finishes nor
/// buffers past the channel. Reading on gets every row.
pub async fn backpressure(s: Boxed, sql: &SuiteSql) -> Boxed {
    let (tx, rx) = result_channel();
    let n = 100_000;
    let query = (sql.rows)(n);
    let task = tokio::spawn(async move {
        let mut s = s;
        let result = s
            .execute(&rt_core::Statement::sql(&query, Vec::new()), &tx)
            .await;
        (s, result)
    });
    assert!(matches!(
        timeout(DEADLINE, rx.recv()).await,
        Ok(Ok(ResultEvent::Columns(_)))
    ));
    // Waits for the channel to fill (no fixed sleep).
    let full = timeout(DEADLINE, async {
        while Some(rx.len()) != rx.capacity() && !task.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(full.is_ok(), "the channel never filled");
    assert!(
        !task.is_finished(),
        "execute finished while nobody read: it buffered the result"
    );
    assert_eq!(
        Some(rx.len()),
        rx.capacity(),
        "the channel is full and waiting"
    );
    let (rows, done) = timeout(DEADLINE, drain(&rx)).await.unwrap_or_default();
    assert_eq!((rows, done), (n, true));
    let (s, result) = join(task).await;
    assert_eq!(result, Ok(ExecOutcome::Completed));
    s
}

/// Dropping the receiver mid-result ends `execute` promptly with `Abandoned`,
/// and the next statement runs normally.
pub async fn abandon(s: Boxed, sql: &SuiteSql) -> Boxed {
    let (tx, rx) = result_channel();
    let query = (sql.rows)(10_000_000);
    let task = tokio::spawn(async move {
        let mut s = s;
        let result = s
            .execute(&rt_core::Statement::sql(&query, Vec::new()), &tx)
            .await;
        (s, result)
    });
    assert!(matches!(
        timeout(DEADLINE, rx.recv()).await,
        Ok(Ok(ResultEvent::Columns(_)))
    ));
    assert!(matches!(
        timeout(DEADLINE, rx.recv()).await,
        Ok(Ok(ResultEvent::Rows(_)))
    ));
    drop(rx);
    let (s, result) = timeout(Duration::from_secs(2), join(task))
        .await
        .unwrap_or_else(|_| panic!("execute kept reading after the receiver was dropped"));
    assert_eq!(result, Ok(ExecOutcome::Abandoned));
    still_usable(s, sql).await
}

/// The cancel handle, used from another task, stops a running statement.
pub async fn cancel(s: Boxed, sql: &SuiteSql) -> Boxed {
    let handle = s.cancel_handle();
    let (tx, rx) = result_channel();
    let slow = sql.slow;
    let task = tokio::spawn(async move {
        let mut s = s;
        let result = s
            .execute(&rt_core::Statement::sql(slow, Vec::new()), &tx)
            .await;
        (s, result)
    });
    // Read whatever comes: a statement that completes on cancel still sends rows.
    let reader = tokio::spawn(async move { drain(&rx).await });
    // A cancel that reaches the server before the statement does is lost:
    // cancel again until it stops (no fixed sleep).
    let stopped = timeout(Duration::from_secs(3), async {
        while !task.is_finished() {
            assert_eq!(handle.cancel().await, Ok(()));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert!(
        stopped.is_ok(),
        "the statement did not stop within 3 s of cancel"
    );
    let (s, result) = timeout(Duration::from_secs(3), join(task))
        .await
        .unwrap_or_else(|_| panic!("the statement did not stop within 3 s of cancel"));
    match result {
        Err(DbError::Cancelled) => {}
        Ok(_) if sql.cancel_may_complete => {}
        other => panic!("expected Cancelled, got {other:?}"),
    }
    reader.abort();
    still_usable(s, sql).await
}

/// A syntax error comes back classified, and the session goes on.
pub async fn error_mapping(s: Boxed, sql: &SuiteSql) -> Boxed {
    let (s, result, _rx) = run(s, sql.syntax_error.to_string()).await;
    assert!(
        matches!(result, Err(DbError::Syntax { .. })),
        "expected Syntax, got {result:?}"
    );
    still_usable(s, sql).await
}

/// Runs one statement and reads every event while it runs.
pub async fn collect(
    s: &mut Boxed,
    sql: &str,
    params: &[rt_core::Value],
) -> (Result<ExecOutcome, DbError>, Vec<ResultEvent>) {
    let (tx, rx) = result_channel();
    let run = async {
        let result = s
            .execute(&rt_core::Statement::sql(sql, params.to_vec()), &tx)
            .await;
        drop(tx);
        result
    };
    let read = async {
        let mut events = Vec::new();
        while let Ok(e) = rx.recv().await {
            events.push(e);
        }
        events
    };
    tokio::join!(run, read)
}

async fn still_usable(s: Boxed, sql: &SuiteSql) -> Boxed {
    let (tx, rx) = result_channel();
    let query = (sql.rows)(1);
    let task = tokio::spawn(async move {
        let mut s = s;
        let result = s
            .execute(&rt_core::Statement::sql(&query, Vec::new()), &tx)
            .await;
        (s, result)
    });
    let (rows, done) = timeout(DEADLINE, drain(&rx)).await.unwrap_or_default();
    assert_eq!((rows, done), (1, true), "the session works after the check");
    let (s, result) = join(task).await;
    assert_eq!(result, Ok(ExecOutcome::Completed));
    s
}

async fn join(
    task: tokio::task::JoinHandle<(Boxed, Result<ExecOutcome, DbError>)>,
) -> (Boxed, Result<ExecOutcome, DbError>) {
    match task.await {
        Ok(out) => out,
        Err(e) => panic!("execute panicked: {e}"),
    }
}
