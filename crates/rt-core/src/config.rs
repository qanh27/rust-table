//! Connection settings: what `connections.json` stores and what the safety gate
//! and the UI read. Never holds a password; see [`SecretRef`].

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::server::Engine;

/// Stable id of a saved connection; also the Keychain account for its secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(pub Uuid);

impl ConnectionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ConnectionId {
    fn default() -> Self {
        Self::new()
    }
}

/// A saved connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: ConnectionId,
    pub name: String,
    /// Folder in the connection list.
    pub group: Option<String>,
    pub engine: Engine,
    pub env: EnvTag,
    pub safe_mode: SafeMode,
    pub endpoint: Endpoint,
    pub user: Option<String>,
    /// Database to open; `None` = the server's default for the user. Unused for
    /// SQLite (the file is the [`Endpoint`]).
    pub database: Option<String>,
    /// Where the database password lives.
    pub secret: SecretRef,
    pub tls: TlsConfig,
    pub ssh: Option<SshConfig>,
    /// Runs on every new session of this connection.
    pub startup_sql: Option<String>,
    /// The audit log keeps the values each change wrote and replaced (and
    /// so its undo SQL), on this Mac. Off: statements and row counts only.
    #[serde(default)]
    pub keep_audit_values: bool,
    /// DuckDB: SQL may not read or write files other than the database's
    /// own (`read_csv`, `'x.parquet'`, `COPY … TO`), nor load extensions.
    /// Off: it may, writes and installs still confirmed first.
    #[serde(default)]
    pub deny_file_access: bool,
    /// MongoDB: what its URL says beyond the host, user and database.
    #[serde(default)]
    pub mongo: MongoOptions,
}

/// A MongoDB URL's own parts, kept as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MongoOptions {
    /// `mongodb+srv://`: the host is a DNS name listing the servers.
    #[serde(default)]
    pub srv: bool,
    /// The URL's query (`authSource=admin&replicaSet=rs0`), without `?`.
    #[serde(default)]
    pub query: String,
}

/// The file name of an in-memory DuckDB database.
pub const MEMORY: &str = ":memory:";

/// Where the server is.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Endpoint {
    Tcp {
        host: String,
        port: u16,
    },
    /// Unix socket: the file (MySQL) or the directory holding it (Postgres).
    Socket(PathBuf),
    /// SQLite or DuckDB database file; DuckDB's [`MEMORY`] is a database
    /// held in memory.
    File(PathBuf),
}

/// A password or passphrase in memory, on its way from the Keychain or a prompt
/// to a driver. Not serializable, and `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(secret: impl Into<String>) -> Self {
        Secret(secret.into())
    }

    /// The secret itself: only for handing to a driver or the Keychain.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Where a secret lives. The secret itself is never in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretRef {
    /// No password (trust, peer auth, unencrypted key).
    #[default]
    None,
    /// In the macOS Keychain under the connection id.
    Keychain,
    /// Asked at connect; kept in memory for the app session only.
    AskEveryTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct TlsConfig {
    pub mode: TlsMode,
    /// Trust only this CA (PEM) instead of the system roots.
    pub ca_file: Option<PathBuf>,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
}

/// libpq's modes; MySQL's `ssl-mode` maps onto them in `rt-driver::tls`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl TlsMode {
    /// libpq's `sslmode` name, which the form and URLs show.
    pub fn name(self) -> &'static str {
        match self {
            TlsMode::Disable => "disable",
            TlsMode::Prefer => "prefer",
            TlsMode::Require => "require",
            TlsMode::VerifyCa => "verify-ca",
            TlsMode::VerifyFull => "verify-full",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// Password or key passphrase.
    pub secret: SecretRef,
    /// Spawn `ssh -N -L` (agent and key files only) instead of russh.
    pub use_system_ssh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuth {
    Password,
    Key { path: PathBuf },
    Agent,
}

/// Environment tag shown as a plate on the connection tab and title block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvTag {
    #[default]
    Local,
    Development,
    Testing,
    Staging,
    Production,
}

impl EnvTag {
    /// Every tag, least to most guarded (the order menus list them in).
    pub const ALL: [EnvTag; 5] = [
        EnvTag::Local,
        EnvTag::Development,
        EnvTag::Testing,
        EnvTag::Staging,
        EnvTag::Production,
    ];
}

/// Per-connection safe mode. The one switch for read-only connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafeMode {
    #[default]
    Off,
    ConfirmWrites,
    ReadOnly,
}

impl EnvTag {
    /// The safe mode a new connection gets when tagged with this environment.
    pub fn default_safe_mode(self) -> SafeMode {
        match self {
            EnvTag::Production => SafeMode::ConfirmWrites,
            EnvTag::Staging | EnvTag::Local | EnvTag::Development | EnvTag::Testing => {
                SafeMode::Off
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_defaults_to_confirm_writes() {
        assert_eq!(
            EnvTag::Production.default_safe_mode(),
            SafeMode::ConfirmWrites
        );
        assert_eq!(EnvTag::Local.default_safe_mode(), SafeMode::Off);
    }

    #[test]
    fn serialises_as_plain_names() {
        assert_eq!(
            serde_json::to_string(&SafeMode::ConfirmWrites).unwrap(),
            "\"confirm_writes\""
        );
        assert_eq!(
            serde_json::to_string(&EnvTag::Production).unwrap(),
            "\"production\""
        );
    }
}
