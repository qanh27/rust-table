//! The connections window's list, without GPUI: sections in the
//! user's group order, search, and the line under each name.

use std::path::Path;

use rt_core::{ConnectionConfig, ConnectionId, Endpoint, Engine, EnvTag, SafeMode, SecretRef};

use crate::storage::store::Connections;

/// The section of connections with no group.
pub const NO_GROUP: &str = "No group";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// The group's name (shown as a block label), or [`NO_GROUP`].
    pub label: String,
    pub ids: Vec<ConnectionId>,
}

/// The visible sections: groups in saved order (a group only a connection
/// names comes after them), then no group; connections in saved order.
/// Sections with nothing matching `query` are left out.
pub fn sections(c: &Connections, query: &str) -> Vec<Section> {
    let mut labels: Vec<Option<&str>> = c.groups.iter().map(|g| Some(g.as_str())).collect();
    for cfg in &c.connections {
        let g = cfg.group.as_deref();
        if g.is_some() && !labels.contains(&g) {
            labels.push(g);
        }
    }
    labels.push(None);
    labels
        .into_iter()
        .filter_map(|label| {
            let ids: Vec<ConnectionId> = c
                .connections
                .iter()
                .filter(|cfg| cfg.group.as_deref() == label && matches(cfg, query))
                .map(|cfg| cfg.id)
                .collect();
            (!ids.is_empty()).then(|| Section {
                label: label.unwrap_or(NO_GROUP).to_string(),
                ids,
            })
        })
        .collect()
}

/// Case-insensitive match on name, host (database, socket or file, and the
/// SSH host), database and group. An empty query matches everything.
pub fn matches(cfg: &ConnectionConfig, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let endpoint = match &cfg.endpoint {
        Endpoint::Tcp { host, .. } => host.clone(),
        Endpoint::Socket(p) | Endpoint::File(p) => p.display().to_string(),
    };
    [
        Some(cfg.name.as_str()),
        Some(endpoint.as_str()),
        cfg.database.as_deref(),
        cfg.group.as_deref(),
        cfg.ssh.as_ref().map(|s| s.host.as_str()),
    ]
    .into_iter()
    .flatten()
    .any(|field| field.to_lowercase().contains(&q))
}

/// The engine and where: "PostgreSQL, localhost:5432", "PostgreSQL, via
/// bastion.example.com", "MySQL, /tmp/mysql.sock", "SQLite, ~/data/app.sqlite".
pub fn where_line(cfg: &ConnectionConfig, home: Option<&Path>) -> String {
    let place = match (&cfg.ssh, &cfg.endpoint) {
        (Some(ssh), Endpoint::Tcp { .. } | Endpoint::Socket(_)) => format!("via {}", ssh.host),
        (None, Endpoint::Tcp { host, port }) if host.contains(':') => format!("[{host}]:{port}"),
        (None, Endpoint::Tcp { host, port }) => format!("{host}:{port}"),
        (_, Endpoint::Socket(p) | Endpoint::File(p)) => {
            match home.and_then(|h| p.strip_prefix(h).ok()) {
                Some(rest) => format!("~/{}", rest.display()),
                None => p.display().to_string(),
            }
        }
    };
    format!("{}, {place}", cfg.engine.info().name)
}

/// Copy as URL: the connection without any secret. A config never holds
/// one (secrets live in the Keychain), so none can leak into the URL.
pub fn copy_url(cfg: &ConnectionConfig) -> String {
    rt_core::url::to_url(cfg)
}

/// Safe mode's name, wherever the app shows it: the form, Settings, the
/// title block, confirm sheets.
pub fn safe_mode_label(mode: rt_core::SafeMode) -> &'static str {
    match mode {
        rt_core::SafeMode::Off => "Off",
        rt_core::SafeMode::ConfirmWrites => "Confirm writes",
        rt_core::SafeMode::ReadOnly => "Read only",
    }
}

/// The environment plate's text.
pub fn env_label(env: EnvTag) -> &'static str {
    match env {
        EnvTag::Production => "PRODUCTION",
        EnvTag::Staging => "STAGING",
        EnvTag::Testing => "TEST",
        EnvTag::Development => "DEV",
        EnvTag::Local => "LOCAL",
    }
}

/// The connection `delta` rows from `current` in list order (↑ ↓), staying
/// at the ends; the first one when nothing is selected.
pub fn step(
    sections: &[Section],
    current: Option<ConnectionId>,
    delta: isize,
) -> Option<ConnectionId> {
    let order: Vec<ConnectionId> = sections
        .iter()
        .flat_map(|s| s.ids.iter().copied())
        .collect();
    crate::model::workspace::sidebar::step_in(&order, current, delta)
}

/// The path of a `file://` URL's rest (`/Users/me/My%20db.sqlite`):
/// percent escapes decoded.
pub fn file_url_path(rest: &str) -> std::path::PathBuf {
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| char::from(c).to_digit(16);
        match (
            b[i],
            b.get(i + 1).copied().and_then(hex),
            b.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    std::path::PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

/// The engine a file opens with: SQLite's header, DuckDB's (`DUCK` at
/// byte 8), or for an empty or unreadable file, the first engine whose
/// names (`EngineInfo::file_extensions`) it has.
pub fn file_engine(path: &Path) -> Option<Engine> {
    use std::io::Read;
    let named = || {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Engine::ALL
            .into_iter()
            .find(|e| e.info().file_extensions.contains(&ext.as_str()))
    };
    let mut head = [0u8; 16];
    match std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) {
        Ok(16) if &head == b"SQLite format 3\0" => Some(Engine::Sqlite),
        Ok(n) if n >= 12 && &head[8..12] == b"DUCK" => Some(Engine::DuckDb),
        Ok(0) | Err(_) => named(),
        Ok(_) => None,
    }
}

/// The connection a dropped or opened file uses: a saved one of `engine`
/// to the same file, else a new one (not saved) named after it, Local, in
/// `safe`.
pub fn for_file(
    path: &Path,
    engine: Engine,
    saved: &Connections,
    safe: SafeMode,
) -> ConnectionConfig {
    let same = |p: &Path| {
        p == path
            || std::fs::canonicalize(p)
                .ok()
                .zip(std::fs::canonicalize(path).ok())
                .is_some_and(|(a, b)| a == b)
    };
    if let Some(c) = saved
        .connections
        .iter()
        .find(|c| c.engine == engine && matches!(&c.endpoint, Endpoint::File(p) if same(p)))
    {
        return c.clone();
    }
    ConnectionConfig {
        id: ConnectionId::new(),
        name: path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        group: None,
        engine,
        env: EnvTag::Local,
        safe_mode: safe,
        endpoint: Endpoint::File(path.to_path_buf()),
        user: None,
        database: None,
        secret: SecretRef::None,
        tls: Default::default(),
        ssh: None,
        startup_sql: None,
        keep_audit_values: false,
        deny_file_access: false,
        mongo: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use rt_core::{Engine, SecretRef, SshAuth, SshConfig};

    use super::*;

    fn conn(name: &str, group: Option<&str>, endpoint: Endpoint) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: name.into(),
            group: group.map(Into::into),
            engine: Engine::Postgres,
            env: EnvTag::Local,
            safe_mode: Default::default(),
            endpoint,
            user: Some("app".into()),
            database: Some("shop".into()),
            secret: SecretRef::Keychain,
            tls: Default::default(),
            ssh: None,
            startup_sql: None,
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    fn tcp(host: &str) -> Endpoint {
        Endpoint::Tcp {
            host: host.into(),
            port: 5432,
        }
    }

    fn sample() -> Connections {
        let mut c = Connections {
            groups: vec!["Fleet".into(), "Empty".into(), "Clients".into()],
            ..Default::default()
        };
        c.upsert(conn("loose", None, tcp("localhost")));
        c.upsert(conn("billing", Some("Clients"), tcp("db-billing.internal")));
        c.upsert(conn(
            "fleet-orders",
            Some("Fleet"),
            tcp("pg-primary.fleet.internal"),
        ));
        c.upsert(conn("stray", Some("Unlisted"), tcp("h")));
        c.upsert(conn("fleet-dev", Some("Fleet"), tcp("localhost")));
        c
    }

    fn names(c: &Connections, s: &[Section]) -> Vec<(String, Vec<String>)> {
        s.iter()
            .map(|s| {
                let names = s
                    .ids
                    .iter()
                    .map(|&id| c.get(id).map(|c| c.name.clone()).unwrap_or_default());
                (s.label.clone(), names.collect())
            })
            .collect()
    }

    #[test]
    fn sections_in_group_order_then_no_group() {
        let c = sample();
        assert_eq!(
            names(&c, &sections(&c, "")),
            [
                (
                    "Fleet".to_string(),
                    vec!["fleet-orders".to_string(), "fleet-dev".into()]
                ),
                ("Clients".into(), vec!["billing".into()]),
                ("Unlisted".into(), vec!["stray".into()]),
                (NO_GROUP.into(), vec!["loose".into()]),
            ]
        );
    }

    #[test]
    fn search_hides_empty_sections() {
        let mut c = sample();
        assert_eq!(
            names(&c, &sections(&c, "  LOCALHOST ")),
            [
                ("Fleet".to_string(), vec!["fleet-dev".to_string()]),
                (NO_GROUP.into(), vec!["loose".into()]),
            ]
        );
        // Group names, databases and the SSH host match too.
        assert_eq!(sections(&c, "client").len(), 1);
        assert_eq!(sections(&c, "shop").len(), 4);
        assert!(sections(&c, "bastion").is_empty());
        let id = c.connections[0].id;
        let mut cfg = c.connections[0].clone();
        cfg.ssh = Some(SshConfig {
            host: "bastion.example.com".into(),
            port: 22,
            user: "ops".into(),
            auth: SshAuth::Agent,
            secret: SecretRef::None,
            use_system_ssh: false,
        });
        c.upsert(cfg);
        assert_eq!(sections(&c, "bastion")[0].ids, [id]);
    }

    #[test]
    fn where_lines() {
        let home = Path::new("/Users/me");
        let mut c = conn("a", None, tcp("localhost"));
        assert_eq!(where_line(&c, Some(home)), "PostgreSQL, localhost:5432");
        c.endpoint = Endpoint::Tcp {
            host: "::1".into(),
            port: 5433,
        };
        assert_eq!(where_line(&c, Some(home)), "PostgreSQL, [::1]:5433");
        c.engine = Engine::MySql;
        c.endpoint = Endpoint::Socket("/tmp/mysql.sock".into());
        assert_eq!(where_line(&c, Some(home)), "MySQL, /tmp/mysql.sock");
        c.engine = Engine::Sqlite;
        c.endpoint = Endpoint::File("/Users/me/data/app.sqlite".into());
        assert_eq!(where_line(&c, Some(home)), "SQLite, ~/data/app.sqlite");
        assert_eq!(where_line(&c, None), "SQLite, /Users/me/data/app.sqlite");
    }

    #[test]
    fn arrow_keys_follow_list_order() {
        let c = sample();
        let s = sections(&c, "");
        let order: Vec<_> = s.iter().flat_map(|s| s.ids.clone()).collect();
        assert_eq!(step(&s, None, 1), Some(order[0]));
        assert_eq!(step(&s, Some(order[0]), 1), Some(order[1]));
        // Across sections, and stopping at both ends.
        assert_eq!(step(&s, Some(order[1]), 1), Some(order[2]));
        assert_eq!(step(&s, Some(order[0]), -1), Some(order[0]));
        assert_eq!(step(&s, Some(order[4]), 1), Some(order[4]));
        assert_eq!(step(&[], None, 1), None);
    }

    #[test]
    fn copied_url_has_no_password() {
        // A pasted URL's password goes to the Keychain, never into the config.
        let parts = rt_core::url::parse("postgres://app:hunter2@db:5433/shop").unwrap();
        assert!(parts.password.is_some());
        let mut c = conn("a", None, parts.endpoint);
        c.user = parts.user;
        c.database = parts.database;
        c.ssh = Some(SshConfig {
            host: "bastion".into(),
            port: 22,
            user: "ops".into(),
            auth: SshAuth::Password,
            secret: SecretRef::Keychain,
            use_system_ssh: false,
        });
        let url = copy_url(&c);
        assert_eq!(url, "postgres://app@db:5433/shop");
        assert!(!url.contains("hunter2"));
    }

    #[test]
    fn duplicate_and_move() {
        let mut c = sample();
        let orders = c.connections[2].id;
        let copy = c.duplicate(orders).unwrap();
        assert_eq!(c.connections[3].id, copy);
        assert_eq!(c.connections[3].name, "fleet-orders copy");
        assert_ne!(copy, orders);
        assert!(c.move_to_group(copy, Some("New".into())));
        assert_eq!(c.groups.last().map(String::as_str), Some("New"));
        assert!(c.move_to_group(copy, None));
        assert_eq!(c.get(copy).and_then(|c| c.group.clone()), None);
        assert!(!c.move_to_group(ConnectionId::new(), None));
    }

    #[test]
    fn files_open_by_their_header() {
        let dir = std::env::temp_dir().join(format!("rt-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("app.data");
        std::fs::write(&real, b"SQLite format 3\0rest of the page").unwrap();
        let empty = dir.join("new.db");
        std::fs::write(&empty, b"").unwrap();
        let text = dir.join("notes.db");
        std::fs::write(&text, b"just some text, not a database").unwrap();
        let csv = dir.join("rows.csv");
        std::fs::write(&csv, b"").unwrap();
        let duck = dir.join("warehouse.db");
        std::fs::write(&duck, b"\0\0\0\0\0\0\0\0DUCK\x40\0\0\0").unwrap();
        let sqlite = Some(Engine::Sqlite);
        assert_eq!(file_engine(&real), sqlite, "the header, whatever the name");
        assert_eq!(file_engine(&duck), Some(Engine::DuckDb), "DuckDB's header");
        assert_eq!(file_engine(&empty), sqlite, "empty, with a SQLite name");
        assert_eq!(
            file_engine(&dir.join("missing.SQLITE")),
            sqlite,
            "unreadable, named"
        );
        assert_eq!(
            file_engine(&dir.join("missing.duckdb")),
            Some(Engine::DuckDb)
        );
        assert_eq!(file_engine(&text), None, "a header no engine has");
        assert_eq!(file_engine(&csv), None, "empty, another name");

        let mut saved = Connections::default();
        assert_eq!(
            for_file(&duck, Engine::DuckDb, &saved, SafeMode::Off).engine,
            Engine::DuckDb
        );
        let fresh = for_file(&real, Engine::Sqlite, &saved, SafeMode::ReadOnly);
        assert_eq!(
            (
                fresh.name.as_str(),
                fresh.env,
                fresh.safe_mode,
                fresh.engine
            ),
            (
                "app.data",
                EnvTag::Local,
                SafeMode::ReadOnly,
                Engine::Sqlite
            )
        );
        assert_eq!(fresh.endpoint, Endpoint::File(real.clone()));
        let mut kept = fresh.clone();
        kept.name = "Fleet cache".into();
        kept.env = EnvTag::Staging;
        kept.endpoint = Endpoint::File(dir.join(".").join("app.data"));
        saved.connections.push(kept.clone());
        assert_eq!(
            for_file(&real, Engine::Sqlite, &saved, SafeMode::Off),
            kept,
            "the saved one"
        );
        assert_ne!(
            for_file(&empty, Engine::Sqlite, &saved, SafeMode::Off).id,
            kept.id
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_urls() {
        assert_eq!(
            file_url_path("/Users/me/My%20db.sqlite"),
            std::path::PathBuf::from("/Users/me/My db.sqlite")
        );
        assert_eq!(
            file_url_path("/tmp/caf%C3%A9.db"),
            std::path::PathBuf::from("/tmp/café.db")
        );
        assert_eq!(file_url_path("/a%2"), std::path::PathBuf::from("/a%2"));
    }
}
