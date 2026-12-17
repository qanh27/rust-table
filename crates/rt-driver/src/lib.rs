//! Engine sessions: the only crate that imports driver, SSH or TLS crates.

mod duckdb;
pub mod errors;
mod mongo;
mod mysql;
mod postgres;
pub mod session;
mod sqlite;
mod ssh_config;
mod system_ssh;
mod tls;
pub mod tunnel;

use std::net::SocketAddr;

use rt_core::{ConnectionConfig, DbError, Engine, Secret};

pub use duckdb::{SharedConnection, shared_connection};
pub use session::{
    BATCH_ROWS, CHANNEL_EVENTS, Cancel, CancelHandle, ExecOutcome, ResultEvent, ResultRx, ResultTx,
    RowBatch, Session, result_channel,
};
pub use tunnel::Tunnel;

/// The one engine switch in rt-driver. `via` is the local address of an SSH
/// tunnel, if any.
pub async fn connect(
    cfg: &ConnectionConfig,
    secret: Option<&Secret>,
    via: Option<SocketAddr>,
) -> Result<Box<dyn Session>, DbError> {
    match cfg.engine {
        Engine::Sqlite => sqlite::connect(cfg).await,
        Engine::DuckDb => duckdb::connect(cfg).await,
        Engine::Postgres => postgres::connect(cfg, secret, via).await,
        Engine::MySql => mysql::connect(cfg, secret, via).await,
        Engine::MongoDb => mongo::connect(cfg, secret, via).await,
    }
}
