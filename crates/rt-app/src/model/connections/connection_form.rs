//! The connection form's values, without GPUI: one form for every engine,
//! filled from a saved connection or a pasted URL, checked and turned back
//! into a [`ConnectionConfig`]. The view binds its fields to these values.
//!
//! Secrets never enter the config: a typed password is handed back beside it
//! for the Keychain (`Secrets::save`).

use std::path::PathBuf;

use rt_core::url::UrlParts;
use rt_core::{
    ConnectionConfig, ConnectionId, Endpoint, Engine, EnvTag, SafeMode, Secret, SecretRef, SshAuth,
    SshConfig, TlsConfig, TlsMode,
};

/// How an SSH tunnel logs in, as the form's popup offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshLogin {
    Password,
    KeyFile,
    #[default]
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionForm {
    pub id: ConnectionId,
    pub name: String,
    /// Empty: no group.
    pub group: String,
    pub engine: Engine,
    pub env: EnvTag,
    pub safe_mode: SafeMode,
    /// Set once the user picks a safe mode; until then it follows the
    /// environment's default.
    pub safe_mode_chosen: bool,
    /// The safe mode each environment starts in (Settings → Safe mode).
    pub safe_defaults: crate::storage::settings::SafeDefaults,
    pub host: String,
    pub port: String,
    /// A Unix socket instead of host and port.
    pub use_socket: bool,
    pub socket: String,
    /// SQLite's database file.
    pub file: String,
    pub user: String,
    pub database: String,
    pub secret: SecretRef,
    /// Typed in this edit; `None` keeps the saved one.
    pub password: Option<Secret>,
    pub tls_mode: TlsMode,
    pub ca_file: String,
    pub client_cert: String,
    pub client_key: String,
    pub ssh: bool,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_user: String,
    pub ssh_login: SshLogin,
    pub ssh_key: String,
    pub ssh_secret: SecretRef,
    pub ssh_password: Option<Secret>,
    pub use_system_ssh: bool,
    pub startup_sql: String,
    /// Keep each change's values in the audit log (`keep_audit_values`).
    pub keep_audit_values: bool,
    /// DuckDB: SQL may not read or write files outside the database.
    pub deny_file_access: bool,
    /// MongoDB: the pasted URL's `+srv` and options, kept as written.
    pub mongo: rt_core::MongoOptions,
}

/// Fields that can be wrong, for marking them in the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    Host,
    Port,
    Socket,
    File,
    SshHost,
    SshPort,
    SshKey,
    SshLogin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: &'static str,
}

/// What Save writes: the config, and the secrets typed in this edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub config: ConnectionConfig,
    pub password: Option<Secret>,
    pub ssh_password: Option<Secret>,
}

impl ConnectionForm {
    /// A new connection: PostgreSQL on localhost, local environment.
    pub fn new() -> Self {
        Self::with_defaults(crate::storage::settings::SafeDefaults::default())
    }

    /// As `new`, its safe mode following `defaults` until one is picked.
    pub fn with_defaults(defaults: crate::storage::settings::SafeDefaults) -> Self {
        let engine = Engine::Postgres;
        ConnectionForm {
            id: ConnectionId::new(),
            name: String::new(),
            group: String::new(),
            engine,
            env: EnvTag::Local,
            safe_mode: defaults.get(EnvTag::Local),
            safe_mode_chosen: false,
            safe_defaults: defaults,
            host: "localhost".into(),
            port: default_port(engine),
            use_socket: false,
            socket: String::new(),
            file: String::new(),
            user: String::new(),
            database: String::new(),
            secret: SecretRef::Keychain,
            password: None,
            tls_mode: TlsMode::default(),
            ca_file: String::new(),
            client_cert: String::new(),
            client_key: String::new(),
            ssh: false,
            ssh_host: String::new(),
            ssh_port: "22".into(),
            ssh_user: String::new(),
            ssh_login: SshLogin::Agent,
            ssh_key: String::new(),
            ssh_secret: SecretRef::None,
            ssh_password: None,
            use_system_ssh: false,
            startup_sql: String::new(),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    /// The form for a saved connection (its secrets stay in the Keychain).
    pub fn from_config(cfg: &ConnectionConfig) -> Self {
        let mut f = ConnectionForm {
            id: cfg.id,
            name: cfg.name.clone(),
            group: cfg.group.clone().unwrap_or_default(),
            engine: cfg.engine,
            env: cfg.env,
            safe_mode: cfg.safe_mode,
            safe_mode_chosen: true,
            user: cfg.user.clone().unwrap_or_default(),
            database: cfg.database.clone().unwrap_or_default(),
            secret: cfg.secret,
            tls_mode: cfg.tls.mode,
            ca_file: path_text(&cfg.tls.ca_file),
            client_cert: path_text(&cfg.tls.client_cert),
            client_key: path_text(&cfg.tls.client_key),
            startup_sql: cfg.startup_sql.clone().unwrap_or_default(),
            keep_audit_values: cfg.keep_audit_values,
            deny_file_access: cfg.deny_file_access,
            mongo: cfg.mongo.clone(),
            ..ConnectionForm::new()
        };
        f.set_endpoint(cfg.endpoint.clone());
        if let Some(ssh) = &cfg.ssh {
            f.ssh = true;
            f.ssh_host = ssh.host.clone();
            f.ssh_port = ssh.port.to_string();
            f.ssh_user = ssh.user.clone();
            f.ssh_secret = ssh.secret;
            f.use_system_ssh = ssh.use_system_ssh;
            f.ssh_login = match &ssh.auth {
                SshAuth::Password => SshLogin::Password,
                SshAuth::Key { path } => {
                    f.ssh_key = path.display().to_string();
                    SshLogin::KeyFile
                }
                SshAuth::Agent => SshLogin::Agent,
            };
        }
        f
    }

    /// Switching engine swaps a default port for the new engine's.
    pub fn set_engine(&mut self, engine: Engine) {
        if self.port.trim().is_empty() || self.port == default_port(self.engine) {
            self.port = default_port(engine);
        }
        self.engine = engine;
    }

    /// The safe mode follows the environment until the user picks one.
    pub fn set_env(&mut self, env: EnvTag) {
        self.env = env;
        if !self.safe_mode_chosen {
            self.safe_mode = self.safe_defaults.get(env);
        }
    }

    pub fn set_safe_mode(&mut self, mode: SafeMode) {
        self.safe_mode = mode;
        self.safe_mode_chosen = true;
    }

    /// Fills what the URL names; the rest of the form stays. A password in
    /// the URL becomes the typed password, saved to the Keychain on Save.
    pub fn apply_url(&mut self, url: UrlParts) {
        self.set_engine(url.engine);
        self.set_endpoint(url.endpoint);
        if let Some(user) = url.user {
            self.user = user;
        }
        if let Some(db) = url.database {
            self.database = db;
        }
        if let Some(mode) = url.tls_mode {
            self.tls_mode = mode;
        }
        self.mongo = url.mongo;
        if let Some(pw) = url.password {
            self.secret = SecretRef::Keychain;
            self.password = Some(pw);
        }
        if self.name.trim().is_empty()
            && let Some(name) = self.suggested_name()
        {
            self.name = name;
        }
    }

    /// The fields `endpoint` fills: host and port, the socket, or the file.
    fn set_endpoint(&mut self, endpoint: Endpoint) {
        match endpoint {
            Endpoint::Tcp { host, port } => {
                self.use_socket = false;
                self.host = host;
                self.port = port.to_string();
            }
            Endpoint::Socket(p) => {
                self.use_socket = true;
                self.socket = p.display().to_string();
            }
            Endpoint::File(p) => self.file = p.display().to_string(),
        }
    }

    /// The database name, else the host or file name.
    fn suggested_name(&self) -> Option<String> {
        let file_name = || {
            PathBuf::from(&self.file)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        };
        if self.is_file_engine() {
            return file_name();
        }
        [&self.database, &self.host]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .cloned()
    }

    fn is_file_engine(&self) -> bool {
        self.engine.info().default_port.is_none()
    }

    /// Checks the form and builds the config, or says what to fix.
    pub fn save(&self) -> Result<Saved, Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut err = |field, message| errors.push(FieldError { field, message });
        if self.name.trim().is_empty() {
            err(Field::Name, "Give the connection a name.");
        }
        let endpoint = if self.is_file_engine() {
            if self.file.trim().is_empty() {
                err(Field::File, "Choose the database file.");
            }
            Endpoint::File(PathBuf::from(self.file.trim()))
        } else if self.use_socket {
            if self.socket.trim().is_empty() {
                err(Field::Socket, "Enter the socket path.");
            } else if self.ssh {
                // A tunnel forwards to a host and port on the SSH host.
                err(
                    Field::Socket,
                    "An SSH tunnel needs a host and port: use one, or turn the tunnel off.",
                );
            }
            Endpoint::Socket(PathBuf::from(self.socket.trim()))
        } else {
            if self.host.trim().is_empty() {
                err(Field::Host, "Enter a host.");
            }
            let port = parse_port(&self.port).unwrap_or_else(|| {
                err(Field::Port, "A port is a number from 1 to 65535.");
                0
            });
            Endpoint::Tcp {
                host: self.host.trim().to_string(),
                port,
            }
        };
        let ssh = (self.ssh && !self.is_file_engine()).then(|| {
            if self.ssh_host.trim().is_empty() {
                err(Field::SshHost, "Enter the SSH host.");
            }
            let port = parse_port(&self.ssh_port).unwrap_or_else(|| {
                err(Field::SshPort, "A port is a number from 1 to 65535.");
                0
            });
            let auth = match self.ssh_login {
                SshLogin::Password => SshAuth::Password,
                SshLogin::KeyFile => {
                    if self.ssh_key.trim().is_empty() {
                        err(Field::SshKey, "Choose the key file.");
                    }
                    SshAuth::Key {
                        path: PathBuf::from(self.ssh_key.trim()),
                    }
                }
                SshLogin::Agent => SshAuth::Agent,
            };
            if self.use_system_ssh && self.ssh_login == SshLogin::Password {
                err(
                    Field::SshLogin,
                    "System ssh can't use a password: choose a key file or the agent.",
                );
            }
            SshConfig {
                host: self.ssh_host.trim().to_string(),
                port,
                user: self.ssh_user.trim().to_string(),
                auth,
                // An agent needs no secret; a key may have a passphrase.
                secret: if self.ssh_login == SshLogin::Agent {
                    SecretRef::None
                } else {
                    self.ssh_secret
                },
                use_system_ssh: self.use_system_ssh,
            }
        });
        if !errors.is_empty() {
            return Err(errors);
        }
        let network = !self.is_file_engine();
        let text = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let path = |s: &str| text(s).map(PathBuf::from);
        let config = ConnectionConfig {
            id: self.id,
            name: self.name.trim().to_string(),
            group: text(&self.group),
            engine: self.engine,
            env: self.env,
            safe_mode: self.safe_mode,
            endpoint,
            user: text(&self.user).filter(|_| network),
            database: text(&self.database).filter(|_| network),
            secret: if network {
                self.secret
            } else {
                SecretRef::None
            },
            tls: if network {
                TlsConfig {
                    mode: self.tls_mode,
                    ca_file: path(&self.ca_file),
                    client_cert: path(&self.client_cert),
                    client_key: path(&self.client_key),
                }
            } else {
                TlsConfig::default()
            },
            ssh,
            startup_sql: text(&self.startup_sql),
            keep_audit_values: self.keep_audit_values,
            deny_file_access: self.deny_file_access,
            mongo: self.mongo.clone(),
        };
        let keep =
            |pw: &Option<Secret>, how: SecretRef| pw.clone().filter(|_| how == SecretRef::Keychain);
        let ssh_secret = config.ssh.as_ref().map(|s| s.secret).unwrap_or_default();
        Ok(Saved {
            password: keep(&self.password, config.secret),
            ssh_password: keep(&self.ssh_password, ssh_secret),
            config,
        })
    }
}

impl Default for ConnectionForm {
    fn default() -> Self {
        Self::new()
    }
}

fn default_port(engine: Engine) -> String {
    engine
        .info()
        .default_port
        .map(|p| p.to_string())
        .unwrap_or_default()
}

fn parse_port(s: &str) -> Option<u16> {
    s.trim().parse::<u16>().ok().filter(|&p| p != 0)
}

fn path_text(p: &Option<PathBuf>) -> String {
    p.as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection with every field set, for each engine.
    fn full(engine: Engine) -> ConnectionConfig {
        let network = engine.info().default_port.is_some();
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "fleet-orders".into(),
            group: Some("Fleet".into()),
            engine,
            env: EnvTag::Staging,
            safe_mode: SafeMode::ReadOnly,
            endpoint: if network {
                Endpoint::Tcp {
                    host: "db.internal".into(),
                    port: 6543,
                }
            } else {
                Endpoint::File("/Users/me/data/app.sqlite".into())
            },
            user: network.then(|| "app".into()),
            database: network.then(|| "shop".into()),
            secret: if network {
                SecretRef::AskEveryTime
            } else {
                SecretRef::None
            },
            tls: if network {
                TlsConfig {
                    mode: TlsMode::VerifyCa,
                    ca_file: Some("/certs/ca.pem".into()),
                    client_cert: Some("/certs/client.pem".into()),
                    client_key: Some("/certs/client.key".into()),
                }
            } else {
                TlsConfig::default()
            },
            ssh: network.then(|| SshConfig {
                host: "bastion".into(),
                port: 2222,
                user: "ops".into(),
                auth: SshAuth::Key {
                    path: "/Users/me/.ssh/id_ed25519".into(),
                },
                secret: SecretRef::Keychain,
                use_system_ssh: true,
            }),
            startup_sql: Some("SET search_path = shop;".into()),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    #[test]
    fn every_engine_saves_and_reloads_every_field() {
        for engine in Engine::ALL {
            let cfg = full(engine);
            let form = ConnectionForm::from_config(&cfg);
            let saved = form.save().unwrap();
            assert_eq!(saved.config, cfg, "{engine:?}");
            assert_eq!((saved.password, saved.ssh_password), (None, None));
            // And the form of the saved config is the same form.
            assert_eq!(ConnectionForm::from_config(&saved.config), form);
        }
        // A socket endpoint (no tunnel), and the other SSH logins.
        let mut socket = full(Engine::MySql);
        socket.endpoint = Endpoint::Socket("/tmp/mysql.sock".into());
        socket.ssh = None;
        assert_eq!(
            ConnectionForm::from_config(&socket).save().unwrap().config,
            socket
        );
        let mut cfg = full(Engine::MySql);
        for auth in [SshAuth::Password, SshAuth::Agent] {
            let ssh = cfg.ssh.as_mut().unwrap();
            ssh.secret = if auth == SshAuth::Agent {
                SecretRef::None
            } else {
                SecretRef::Keychain
            };
            ssh.use_system_ssh = false;
            ssh.auth = auth;
            assert_eq!(
                ConnectionForm::from_config(&cfg).save().unwrap().config,
                cfg
            );
        }
    }

    #[test]
    fn edits_become_the_config() {
        let mut f = ConnectionForm::new();
        f.name = "  local pg ".into();
        f.user = "me".into();
        f.password = Some(Secret::new("pw"));
        f.ssh = true;
        f.ssh_host = "jump".into();
        f.ssh_login = SshLogin::KeyFile;
        f.ssh_key = "~/.ssh/k".into();
        f.ssh_secret = SecretRef::Keychain;
        f.ssh_password = Some(Secret::new("phrase"));
        let s = f.save().unwrap();
        assert_eq!(s.config.name, "local pg");
        assert_eq!(s.config.group, None);
        assert_eq!(
            s.config.endpoint,
            Endpoint::Tcp {
                host: "localhost".into(),
                port: 5432
            }
        );
        assert_eq!(s.password, Some(Secret::new("pw")));
        assert_eq!(s.ssh_password, Some(Secret::new("phrase")));
        // "Ask every time" or none: a typed secret isn't kept.
        f.secret = SecretRef::AskEveryTime;
        f.ssh_login = SshLogin::Agent;
        let s = f.save().unwrap();
        assert_eq!((s.password, s.ssh_password), (None, None));
        assert_eq!(s.config.ssh.unwrap().secret, SecretRef::None);
    }

    #[test]
    fn what_to_fix() {
        let mut f = ConnectionForm::new();
        f.host = " ".into();
        f.port = "70000".into();
        f.ssh = true;
        f.ssh_port = "x".into();
        f.ssh_login = SshLogin::Password;
        f.use_system_ssh = true;
        let fields: Vec<Field> = f.save().unwrap_err().iter().map(|e| e.field).collect();
        assert_eq!(
            fields,
            [
                Field::Name,
                Field::Host,
                Field::Port,
                Field::SshHost,
                Field::SshPort,
                Field::SshLogin
            ]
        );
        // A socket can't go through a tunnel.
        let mut sock = ConnectionForm::new();
        sock.name = "s".into();
        sock.use_socket = true;
        sock.socket = "/tmp/mysql.sock".into();
        sock.ssh = true;
        sock.ssh_host = "bastion".into();
        let errors = sock.save().unwrap_err();
        assert_eq!(
            errors.iter().map(|e| e.field).collect::<Vec<_>>(),
            [Field::Socket]
        );
        sock.ssh = false;
        assert!(sock.save().is_ok());
        f.set_engine(Engine::Sqlite);
        f.name = "x".into();
        // SQLite needs a file, and ignores the network fields.
        assert_eq!(f.save().unwrap_err()[0].field, Field::File);
        f.file = "/tmp/x.db".into();
        let c = f.save().unwrap().config;
        assert_eq!((c.ssh, c.user, c.secret), (None, None, SecretRef::None));
    }

    #[test]
    fn engine_and_environment_defaults() {
        let mut f = ConnectionForm::new();
        assert_eq!(f.port, "5432");
        f.set_engine(Engine::MySql);
        assert_eq!(f.port, "3306");
        f.port = "3307".into();
        f.set_engine(Engine::Postgres);
        assert_eq!(f.port, "3307", "a port the user typed stays");
        f.set_env(EnvTag::Production);
        assert_eq!(f.safe_mode, SafeMode::ConfirmWrites);
        f.set_env(EnvTag::Development);
        assert_eq!(f.safe_mode, SafeMode::Off);
        f.set_safe_mode(SafeMode::ReadOnly);
        f.set_env(EnvTag::Production);
        assert_eq!(f.safe_mode, SafeMode::ReadOnly, "a chosen mode stays");
        // Settings → Safe mode: what each environment starts in.
        let mut d = crate::storage::settings::SafeDefaults::default();
        d.set(EnvTag::Staging, SafeMode::ReadOnly);
        d.set(EnvTag::Local, SafeMode::ConfirmWrites);
        let mut f = ConnectionForm::with_defaults(d);
        assert_eq!(f.safe_mode, SafeMode::ConfirmWrites);
        f.set_env(EnvTag::Staging);
        assert_eq!(f.safe_mode, SafeMode::ReadOnly);
    }

    #[test]
    fn pasted_urls_fill_the_right_fields() {
        let mut f = ConnectionForm::new();
        f.group = "Fleet".into();
        f.apply_url(
            rt_core::url::parse("postgres://app:s3cret@pg.internal:6432/orders?sslmode=require")
                .unwrap(),
        );
        assert_eq!(
            (
                &f.engine,
                &f.host,
                &f.port,
                &f.user,
                &f.database,
                f.tls_mode
            ),
            (
                &Engine::Postgres,
                &"pg.internal".to_string(),
                &"6432".to_string(),
                &"app".to_string(),
                &"orders".to_string(),
                TlsMode::Require
            )
        );
        assert_eq!(f.password, Some(Secret::new("s3cret")));
        assert_eq!(f.name, "orders", "named after the database");
        assert_eq!(f.group, "Fleet", "fields the URL doesn't name stay");
        let s = f.save().unwrap();
        assert_eq!(s.password, Some(Secret::new("s3cret")));
        assert!(!serde_json::to_string(&s.config).unwrap().contains("s3cret"));

        let mut f = ConnectionForm::new();
        f.apply_url(rt_core::url::parse("mysql://root@127.0.0.1/").unwrap());
        assert_eq!(
            (
                f.engine,
                f.host.as_str(),
                f.port.as_str(),
                f.user.as_str(),
                f.password.is_none()
            ),
            (Engine::MySql, "127.0.0.1", "3306", "root", true)
        );
        assert_eq!(f.name, "127.0.0.1");

        let mut f = ConnectionForm::new();
        f.apply_url(rt_core::url::parse("mariadb://me@/app?socket=/tmp/mysql.sock").unwrap());
        assert!(f.use_socket);
        assert_eq!(f.socket, "/tmp/mysql.sock");
        let mut f = ConnectionForm::new();
        f.apply_url(rt_core::url::parse("sqlite:///Users/me/app.db").unwrap());
        assert_eq!(
            (f.engine, f.file.as_str(), f.name.as_str()),
            (Engine::Sqlite, "/Users/me/app.db", "app.db")
        );
    }
}
