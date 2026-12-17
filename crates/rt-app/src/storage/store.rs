//! App storage in `~/Library/Application Support/rust-table/`:
//! `connections.json`, `state.json` and `settings.toml`. Files
//! are written atomically (temp file, fsync, rename). A file that can't be
//! read as ours is moved aside as `<name>.broken` and the defaults are used,
//! so the app always starts; the caller tells the user.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use rt_core::{ConnectionConfig, ConnectionId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::model::grid::Layout;

const CONNECTIONS: &str = "connections.json";
const STATE: &str = "state.json";
const SETTINGS: &str = "settings.toml";

/// What the app remembers between runs that isn't a connection: each
/// table's column layout, each connection's SQL tabs and
/// the main window's session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppState {
    /// By [`AppState::table_key`].
    #[serde(default)]
    pub tables: BTreeMap<String, Layout>,
    /// By connection id, in tab order.
    #[serde(default)]
    pub sql: BTreeMap<String, Vec<SavedSql>>,
    #[serde(default)]
    pub session: Session,
    /// The overview's dragged cards, by [`AppState::map_key`].
    #[serde(default)]
    pub maps: BTreeMap<String, SavedMap>,
    /// The overview's named subsets, by [`AppState::map_key`], in the
    /// order they were saved.
    #[serde(default)]
    pub subsets: BTreeMap<String, Vec<Subset>>,
}

/// A part of a database's map kept under a name: its tables and views by
/// `schema.name`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Subset {
    pub name: String,
    pub tables: Vec<String>,
}

/// Where cards were dragged on a database's map, by `schema.name`; kept
/// while the schema's tables and keys are as they were (`fingerprint`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedMap {
    pub fingerprint: u64,
    pub places: BTreeMap<String, (f32, f32)>,
}

/// The main window as it was left.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// Its connection tabs, in order.
    #[serde(default)]
    pub open: Vec<SavedConnection>,
    /// The current one, by place in `open`.
    #[serde(default)]
    pub current: Option<usize>,
    /// The window's place and size: x, y, width, height.
    #[serde(default)]
    pub bounds: Option<[f32; 4]>,
    /// The pane sizes the user dragged.
    #[serde(default)]
    pub panes: crate::shell::panes::Panes,
}

/// A connection tab: which connection, the database it showed, its tabs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedConnection {
    pub id: ConnectionId,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub tabs: Vec<SavedTab>,
    /// The active tab, by place in `tabs`.
    #[serde(default)]
    pub active: Option<usize>,
}

/// An object tab (a SQL tab's text is kept in [`AppState::sql`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub kind: crate::model::workspace::ObjectKind,
    #[serde(default)]
    pub schema: Option<String>,
    pub name: String,
    #[serde(default)]
    pub structure: bool,
}

/// A SQL tab's name and text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSql {
    pub name: String,
    pub text: String,
}

impl AppState {
    /// A table's key: its connection, database, schema and name.
    pub fn table_key(
        connection: ConnectionId,
        database: Option<&str>,
        schema: Option<&str>,
        table: &str,
    ) -> String {
        format!(
            "{}/{}/{}/{table}",
            connection.0,
            database.unwrap_or_default(),
            schema.unwrap_or_default()
        )
    }

    pub fn layout(&self, key: &str) -> Layout {
        self.tables.get(key).cloned().unwrap_or_default()
    }

    /// Keeps the layout; an untouched one is not kept.
    pub fn set_layout(&mut self, key: &str, layout: Layout) {
        if layout.is_empty() {
            self.tables.remove(key);
        } else {
            self.tables.insert(key.to_string(), layout);
        }
    }

    pub fn map_key(connection: ConnectionId, database: &str) -> String {
        format!("{}/{database}", connection.0)
    }

    /// The places saved for a map with this fingerprint.
    pub fn map_places(&self, key: &str, fingerprint: u64) -> BTreeMap<String, (f32, f32)> {
        self.maps
            .get(key)
            .filter(|m| m.fingerprint == fingerprint)
            .map(|m| m.places.clone())
            .unwrap_or_default()
    }

    /// Keeps the places; none: nothing kept.
    pub fn set_map_places(
        &mut self,
        key: &str,
        fingerprint: u64,
        places: BTreeMap<String, (f32, f32)>,
    ) {
        if places.is_empty() {
            self.maps.remove(key);
        } else {
            self.maps.insert(
                key.to_string(),
                SavedMap {
                    fingerprint,
                    places,
                },
            );
        }
    }

    pub fn subsets(&self, key: &str) -> &[Subset] {
        self.subsets.get(key).map_or(&[], Vec::as_slice)
    }

    /// Keeps `subset`, in place of one of the same name.
    pub fn set_subset(&mut self, key: &str, subset: Subset) {
        let list = self.subsets.entry(key.to_string()).or_default();
        match list.iter_mut().find(|s| s.name == subset.name) {
            Some(s) => *s = subset,
            None => list.push(subset),
        }
    }

    pub fn forget_subset(&mut self, key: &str, name: &str) {
        if let Some(list) = self.subsets.get_mut(key) {
            list.retain(|s| s.name != name);
            if list.is_empty() {
                self.subsets.remove(key);
            }
        }
    }

    /// A deleted connection's tables, maps, subsets and SQL tabs are
    /// forgotten.
    pub fn forget_connection(&mut self, connection: ConnectionId) {
        let prefix = format!("{}/", connection.0);
        self.tables.retain(|k, _| !k.starts_with(&prefix));
        self.maps.retain(|k, _| !k.starts_with(&prefix));
        self.subsets.retain(|k, _| !k.starts_with(&prefix));
        self.sql.remove(&connection.0.to_string());
    }

    pub fn sql_tabs(&self, connection: ConnectionId) -> &[SavedSql] {
        self.sql
            .get(&connection.0.to_string())
            .map_or(&[], Vec::as_slice)
    }

    /// Keeps the connection's SQL tabs; none: nothing kept.
    pub fn set_sql_tabs(&mut self, connection: ConnectionId, tabs: Vec<SavedSql>) {
        let key = connection.0.to_string();
        if tabs.is_empty() {
            self.sql.remove(&key);
        } else {
            self.sql.insert(key, tabs);
        }
    }
}

/// The saved connections and their groups. Secrets are never here: they
/// live in the Keychain (`secrets.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connections {
    pub version: u32,
    /// Groups in list order, empty ones included; a connection names its
    /// group in `ConnectionConfig::group`.
    pub groups: Vec<String>,
    pub connections: Vec<ConnectionConfig>,
}

impl Default for Connections {
    fn default() -> Self {
        Connections {
            version: 1,
            groups: Vec::new(),
            connections: Vec::new(),
        }
    }
}

impl Connections {
    pub fn get(&self, id: ConnectionId) -> Option<&ConnectionConfig> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// Adds the connection, or replaces the one with its id in place. Its
    /// group is added to `groups` if new.
    pub fn upsert(&mut self, cfg: ConnectionConfig) {
        if let Some(group) = &cfg.group
            && !self.groups.contains(group)
        {
            self.groups.push(group.clone());
        }
        match self.connections.iter_mut().find(|c| c.id == cfg.id) {
            Some(slot) => *slot = cfg,
            None => self.connections.push(cfg),
        }
    }

    /// Removes the connection (its secrets are `Secrets::delete`'s job).
    pub fn remove(&mut self, id: ConnectionId) -> Option<ConnectionConfig> {
        let i = self.connections.iter().position(|c| c.id == id)?;
        Some(self.connections.remove(i))
    }

    /// A copy under a new id, named "<name> copy", placed after the original.
    /// Its Keychain items are `Secrets::copy`'s job.
    pub fn duplicate(&mut self, id: ConnectionId) -> Option<ConnectionId> {
        let i = self.connections.iter().position(|c| c.id == id)?;
        let mut copy = self.connections[i].clone();
        copy.id = ConnectionId::new();
        copy.name = format!("{} copy", copy.name);
        let new_id = copy.id;
        self.connections.insert(i + 1, copy);
        Some(new_id)
    }

    /// Moves the connection into `group` (`None`: no group), adding the group
    /// if new.
    pub fn move_to_group(&mut self, id: ConnectionId, group: Option<String>) -> bool {
        let Some(mut cfg) = self.get(id).cloned() else {
            return false;
        };
        cfg.group = group;
        self.upsert(cfg);
        true
    }
}

/// What a load found.
#[derive(Debug)]
pub struct Loaded<T> {
    pub value: T,
    /// The unreadable file, moved aside; the defaults were used.
    pub broken: Option<PathBuf>,
}

/// `~/Library/Application Support/rust-table`.
pub fn app_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/rust-table"))
}

/// The app's log: macOS's place for it.
pub fn log_file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Logs/rust-table/rust-table.log"))
}

/// Over this, the log is moved aside at launch.
const LOG_MOST: u64 = 5 * 1024 * 1024;

/// Opens `path` for appending, its folder made first; a log over 5 MB is
/// moved to `<name>.1` (the one before it goes).
pub fn open_log(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > LOG_MOST) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        fs::rename(path, old)?;
    }
    fs::OpenOptions::new().create(true).append(true).open(path)
}

/// The bundle's licence notices (`make app` writes them), next to the
/// executable as macOS lays a bundle out: `Contents/MacOS/rust-table`,
/// `Contents/Resources/licenses.html`. `None` outside a bundle.
pub fn licences_file(exe: &Path) -> Option<PathBuf> {
    let file = exe.parent()?.parent()?.join("Resources/licenses.html");
    file.is_file().then_some(file)
}

/// The app's storage. The running app installs one as a GPUI global (the
/// workspace keeps column layouts through it); tests use their own.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl gpui_kit::Global for Store {}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Store { dir: dir.into() }
    }

    /// For the connections window, which tells the user about a broken
    /// file: one that doesn't parse is moved aside.
    pub fn load_connections(&self) -> anyhow::Result<Loaded<Connections>> {
        read_json(&self.dir.join(CONNECTIONS))
    }

    /// The saved connections for a caller that can't say the file is
    /// broken (session restore, opening a file): read, never moved aside,
    /// so the connections window still finds and reports it. Unreadable:
    /// none.
    pub fn peek_connections(&self) -> Connections {
        fs::read(self.dir.join(CONNECTIONS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_connections(&self, c: &Connections) -> anyhow::Result<()> {
        write_json(&self.dir.join(CONNECTIONS), c)
    }

    pub fn load_state(&self) -> anyhow::Result<Loaded<AppState>> {
        read_json(&self.dir.join(STATE))
    }

    pub fn save_state(&self, s: &AppState) -> anyhow::Result<()> {
        write_json(&self.dir.join(STATE), s)
    }

    /// Out-of-range values already replaced by their defaults.
    pub fn load_settings(&self) -> anyhow::Result<Loaded<crate::storage::settings::Settings>> {
        let loaded = read_with(&self.dir.join(SETTINGS), |b| {
            let text = std::str::from_utf8(b).map_err(|e| e.to_string())?;
            toml::from_str::<crate::storage::settings::Settings>(text).map_err(|e| e.to_string())
        })?;
        Ok(Loaded {
            value: loaded.value.checked(),
            broken: loaded.broken,
        })
    }

    pub fn save_settings(&self, s: &crate::storage::settings::Settings) -> anyhow::Result<()> {
        let path = self.dir.join(SETTINGS);
        let text = toml::to_string_pretty(s)?;
        write_atomic(&path, text.as_bytes()).with_context(|| format!("writing {}", path.display()))
    }

    /// Where the files are (Show in Finder).
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// A missing file is the defaults. One that doesn't parse is renamed to
/// `<name>.broken` (`.broken-2` and on when that is taken: an older copy
/// is never replaced) and is the defaults too.
fn read_json<T: DeserializeOwned + Default>(path: &Path) -> anyhow::Result<Loaded<T>> {
    read_with(path, |b| {
        serde_json::from_slice(b).map_err(|e| e.to_string())
    })
}

/// `<path>.broken`, or the first free `<path>.broken-<n>`.
fn aside_name(path: &Path) -> PathBuf {
    let with = |suffix: String| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    std::iter::once(with(".broken".into()))
        .chain((2u32..).map(|n| with(format!(".broken-{n}"))))
        .find(|p| !p.exists())
        .unwrap_or_else(|| with(".broken".into()))
}

/// As `read_json`, with `parse` for the file's format.
fn read_with<T: Default>(
    path: &Path,
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> anyhow::Result<Loaded<T>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Loaded {
                value: T::default(),
                broken: None,
            });
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    match parse(&bytes) {
        Ok(value) => Ok(Loaded {
            value,
            broken: None,
        }),
        // Not the parser's message in the log: it can quote the file's text.
        Err(_) => {
            let aside = aside_name(path);
            fs::rename(path, &aside).with_context(|| format!("moving {} aside", path.display()))?;
            tracing::warn!(
                "{} doesn't parse; kept as {}",
                path.display(),
                aside.display()
            );
            Ok(Loaded {
                value: T::default(),
                broken: Some(aside),
            })
        }
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_atomic(path, &bytes).with_context(|| format!("writing {}", path.display()))
}

/// Temp file in the same directory, fsync, rename over the target: a crash
/// leaves the old file or the new one, never half of one.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no parent directory"))?;
    fs::create_dir_all(dir)?;
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let written = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use rt_core::{Endpoint, Engine, EnvTag, SafeMode, SecretRef, SshAuth, SshConfig, TlsConfig};

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rt-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn sample(name: &str, group: Option<&str>) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: name.into(),
            group: group.map(str::to_string),
            engine: Engine::Postgres,
            env: EnvTag::Production,
            safe_mode: SafeMode::ConfirmWrites,
            endpoint: Endpoint::Tcp {
                host: "db.example.com".into(),
                port: 5432,
            },
            user: Some("app".into()),
            database: Some("shop".into()),
            secret: SecretRef::Keychain,
            tls: TlsConfig::default(),
            ssh: Some(SshConfig {
                host: "bastion".into(),
                port: 22,
                user: "ops".into(),
                auth: SshAuth::Agent,
                secret: SecretRef::None,
                use_system_ssh: false,
            }),
            startup_sql: Some("SET search_path = shop".into()),
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    #[test]
    fn round_trip_and_groups() {
        let d = dir("roundtrip");
        let store = Store::new(&d);
        // Nothing yet: defaults, nothing broken, no file written.
        let loaded = store.load_connections().unwrap();
        assert_eq!(loaded.value, Connections::default());
        assert!(loaded.broken.is_none());
        assert!(!d.exists());

        let mut c = Connections::default();
        c.groups.push("Empty".into());
        let a = sample("Shop (prod)", Some("Clients"));
        let b = sample("Local", None);
        c.upsert(a.clone());
        c.upsert(b.clone());
        assert_eq!(c.groups, ["Empty", "Clients"]);
        let mut renamed = a.clone();
        renamed.name = "Shop".into();
        c.upsert(renamed.clone());
        assert_eq!(c.connections.len(), 2);
        assert_eq!(c.get(a.id), Some(&renamed));
        store.save_connections(&c).unwrap();

        let loaded = store.load_connections().unwrap();
        assert_eq!(loaded.value, c);
        assert!(loaded.broken.is_none());
        // No temp file left behind.
        let names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [CONNECTIONS]);

        assert_eq!(c.remove(b.id), Some(b));
        assert_eq!(c.remove(ConnectionId::new()), None);
        store.save_connections(&c).unwrap();
        assert_eq!(
            store.load_connections().unwrap().value.connections,
            [renamed]
        );
    }

    #[test]
    fn table_layouts_survive_a_restart() {
        let d = dir("state");
        let id = ConnectionId::new();
        let key = AppState::table_key(id, Some("fleet"), Some("public"), "orders");
        let mut state = Store::new(&d).load_state().unwrap().value;
        assert!(state.tables.is_empty(), "no file yet");
        let mut layout = Layout::default();
        layout.hide("notes");
        layout.set_width("customer", 180.0);
        layout.order = vec!["total".into(), "id".into()];
        state.set_layout(&key, layout.clone());
        state.set_layout("other", Layout::default());
        Store::new(&d).save_state(&state).unwrap();

        let back = Store::new(&d).load_state().unwrap().value;
        assert_eq!(back.layout(&key), layout);
        assert_eq!(back.tables.len(), 1, "an untouched layout isn't kept");
        let mut back = back;
        back.forget_connection(id);
        assert!(back.tables.is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn subsets_are_kept_by_name() {
        let d = dir("subsets");
        let id = ConnectionId::new();
        let key = AppState::map_key(id, "shop");
        let subset = |name: &str, tables: &[&str]| Subset {
            name: name.into(),
            tables: tables.iter().map(|t| t.to_string()).collect(),
        };
        let mut state = AppState::default();
        state.set_subset(&key, subset("billing", &["orders"]));
        state.set_subset(&key, subset("people", &["customers"]));
        state.set_subset(&key, subset("billing", &["orders", "invoices"]));
        Store::new(&d).save_state(&state).unwrap();
        let mut back = Store::new(&d).load_state().unwrap().value;
        assert_eq!(
            back.subsets(&key),
            [
                subset("billing", &["orders", "invoices"]),
                subset("people", &["customers"])
            ]
        );
        back.forget_subset(&key, "billing");
        assert_eq!(back.subsets(&key), [subset("people", &["customers"])]);
        back.forget_connection(id);
        assert!(back.subsets.is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_broken_file_is_kept_aside() {
        let d = dir("broken");
        let store = Store::new(&d);
        fs::create_dir_all(&d).unwrap();
        let path = d.join(CONNECTIONS);
        // Each broken file is kept: an older copy is never replaced.
        let names = [
            "connections.json.broken",
            "connections.json.broken-2",
            "connections.json.broken-3",
        ];
        for (garbage, name) in ["{\"version\": 1, \"connections\": [ {", "", "[]"]
            .into_iter()
            .zip(names)
        {
            fs::write(&path, garbage).unwrap();
            // Session restore reads it and leaves it for the window to report.
            assert_eq!(store.peek_connections(), Connections::default());
            assert!(path.exists(), "peeking moves nothing");
            let loaded = store.load_connections().unwrap();
            assert_eq!(loaded.value, Connections::default());
            let aside = loaded.broken.unwrap();
            assert_eq!(aside, d.join(name));
            assert_eq!(fs::read_to_string(&aside).unwrap(), garbage);
            assert!(!path.exists());
        }
        for name in names {
            assert!(d.join(name).exists(), "{name} kept");
        }
        // Saving after a fallback writes a good file beside the broken one.
        store.save_connections(&Connections::default()).unwrap();
        assert!(store.load_connections().unwrap().broken.is_none());
    }

    #[test]
    fn no_secret_is_written() {
        let d = dir("nosecret");
        let store = Store::new(&d);
        let mut c = Connections::default();
        c.upsert(sample("Shop", None));
        store.save_connections(&c).unwrap();
        let text = fs::read_to_string(d.join(CONNECTIONS)).unwrap();
        assert!(text.contains("\"secret\": \"keychain\""), "{text}");
        assert!(!text.to_lowercase().contains("password"), "{text}");
    }

    #[test]
    fn settings_out_of_range_and_broken() {
        let d = dir("settings");
        let store = Store::new(&d);
        let fresh = store.load_settings().unwrap();
        assert_eq!(fresh.value, crate::storage::settings::Settings::default());
        assert!(fresh.broken.is_none());
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(SETTINGS), "page_size = 1\nrow_cap = 500\n").unwrap();
        let loaded = store.load_settings().unwrap();
        assert_eq!(loaded.value.page_size, 300, "out of range: the default");
        assert_eq!(loaded.value.row_cap, 500);
        assert!(loaded.broken.is_none());
        let mut s = loaded.value;
        s.null_text = "∅".into();
        store.save_settings(&s).unwrap();
        assert_eq!(store.load_settings().unwrap().value, s);
        fs::write(d.join(SETTINGS), "row_cap = \"many\"\n").unwrap();
        let broken = store.load_settings().unwrap();
        assert_eq!(broken.value, crate::storage::settings::Settings::default());
        assert_eq!(broken.broken, Some(d.join("settings.toml.broken")));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_log_is_moved_aside_when_big_and_licences_are_found_in_a_bundle() {
        let dir = std::env::temp_dir().join(format!("rt-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log = dir.join("Logs/rust-table.log");
        let mut f = open_log(&log).unwrap();
        f.write_all(b"one\n").unwrap();
        drop(f);
        open_log(&log).unwrap().write_all(b"two\n").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "one\ntwo\n", "appended");
        fs::write(&log, vec![b'x'; (LOG_MOST + 1) as usize]).unwrap();
        open_log(&log).unwrap().write_all(b"fresh\n").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "fresh\n");
        assert_eq!(
            fs::metadata(dir.join("Logs/rust-table.log.1"))
                .unwrap()
                .len(),
            LOG_MOST + 1
        );

        let exe = dir.join("rust-table.app/Contents/MacOS/rust-table");
        assert_eq!(licences_file(&exe), None, "not a bundle");
        let notices = dir.join("rust-table.app/Contents/Resources/licenses.html");
        fs::create_dir_all(notices.parent().unwrap()).unwrap();
        fs::write(&notices, "<html></html>").unwrap();
        assert_eq!(licences_file(&exe), Some(notices));
        fs::remove_dir_all(&dir).unwrap();
    }
}
