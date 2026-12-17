//! A scripted [`Session`] for service and UI tests, and the reference the
//! shared suite is checked against. It understands a few statements:
//!
//! | Statement | Result |
//! |-----------|--------|
//! | `SELECT rows <n>` | one column `n`, rows `1..=n` in batches |
//! | `SELECT sleep` | runs until cancelled (`DbError::Cancelled`), at most 30 s |
//! | `SELECT sleep_completes` | like MySQL `SLEEP()`: a cancel makes it complete normally |
//! | `SELECT late_sleep` | `SELECT sleep` that loses a cancel sent in its first 50 ms, like a server that gets the cancel before the statement |
//! | `SELECT panic` | panics (a driver bug), for the service's panic handling |
//! | `UPDATE <n>` | `Done { affected: Some(n) }` |
//! | `BEGIN`, `COMMIT`, `ROLLBACK` | transaction status |
//! | `SET …`, `USE …` | `Done { affected: None }` |
//! | `SELECT die` | the connection drops: `ConnectionLost`, now and for every later statement |
//! | anything naming `slow_commit` | waits 200 ms, then affects one row whatever a cancel says (a revision cancelled as it finishes) |
//! | anything naming `rollback_fails` | `DbError::Syntax`, and the next `ROLLBACK` fails too (a revision that can't be undone in place) |
//! | anything starting `SELEC ` | `DbError::Syntax` |

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rt_core::{ColumnMeta, ColumnType, DbError, Product, ServerInfo, TypeCategory, Value, Version};
use rt_driver::{BATCH_ROWS, Cancel, CancelHandle, ExecOutcome, ResultEvent, ResultTx, Session};

use crate::session_suite::SuiteSql;

pub struct FakeSession {
    server: ServerInfo,
    cancelled: Arc<AtomicBool>,
    in_transaction: bool,
    log: Option<Arc<Mutex<Vec<String>>>>,
    dead: bool,
    rollback_fails: bool,
    /// A statement on `lost_at_commit` ran: the next COMMIT loses the
    /// connection (whether it committed is then unknown).
    lost_at_commit: bool,
}

impl Default for FakeSession {
    fn default() -> Self {
        FakeSession {
            server: ServerInfo {
                product: Product::Postgres,
                version: Version::new(17, 0, 0),
            },
            cancelled: Arc::new(AtomicBool::new(false)),
            in_transaction: false,
            log: None,
            dead: false,
            rollback_fails: false,
            lost_at_commit: false,
        }
    }
}

impl FakeSession {
    /// Reports `product` as its server (the dialect the service picks follows it).
    pub fn with_product(mut self, product: Product) -> Self {
        self.server.product = product;
        self
    }

    /// Appends every statement it is given to `log`.
    pub fn logging_to(log: Arc<Mutex<Vec<String>>>) -> Self {
        FakeSession {
            log: Some(log),
            ..FakeSession::default()
        }
    }

    /// The statements that drive [`crate::session_suite`] against the fake.
    pub const SUITE_SQL: SuiteSql = SuiteSql {
        rows: |n| format!("SELECT rows {n}"),
        slow: "SELECT sleep",
        syntax_error: "SELEC 1",
        cancel_may_complete: false,
    };
}

struct FakeCancel(Arc<AtomicBool>);

#[async_trait::async_trait]
impl Cancel for FakeCancel {
    async fn cancel(&self) -> Result<(), DbError> {
        self.0.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// `Err` means the reader is gone.
async fn send(out: &ResultTx, event: ResultEvent) -> Result<(), ()> {
    out.send(event).await.map_err(|_| ())
}

#[async_trait::async_trait]
impl Session for FakeSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    async fn execute(
        &mut self,
        statement: &rt_core::Statement,
        out: &ResultTx,
    ) -> Result<ExecOutcome, DbError> {
        self.cancelled.store(false, Ordering::SeqCst);
        let rt_core::Statement::Sql { text: sql, .. } = statement else {
            return Err(DbError::other("the fake session runs SQL"));
        };
        let sql = sql.trim();
        if let Some(log) = &self.log {
            log.lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(sql.to_string());
        }
        let mut affected = None;
        if self.dead || sql == "SELECT die" {
            self.dead = true;
            return Err(DbError::ConnectionLost);
        }
        if sql.contains("rollback_fails") {
            self.rollback_fails = true;
            return Err(syntax(sql));
        }
        if sql.contains("lost_at_commit") {
            self.lost_at_commit = true;
            return match send(out, ResultEvent::Done { affected: Some(1) }).await {
                Ok(()) => Ok(ExecOutcome::Completed),
                Err(_) => Ok(ExecOutcome::Abandoned),
            };
        }
        if self.lost_at_commit && sql.eq_ignore_ascii_case("COMMIT") {
            self.dead = true;
            return Err(DbError::ConnectionLost);
        }
        if sql.contains("slow_commit") {
            tokio::time::sleep(Duration::from_millis(200)).await;
            return match send(out, ResultEvent::Done { affected: Some(1) }).await {
                Ok(()) => Ok(ExecOutcome::Completed),
                Err(_) => Ok(ExecOutcome::Abandoned),
            };
        }
        if self.rollback_fails && sql.eq_ignore_ascii_case("ROLLBACK") {
            return Err(DbError::other("the fake's ROLLBACK failed"));
        }
        if let Some(n) = sql.strip_prefix("SELECT rows ") {
            let n: u64 = n.parse().map_err(|_| syntax(sql))?;
            let columns = Arc::from(vec![ColumnMeta {
                name: "n".into(),
                ty: ColumnType {
                    engine_name: "int8".into(),
                    category: TypeCategory::Numeric,
                },
                origin: None,
                nullable: Some(false),
            }]);
            if send(out, ResultEvent::Columns(columns)).await.is_err() {
                return Ok(ExecOutcome::Abandoned);
            }
            let mut batch = Vec::with_capacity(BATCH_ROWS);
            for i in 1..=n {
                batch.push(vec![Value::text(&i.to_string())]);
                if batch.len() == BATCH_ROWS || i == n {
                    let full = std::mem::replace(&mut batch, Vec::with_capacity(BATCH_ROWS));
                    if send(out, ResultEvent::Rows(full)).await.is_err() {
                        return Ok(ExecOutcome::Abandoned);
                    }
                }
            }
        } else if sql == "SELECT panic" {
            panic!("FakeSession was asked to panic");
        } else if sql == "SELECT sleep"
            || sql == "SELECT sleep_completes"
            || sql == "SELECT late_sleep"
        {
            if sql == "SELECT late_sleep" {
                tokio::time::sleep(Duration::from_millis(50)).await;
                self.cancelled.store(false, Ordering::SeqCst);
            }
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(30) {
                if self.cancelled.load(Ordering::SeqCst) {
                    if sql != "SELECT sleep_completes" {
                        return Err(DbError::Cancelled);
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } else if let Some(n) = sql.strip_prefix("UPDATE ") {
            affected = Some(n.parse().map_err(|_| syntax(sql))?);
        } else if sql.starts_with("SET ") || sql.starts_with("USE ") {
        } else if sql.eq_ignore_ascii_case("BEGIN")
            || sql.to_ascii_uppercase().starts_with("START TRANSACTION")
        {
            self.in_transaction = true;
        } else if sql.eq_ignore_ascii_case("COMMIT") || sql.eq_ignore_ascii_case("ROLLBACK") {
            self.in_transaction = false;
        } else {
            return Err(syntax(sql));
        }
        if send(out, ResultEvent::Done { affected }).await.is_err() {
            return Ok(ExecOutcome::Abandoned);
        }
        Ok(ExecOutcome::Completed)
    }

    fn cancel_handle(&self) -> CancelHandle {
        CancelHandle::new(FakeCancel(self.cancelled.clone()))
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.in_transaction)
    }
}

fn syntax(sql: &str) -> DbError {
    DbError::Syntax {
        message: format!("the fake does not understand {sql:?}"),
        code: None,
        position: None,
    }
}
