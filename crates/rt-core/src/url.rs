//! Connection URLs: "Copy as URL" writes one (never with a
//! password: a config holds none), and pasting one into the form fills it.
//!
//! - `postgres://user@host:5432/db?sslmode=verify-full`
//! - `mysql://user@[::1]:3306/db` (also `mariadb://`)
//! - `postgres://user@/db?host=/var/run/postgresql` (socket directory)
//! - `mysql://user@localhost/db?socket=/tmp/mysql.sock` (socket file)
//! - `sqlite:///Users/me/data.sqlite`
//! - `duckdb:///Users/me/data.duckdb?mode=ro` (read only), `duckdb::memory:`
//! - `mongodb://user@h1:27017,h2:27017/shop?replicaSet=rs0&authSource=admin`,
//!   `mongodb+srv://user@cluster.example.net/shop`: the query is kept as
//!   written (`MongoOptions`), a seed list is the host as written.
//!
//! User, password and database are percent-encoded. `sslmode` takes libpq's
//! names; MySQL's `ssl-mode` names are read too.

use std::path::PathBuf;

use crate::{ConnectionConfig, Endpoint, Engine, Family, MongoOptions, Secret, TlsMode};

/// What a URL says; the form applies it to the connection being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    pub engine: Engine,
    pub endpoint: Endpoint,
    pub user: Option<String>,
    pub password: Option<Secret>,
    pub database: Option<String>,
    /// Only when the URL names one.
    pub tls_mode: Option<TlsMode>,
    /// A file engine's `?mode=ro`: opened read only (safe mode Read only).
    pub read_only: bool,
    /// MongoDB's `+srv` and query.
    pub mongo: MongoOptions,
}

/// The connection as a URL, without any secret.
pub fn to_url(cfg: &ConnectionConfig) -> String {
    if cfg.engine.info().family == Family::Document {
        return mongo_url(cfg, None);
    }
    let info = cfg.engine.info();
    let scheme = info.schemes.first().copied().unwrap_or("db");
    let mut query: Vec<(&str, String)> = Vec::new();
    let authority_host = match &cfg.endpoint {
        Endpoint::File(path) => {
            let ro = if cfg.safe_mode == crate::SafeMode::ReadOnly {
                "?mode=ro"
            } else {
                ""
            };
            return if path.as_os_str() == crate::MEMORY {
                format!("{scheme}:{}{ro}", crate::MEMORY)
            } else {
                format!("{scheme}://{}{ro}", encode_path(path))
            };
        }
        Endpoint::Tcp { host, port } => {
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                encode(host)
            };
            format!("{host}:{port}")
        }
        Endpoint::Socket(path) => {
            query.push((info.socket_query, path.display().to_string()));
            String::new()
        }
    };
    let user = cfg
        .user
        .as_deref()
        .map(|u| format!("{}@", encode(u)))
        .unwrap_or_default();
    let db = cfg.database.as_deref().map(encode).unwrap_or_default();
    if cfg.tls.mode != TlsMode::default() {
        query.push(("sslmode", cfg.tls.mode.name().to_string()));
    }
    let mut url = format!("{scheme}://{user}{authority_host}/{db}");
    for (i, (k, v)) in query.iter().enumerate() {
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str(k);
        url.push('=');
        url.push_str(&encode(v));
    }
    url
}

/// A MongoDB connection as its URL, with `password` when given (the
/// driver's, never shown or logged). The TLS mode is the driver's to apply.
pub fn mongo_url(cfg: &ConnectionConfig, password: Option<&str>) -> String {
    let scheme = if cfg.mongo.srv {
        "mongodb+srv"
    } else {
        "mongodb"
    };
    let host = match &cfg.endpoint {
        // A DNS name lists the servers and their ports.
        Endpoint::Tcp { host, .. } if cfg.mongo.srv => encode(host),
        // A seed list, `h1:27017,h2`: as written, the last port the port.
        Endpoint::Tcp { host, port } if host.contains(',') => format!("{host}:{port}"),
        Endpoint::Tcp { host, port } if host.contains(':') => format!("[{host}]:{port}"),
        Endpoint::Tcp { host, port } => format!("{}:{port}", encode(host)),
        Endpoint::Socket(path) => encode(&path.display().to_string()),
        Endpoint::File(_) => "localhost".to_string(),
    };
    let user = match (cfg.user.as_deref(), password) {
        (Some(u), Some(p)) => format!("{}:{}@", encode(u), encode(p)),
        (Some(u), None) => format!("{}@", encode(u)),
        _ => String::new(),
    };
    let db = cfg.database.as_deref().map(encode).unwrap_or_default();
    let mut url = format!("{scheme}://{user}{host}/{db}");
    if !cfg.mongo.query.is_empty() {
        url.push('?');
        url.push_str(&cfg.mongo.query);
    }
    url
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UrlError(pub String);

pub fn parse(url: &str) -> Result<UrlParts, UrlError> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once(':')
        .ok_or_else(|| UrlError("not a URL: it has no scheme (postgres://…)".into()))?;
    let engine = Engine::from_scheme(scheme)
        .ok_or_else(|| UrlError(format!("unknown scheme \"{scheme}\"")))?;
    if engine.info().default_port.is_none() {
        // sqlite:///abs/path, sqlite://rel/path or sqlite:path; duckdb::memory:
        let path = rest.strip_prefix("//").unwrap_or(rest);
        let (path, query) = path
            .split('#')
            .next()
            .unwrap_or("")
            .split_once('?')
            .unwrap_or((path, ""));
        if path.is_empty() {
            return Err(UrlError("the URL has no file path".into()));
        }
        return Ok(UrlParts {
            engine,
            endpoint: Endpoint::File(PathBuf::from(decode(path)?)),
            user: None,
            password: None,
            database: None,
            tls_mode: None,
            read_only: query.split('&').any(|p| p == "mode=ro"),
            mongo: MongoOptions::default(),
        });
    }
    let rest = rest
        .strip_prefix("//")
        .ok_or_else(|| UrlError("expected // after the scheme".into()))?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, db) = rest.split_once('/').unwrap_or((rest, ""));
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        Some(u) => {
            let (user, pw) = u.split_once(':').map_or((u, None), |(a, b)| (a, Some(b)));
            let pw = pw.map(decode).transpose()?.filter(|p| !p.is_empty());
            (
                Some(decode(user)?).filter(|u| !u.is_empty()),
                pw.map(Secret::new),
            )
        }
        None => (None, None),
    };
    let mut socket = None;
    let mut tls_mode = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = decode(v)?;
        match k {
            "host" | "socket" if v.starts_with('/') => socket = Some(PathBuf::from(v)),
            // MongoDB's: on means verified, as its driver does.
            "tls" | "ssl" if engine.info().family == Family::Document => {
                tls_mode = Some(if v == "true" {
                    TlsMode::VerifyFull
                } else {
                    TlsMode::Disable
                });
            }
            "sslmode" | "ssl-mode" | "ssl_mode" => {
                tls_mode = Some(
                    tls_mode_named(&v)
                        .ok_or_else(|| UrlError(format!("unknown sslmode \"{v}\"")))?,
                );
            }
            _ => {}
        }
    }
    let endpoint = match socket {
        Some(path) => Endpoint::Socket(path),
        None => {
            let (host, port) = split_host_port(hostport)?;
            Endpoint::Tcp {
                host: if host.is_empty() {
                    "localhost".into()
                } else {
                    host
                },
                port: match port {
                    Some(p) => p,
                    None => engine.info().default_port.unwrap_or_default(),
                },
            }
        }
    };
    let db = decode(db.split('#').next().unwrap_or(""))?;
    let mongo = if engine.info().family == Family::Document {
        MongoOptions {
            srv: scheme.eq_ignore_ascii_case("mongodb+srv"),
            query: query.to_string(),
        }
    } else {
        MongoOptions::default()
    };
    Ok(UrlParts {
        engine,
        endpoint,
        user,
        password,
        database: (!db.is_empty()).then_some(db),
        tls_mode,
        read_only: false,
        mongo,
    })
}

fn split_host_port(s: &str) -> Result<(String, Option<u16>), UrlError> {
    let bad_port = |p: &str| UrlError(format!("bad port \"{p}\""));
    if let Some(inner) = s.strip_prefix('[') {
        let (host, rest) = inner
            .split_once(']')
            .ok_or_else(|| UrlError("unclosed [ in the host".into()))?;
        let port = match rest.strip_prefix(':') {
            Some(p) => Some(p.parse().map_err(|_| bad_port(p))?),
            None => None,
        };
        return Ok((host.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((host, p)) => Ok((decode(host)?, Some(p.parse().map_err(|_| bad_port(p))?))),
        None => Ok((decode(s)?, None)),
    }
}

/// libpq's names, and MySQL's `ssl-mode` names.
fn tls_mode_named(v: &str) -> Option<TlsMode> {
    Some(match v.to_ascii_lowercase().replace('_', "-").as_str() {
        "disable" | "disabled" => TlsMode::Disable,
        "prefer" | "preferred" | "allow" => TlsMode::Prefer,
        "require" | "required" => TlsMode::Require,
        "verify-ca" => TlsMode::VerifyCa,
        "verify-full" | "verify-identity" => TlsMode::VerifyFull,
        _ => return None,
    })
}

/// Percent-encodes everything but RFC 3986's unreserved characters.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A path keeps its slashes.
fn encode_path(p: &std::path::Path) -> String {
    p.display()
        .to_string()
        .split('/')
        .map(encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn decode(s: &str) -> Result<String, UrlError> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| UrlError(format!("bad escape in \"{s}\"")))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| UrlError(format!("\"{s}\" isn't UTF-8 once decoded")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConnectionId, SecretRef, TlsConfig};

    fn cfg(engine: Engine, endpoint: Endpoint) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "x".into(),
            group: None,
            engine,
            env: Default::default(),
            safe_mode: Default::default(),
            endpoint,
            user: Some("app user@corp".into()),
            database: Some("shop/eu".into()),
            secret: SecretRef::Keychain,
            tls: TlsConfig {
                mode: TlsMode::VerifyFull,
                ..Default::default()
            },
            ssh: None,
            startup_sql: None,
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    fn tcp(host: &str, port: u16) -> Endpoint {
        Endpoint::Tcp {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn written_and_read_back() {
        let cases = [
            (
                cfg(Engine::Postgres, tcp("db.example.com", 5432)),
                "postgres://app%20user%40corp@db.example.com:5432/shop%2Feu?sslmode=verify-full",
            ),
            (
                cfg(Engine::MySql, tcp("::1", 3307)),
                "mysql://app%20user%40corp@[::1]:3307/shop%2Feu?sslmode=verify-full",
            ),
            (
                cfg(
                    Engine::Postgres,
                    Endpoint::Socket("/var/run/postgresql".into()),
                ),
                "postgres://app%20user%40corp@/shop%2Feu?host=%2Fvar%2Frun%2Fpostgresql&sslmode=verify-full",
            ),
            (
                cfg(Engine::MySql, Endpoint::Socket("/tmp/mysql.sock".into())),
                "mysql://app%20user%40corp@/shop%2Feu?socket=%2Ftmp%2Fmysql.sock&sslmode=verify-full",
            ),
        ];
        for (c, expected) in cases {
            let url = to_url(&c);
            assert_eq!(url, expected);
            let p = parse(&url).unwrap();
            assert_eq!(
                (p.engine, &p.endpoint, &p.user, &p.database, p.tls_mode),
                (
                    c.engine,
                    &c.endpoint,
                    &c.user,
                    &c.database,
                    Some(c.tls.mode)
                ),
                "{url}"
            );
            assert_eq!(p.password, None);
        }
        let mut lite = cfg(
            Engine::Sqlite,
            Endpoint::File("/Users/me/my data.sqlite".into()),
        );
        lite.user = None;
        lite.database = None;
        assert_eq!(to_url(&lite), "sqlite:///Users/me/my%20data.sqlite");
        assert_eq!(
            parse(&to_url(&lite)).unwrap().endpoint,
            Endpoint::File("/Users/me/my data.sqlite".into())
        );
        let mut duck = cfg(Engine::DuckDb, Endpoint::File(crate::MEMORY.into()));
        duck.user = None;
        duck.database = None;
        assert_eq!(to_url(&duck), "duckdb::memory:");
        duck.endpoint = Endpoint::File("/d/x.duckdb".into());
        duck.safe_mode = crate::SafeMode::ReadOnly;
        assert_eq!(to_url(&duck), "duckdb:///d/x.duckdb?mode=ro");
        assert!(parse(&to_url(&duck)).unwrap().read_only);
        // Default TLS mode isn't written.
        let mut plain = cfg(Engine::Postgres, tcp("h", 1));
        plain.tls.mode = TlsMode::Prefer;
        plain.user = None;
        plain.database = None;
        assert_eq!(to_url(&plain), "postgres://h:1/");
    }

    #[test]
    fn mongodb_urls_keep_their_own_parts() {
        let p =
            parse("mongodb://ada@h1:27017,h2:27018/shop?replicaSet=rs0&authSource=admin&tls=true")
                .unwrap();
        assert_eq!(p.engine, Engine::MongoDb);
        assert_eq!(p.user.as_deref(), Some("ada"));
        assert_eq!(p.database.as_deref(), Some("shop"));
        assert_eq!(p.tls_mode, Some(TlsMode::VerifyFull));
        assert!(!p.mongo.srv);
        assert_eq!(p.mongo.query, "replicaSet=rs0&authSource=admin&tls=true");
        let mut c = cfg(Engine::MongoDb, p.endpoint);
        c.user = p.user;
        c.database = p.database;
        c.mongo = p.mongo;
        assert_eq!(
            to_url(&c),
            "mongodb://ada@h1:27017,h2:27018/shop?replicaSet=rs0&authSource=admin&tls=true"
        );
        assert_eq!(
            mongo_url(&c, Some("p@ss")),
            "mongodb://ada:p%40ss@h1:27017,h2:27018/shop?replicaSet=rs0&authSource=admin&tls=true"
        );
        let srv = parse("mongodb+srv://cluster0.example.net/").unwrap();
        assert!(srv.mongo.srv);
        let mut c = cfg(Engine::MongoDb, srv.endpoint);
        (c.user, c.database) = (None, None);
        c.mongo = srv.mongo;
        assert_eq!(to_url(&c), "mongodb+srv://cluster0.example.net/");
    }

    #[test]
    fn pasted_urls() {
        let p = parse("postgresql://me:p%40ss%3Aw0rd@host/db?sslmode=require&application_name=x")
            .unwrap();
        assert_eq!(p.engine, Engine::Postgres);
        assert_eq!(p.endpoint, tcp("host", 5432));
        assert_eq!(p.user.as_deref(), Some("me"));
        assert_eq!(p.password, Some(Secret::new("p@ss:w0rd")));
        assert_eq!(p.database.as_deref(), Some("db"));
        assert_eq!(p.tls_mode, Some(TlsMode::Require));
        let p = parse(" mariadb://root@127.0.0.1/?ssl-mode=VERIFY_IDENTITY ").unwrap();
        assert_eq!(
            (p.engine, p.endpoint, p.database, p.tls_mode),
            (
                Engine::MySql,
                tcp("127.0.0.1", 3306),
                None,
                Some(TlsMode::VerifyFull)
            )
        );
        assert_eq!(
            parse("sqlite:data.db").unwrap().endpoint,
            Endpoint::File("data.db".into())
        );
        let p = parse("duckdb:///Users/me/a%20b.duckdb?mode=ro").unwrap();
        assert_eq!(
            (p.engine, p.endpoint, p.read_only),
            (
                Engine::DuckDb,
                Endpoint::File("/Users/me/a b.duckdb".into()),
                true
            )
        );
        let p = parse("duckdb::memory:").unwrap();
        assert_eq!(
            (p.engine, p.endpoint, p.read_only),
            (Engine::DuckDb, Endpoint::File(crate::MEMORY.into()), false)
        );
        for bad in [
            "localhost:5432",
            "redis://h",
            "postgres://h:99999/",
            "postgres://u@h/%zz",
            "sqlite://",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
