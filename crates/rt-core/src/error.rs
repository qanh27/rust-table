//! One error type for everything a database can answer. Drivers classify
//! their errors into it in one place (`rt-driver::errors`).

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbError {
    #[error("could not connect: {0}")]
    Connect(String),
    #[error("authentication failed")]
    Auth,
    #[error("TLS: {0}")]
    Tls(String),
    #[error("SSH: {0}")]
    Ssh(SshError),
    #[error("syntax error: {message}")]
    Syntax {
        message: String,
        /// The server's code: SQLSTATE `42601`, MySQL `1064`, `SQLITE_ERROR`.
        code: Option<String>,
        /// 1-based character position in the statement, as Postgres reports it.
        position: Option<u32>,
    },
    #[error("constraint violated: {message}")]
    Constraint {
        message: String,
        constraint: Option<String>,
    },
    /// The server's message names what was refused ("permission denied
    /// for table orders").
    #[error("{0}")]
    Permission(String),
    #[error("cancelled")]
    Cancelled,
    #[error("connection lost")]
    ConnectionLost,
    #[error("timed out")]
    Timeout,
    #[error("refused by safe mode: {0}")]
    ReadOnly(String),
    /// An edit's UPDATE or DELETE matched `affected` rows, not one: with
    /// none, the row changed or went since it was loaded. Its revision was
    /// rolled back.
    #[error("{affected} rows matched, not 1; nothing was saved")]
    NotOneRow { affected: u64 },
    /// COMMIT ended a transaction an earlier statement had failed, so the
    /// server rolled it back (Postgres reports no error for it).
    #[error(
        "an earlier statement failed, so COMMIT rolled the transaction back; nothing was saved"
    )]
    RolledBack,
    /// The connection was lost while COMMIT ran: the server may have
    /// committed or not.
    #[error(
        "The connection was lost during COMMIT, so whether the changes were saved isn't known; reload the table to see."
    )]
    CommitUnknown,
    #[error("{message}")]
    Other {
        code: Option<String>,
        message: String,
        /// Where in the statement, when the server says (Postgres reports
        /// one for an unknown table or column too).
        position: Option<u32>,
    },
}

impl DbError {
    /// A failure with only a message: no server code, no position.
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other {
            code: None,
            message: message.into(),
            position: None,
        }
    }

    /// The 1-based character position in the statement the server named,
    /// for any failure that has one.
    pub fn position(&self) -> Option<u32> {
        match self {
            Self::Syntax { position, .. } | Self::Other { position, .. } => *position,
            _ => None,
        }
    }
}

/// Why an SSH tunnel didn't open. The host-key cases carry what the UI shows
/// (and, for an unknown host, what it records once the user trusts it).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshError {
    /// Not in any known_hosts file: ask the user, then
    /// `rt_driver::tunnel::trust_host` records `key`.
    #[error("the host key of {host}:{port} isn't known ({fingerprint})")]
    UnknownHost {
        host: String,
        port: u16,
        /// `SHA256:…`, as `ssh-keygen -l` shows it.
        fingerprint: String,
        /// The key in OpenSSH form (`ssh-ed25519 AAAA…`).
        key: String,
    },
    /// A different key is recorded for this host: always refused.
    #[error("the host key of {host}:{port} has changed ({fingerprint}); refusing to connect")]
    HostKeyChanged {
        host: String,
        port: u16,
        fingerprint: String,
    },
    #[error("the SSH server refused the credentials")]
    Auth,
    /// The key file is encrypted and the passphrase is missing or wrong.
    #[error("the key's passphrase is missing or wrong")]
    Passphrase,
    #[error("{0}")]
    Other(String),
}
