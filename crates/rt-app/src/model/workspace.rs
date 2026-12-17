//! The main window's model, without GPUI: open connections, their object tabs,
//! tab navigation, and what the title block says.

pub mod picker;
pub mod sidebar;
pub mod structure;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rt_core::{ConnectionConfig, ConnectionId, DbError, DbObject, ServerInfo, TableRef};
use rt_service::{ConnectionHandle, JobId, SessionId};
use rt_sql::complete::{IndexTable, SchemaIndex};

use crate::model::text::rows_text;
use crate::storage::store::{SavedConnection, SavedTab, Session};

/// Where an open connection is.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Connecting {
        handle: ConnectionHandle,
        job: JobId,
    },
    Connected {
        handle: ConnectionHandle,
        server: ServerInfo,
    },
    Failed(DbError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Table,
    View,
    Function,
    Sql,
    /// The database's map and its views, triggers and functions.
    Overview,
    /// The server's users and roles, and their privileges.
    Users,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectTab {
    pub kind: ObjectKind,
    /// Schema, when the engine has them.
    pub schema: Option<String>,
    pub name: String,
    /// Opened by the tab's first job; closed with the tab.
    pub session: Option<SessionId>,
    /// Showing Structure rather than Data.
    pub structure: bool,
    /// The title block's last cell for this tab: each tab runs on its own
    /// session, so one tab's query never holds up another's (M2 exit).
    pub activity: Activity,
}

impl ObjectTab {
    /// Whether this tab shows the object `kind` `schema`.`name`.
    pub fn is(&self, kind: ObjectKind, schema: Option<&str>, name: &str) -> bool {
        self.kind == kind && self.schema.as_deref() == schema && self.name == name
    }

    /// A tab not yet opened in the service: Data, idle.
    pub fn new(kind: ObjectKind, schema: Option<String>, name: impl Into<String>) -> Self {
        ObjectTab {
            kind,
            schema,
            name: name.into(),
            session: None,
            structure: false,
            activity: Activity::Idle,
        }
    }
}

/// The title block's last cell.
#[derive(Debug, Clone, PartialEq)]
pub enum Activity {
    Idle,
    Running {
        job: JobId,
        sql: String,
        phase: Phase,
    },
    Done {
        sql: String,
        took: Duration,
    },
    Cancelled {
        /// `None`: Cancel at its confirmation sheet, so nothing was sent.
        took: Option<Duration>,
    },
    Failed {
        title: String,
    },
}

/// Where a running job is: the one place its clock lives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    /// At a confirmation sheet, shown or queued: nothing is sent yet, so
    /// there is no clock.
    Asking,
    /// Reading since `since`: from the submit, or from the answer or the
    /// session opening, whichever came last.
    Running { since: std::time::Instant },
    /// Stopped at the row cap after `rows` rows; `since` is kept,
    /// so the run's time covers it whole once it reads on.
    Paused {
        since: std::time::Instant,
        rows: u64,
    },
}

impl Phase {
    /// The statement's time so far; none while it waits for an answer.
    pub fn elapsed(&self) -> Duration {
        match self {
            Phase::Asking => Duration::ZERO,
            Phase::Running { since } | Phase::Paused { since, .. } => since.elapsed(),
        }
    }
}

/// The sidebar's objects.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Loaded {
    #[default]
    NotLoaded,
    Loading,
    Ready(Vec<DbObject>),
    Failed(DbError),
}

/// What the sidebar shows for a connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    /// The database listed (the profile's, SQLite's `main`, or the first).
    pub database: Option<String>,
    /// Postgres: the schema listed.
    pub schema: Option<String>,
    pub objects: Loaded,
    pub filter: String,
    /// The selected object (an index into the objects).
    pub selected: Option<usize>,
    /// The list as shown, recomputed when objects, schema or filter change.
    pub rows: Vec<crate::model::workspace::sidebar::Row>,
    /// The server's databases (system ones left out), read for ⌘K.
    pub databases: Vec<String>,
    /// Columns read for SQL completion, by schema and table.
    pub columns: HashMap<(Option<String>, String), Vec<String>>,
    /// The completion index for `schema`, until the objects, the columns or
    /// the schema change.
    pub(crate) completion: Option<(Option<String>, Arc<SchemaIndex>)>,
}

impl Catalog {
    pub fn objects(&self) -> &[DbObject] {
        match &self.objects {
            Loaded::Ready(o) => o,
            _ => &[],
        }
    }

    /// Recomputes the rows (after the objects, schema or filter changed).
    pub fn refilter(&mut self) {
        self.rows = crate::model::workspace::sidebar::rows(
            self.objects(),
            self.schema.as_deref(),
            &self.filter,
        );
    }

    /// The loaded list: picks the schema (once) and keeps the selection by
    /// name.
    /// `preferred`: the engine's `default_schema`.
    pub fn set_objects(&mut self, objects: Vec<DbObject>, preferred: Option<&str>) {
        let selected = self
            .selected
            .and_then(|i| self.objects().get(i))
            .map(|o| (o.schema.clone(), o.name.clone(), o.kind));
        if self.schema.is_none() {
            self.schema = crate::model::workspace::sidebar::default_schema(&objects, preferred);
        }
        self.selected = selected.and_then(|(schema, name, kind)| {
            objects
                .iter()
                .position(|o| o.schema == schema && o.name == name && o.kind == kind)
        });
        self.objects = Loaded::Ready(objects);
        // A reload (refresh, another database): columns are read again.
        self.columns.clear();
        self.completion = None;
        self.refilter();
    }

    /// What SQL completion knows: the tables, views, schemas and
    /// functions listed, with the columns read so far.
    pub fn completion_index(&mut self) -> Arc<SchemaIndex> {
        if let Some((schema, index)) = &self.completion
            && *schema == self.schema
        {
            return index.clone();
        }
        let index = Arc::new(schema_index(
            self.objects(),
            self.schema.clone(),
            &self.columns,
        ));
        self.completion = Some((self.schema.clone(), index.clone()));
        index
    }

    /// A table's columns, read for completion (none: it couldn't be read).
    pub fn set_columns(&mut self, table: &TableRef, columns: Vec<String>) {
        self.columns
            .insert((table.schema.clone(), table.name.clone()), columns);
        self.completion = None;
    }
}

fn schema_index(
    objects: &[DbObject],
    default_schema: Option<String>,
    columns: &HashMap<(Option<String>, String), Vec<String>>,
) -> SchemaIndex {
    let mut schemas: Vec<String> = objects.iter().filter_map(|o| o.schema.clone()).collect();
    schemas.sort();
    schemas.dedup();
    let tables = objects
        .iter()
        .filter(|o| {
            matches!(
                o.kind,
                rt_core::ObjectKind::Table
                    | rt_core::ObjectKind::View
                    | rt_core::ObjectKind::MaterializedView
            )
        })
        .map(|o| IndexTable {
            schema: o.schema.clone(),
            name: o.name.clone(),
            view: o.kind != rt_core::ObjectKind::Table,
            columns: columns.get(&(o.schema.clone(), o.name.clone())).cloned(),
        })
        .collect();
    let mut functions: Vec<String> = objects
        .iter()
        .filter(|o| {
            matches!(
                o.kind,
                rt_core::ObjectKind::Function | rt_core::ObjectKind::Procedure
            )
        })
        .map(|o| o.name.clone())
        .collect();
    functions.sort();
    functions.dedup();
    SchemaIndex {
        schemas,
        default_schema,
        tables,
        functions,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenConnection {
    pub cfg: ConnectionConfig,
    pub state: State,
    pub tabs: Vec<ObjectTab>,
    pub active_tab: Option<usize>,
    pub catalog: Catalog,
}

impl OpenConnection {
    /// The database the sidebar lists, when it is known without asking:
    /// the one shown, else the profile's, else the engine's own (SQLite's
    /// `main`). `None`: list the databases and take [`first_user_database`].
    pub fn listed_database(&self) -> Option<String> {
        self.catalog
            .database
            .clone()
            .or_else(|| self.cfg.database.clone())
            .or_else(|| self.cfg.engine.info().default_database.map(str::to_string))
    }

    /// What reopens of it: the database it
    /// shows (unless it is the engine's only one) and its tabs.
    pub fn saved(&self) -> SavedConnection {
        let only = self.cfg.engine.info().default_database;
        SavedConnection {
            id: self.cfg.id,
            database: self
                .catalog
                .database
                .clone()
                .or_else(|| self.cfg.database.clone())
                .filter(|d| Some(d.as_str()) != only),
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    kind: t.kind,
                    schema: t.schema.clone(),
                    name: t.name.clone(),
                    structure: t.structure,
                })
                .collect(),
            active: self.active_tab,
        }
    }

    /// Puts its saved tabs back, in their order, once it is connected. The
    /// SQL tabs are already there (with their text); one whose text is gone
    /// is left out, and SQL tabs the session didn't list stay after.
    pub fn restore_tabs(&mut self, saved: &SavedConnection) {
        let mut rest = std::mem::take(&mut self.tabs);
        self.active_tab = None;
        for (i, t) in saved.tabs.iter().enumerate() {
            let same = |o: &ObjectTab| o.is(t.kind, t.schema.as_deref(), &t.name);
            let tab = match rest.iter().position(same) {
                Some(at) => rest.remove(at),
                None if t.kind == ObjectKind::Sql => continue,
                None => ObjectTab::new(t.kind, t.schema.clone(), t.name.clone()),
            };
            if saved.active == Some(i) {
                self.active_tab = Some(self.tabs.len());
            }
            self.tabs.push(ObjectTab {
                structure: t.structure && matches!(t.kind, ObjectKind::Table | ObjectKind::View),
                ..tab
            });
        }
        self.tabs.extend(rest);
        if self.active_tab.is_none() && !self.tabs.is_empty() {
            self.active_tab = Some(0);
        }
    }

    pub fn handle(&self) -> Option<ConnectionHandle> {
        match self.state {
            State::Connecting { handle, .. } | State::Connected { handle, .. } => Some(handle),
            State::Failed(_) => None,
        }
    }

    /// The active tab's activity (`Idle` with none).
    pub fn activity(&self) -> &Activity {
        const IDLE: &Activity = &Activity::Idle;
        self.active_tab
            .and_then(|t| self.tabs.get(t))
            .map_or(IDLE, |t| &t.activity)
    }

    /// The tab running `job`.
    pub fn running_tab(&mut self, job: JobId) -> Option<&mut ObjectTab> {
        self.tabs
            .iter_mut()
            .find(|t| matches!(t.activity, Activity::Running { job: j, .. } if j == job))
    }

    /// The active tab, when it shows a table's or view's rows.
    pub fn browsing(&self) -> Option<&ObjectTab> {
        let t = self.current_tab()?;
        (matches!(t.kind, ObjectKind::Table | ObjectKind::View) && !t.structure).then_some(t)
    }

    /// The tab shown, if `active_tab` names one that is still open.
    pub fn current_tab(&self) -> Option<&ObjectTab> {
        self.active_tab.and_then(|t| self.tabs.get(t))
    }

    /// The tab shown, to change.
    pub fn current_tab_mut(&mut self) -> Option<&mut ObjectTab> {
        self.active_tab.and_then(|t| self.tabs.get_mut(t))
    }

    /// The open connection's SQL dialect.
    pub fn dialect(&self) -> Option<rt_sql::Dialect> {
        match &self.state {
            State::Connected { server, .. } => rt_sql::Dialect::for_server(server),
            _ => None,
        }
    }

    /// Whether the connection is open (its catalog may still be loading).
    pub fn is_connected(&self) -> bool {
        matches!(self.state, State::Connected { .. })
    }

    /// Open to a server that runs SQL: SQL tabs and the Overview are for
    /// it (a document connection browses its collections only).
    pub fn runs_sql(&self) -> bool {
        self.dialect().is_some()
    }

    /// The tab's table as queries name it: with the listed database where a
    /// connection reads several (MySQL, SQLite), with its schema where the
    /// engine has them (Postgres).
    pub fn table_ref(&self, tab: &ObjectTab) -> TableRef {
        self.object_ref(tab.schema.as_deref(), &tab.name)
    }

    /// `schema`.`name` in the catalog's database, named as the session
    /// needs it: with its database where a connection has several.
    pub fn object_ref(&self, schema: Option<&str>, name: &str) -> TableRef {
        let database = (!self.cfg.engine.info().one_database_per_connection)
            .then(|| self.catalog.database.clone())
            .flatten();
        TableRef {
            database,
            schema: schema.map(str::to_string),
            name: name.to_string(),
        }
    }

    /// The tab's key in `state.json` and among the window's grids.
    pub fn table_key(&self, tab: &ObjectTab) -> String {
        self.object_key(tab.schema.as_deref(), &tab.name)
    }

    /// The key [`Self::table_key`] gives the tab of `schema`.`name`.
    pub fn object_key(&self, schema: Option<&str>, name: &str) -> String {
        crate::storage::store::AppState::table_key(
            self.cfg.id,
            self.catalog.database.as_deref(),
            schema,
            name,
        )
    }

    /// Closes the object tabs of `schema`.`name` (it was dropped).
    pub fn close_object_tabs(&mut self, schema: Option<&str>, name: &str) -> Closed {
        let mut sessions = Vec::new();
        // By position, from the end: the active tab stays the one it was,
        // even beside another schema's table of the same name.
        for i in (0..self.tabs.len()).rev() {
            let t = &self.tabs[i];
            if t.kind != ObjectKind::Sql && t.schema.as_deref() == schema && t.name == name {
                sessions.extend(self.tabs.remove(i).session);
                self.active_tab = after_remove(self.active_tab, i, self.tabs.len());
            }
        }
        Closed {
            sessions,
            connection: None,
        }
    }

    /// The catalog's row estimate for the tab's table.
    pub fn estimate(&self, tab: &ObjectTab) -> Option<u64> {
        self.catalog
            .objects()
            .iter()
            .find(|o| o.schema == tab.schema && o.name == tab.name)
            .and_then(|o| o.estimated_rows)
    }
}

/// What the caller must close in the service after a tab or connection
/// is closed.
#[derive(Debug, Default, PartialEq)]
pub struct Closed {
    pub sessions: Vec<SessionId>,
    pub connection: Option<ConnectionHandle>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Workspace {
    pub connections: Vec<OpenConnection>,
    pub active: Option<usize>,
}

impl Workspace {
    /// The connection's tab, if it is open.
    pub fn find(&self, id: ConnectionId) -> Option<usize> {
        self.connections.iter().position(|c| c.cfg.id == id)
    }

    /// Adds a connection tab (connecting) and makes it active. A connection
    /// already open is only brought forward: `false`. One that failed takes
    /// `cfg`, the profile as saved now, for its next try (a profile
    /// edited after a failure was once retried as it was before).
    pub fn open(&mut self, cfg: ConnectionConfig, state: impl FnOnce() -> State) -> bool {
        if let Some(i) = self.find(cfg.id) {
            self.active = Some(i);
            if matches!(self.connections[i].state, State::Failed(_)) {
                self.connections[i].cfg = cfg;
            }
            return false;
        }
        self.connections.push(OpenConnection {
            cfg,
            state: state(),
            tabs: Vec::new(),
            active_tab: None,
            catalog: Catalog::default(),
        });
        self.active = Some(self.connections.len() - 1);
        true
    }

    /// What reopens; a connection in
    /// `waiting` hasn't got its saved tabs back yet, so they are kept as
    /// they were saved.
    pub fn session(&self, waiting: &HashMap<ConnectionId, SavedConnection>) -> Session {
        Session {
            open: self
                .connections
                .iter()
                .map(|c| waiting.get(&c.cfg.id).cloned().unwrap_or_else(|| c.saved()))
                .collect(),
            current: self.active,
            bounds: None,
            panes: crate::shell::panes::Panes::default(),
        }
    }

    pub fn current(&self) -> Option<&OpenConnection> {
        self.connections.get(self.active?)
    }

    pub fn current_mut(&mut self) -> Option<&mut OpenConnection> {
        self.connections.get_mut(self.active?)
    }

    /// The open connection whose connect job this is.
    pub fn by_job(&mut self, job: JobId) -> Option<&mut OpenConnection> {
        self.connections
            .iter_mut()
            .find(|c| matches!(c.state, State::Connecting { job: j, .. } if j == job))
    }

    /// Closes a connection tab with its object tabs; the neighbour on the
    /// right (or left) becomes active.
    pub fn close_connection(&mut self, i: usize) -> Closed {
        if i >= self.connections.len() {
            return Closed::default();
        }
        let c = self.connections.remove(i);
        self.active = after_remove(self.active, i, self.connections.len());
        Closed {
            sessions: c.tabs.iter().filter_map(|t| t.session).collect(),
            connection: c.handle(),
        }
    }

    /// ⌘[ / ⌘]: the active table or view tab shows its rows or its
    /// structure. False when the active tab is neither.
    pub fn set_structure(&mut self, on: bool) -> bool {
        let Some(c) = self.current_mut() else {
            return false;
        };
        match c.current_tab_mut() {
            Some(t) if matches!(t.kind, ObjectKind::Table | ObjectKind::View) => {
                t.structure = on;
                true
            }
            _ => false,
        }
    }

    /// Opens an object tab on the current connection, or selects the one
    /// already showing that object.
    pub fn open_tab(&mut self, tab: ObjectTab) {
        let Some(c) = self.current_mut() else { return };
        let same = |t: &ObjectTab| t.is(tab.kind, tab.schema.as_deref(), &tab.name);
        let i = match c.tabs.iter().position(same) {
            Some(i) => {
                c.tabs[i].structure = tab.structure;
                i
            }
            None => {
                c.tabs.push(tab);
                c.tabs.len() - 1
            }
        };
        c.active_tab = Some(i);
    }

    /// ⌘K to `database` on connection `i`. Its table and view tabs close
    /// (they browse the database they were opened in); SQL tabs stay, their
    /// text kept. `reconnect` (a server that reads one database per
    /// connection, Postgres): the connection is to connect again, and SQL
    /// tabs open a session on the new database when next run. Otherwise
    /// (MySQL) SQL tabs keep their sessions, which the caller moves to the
    /// new database (`Job::UseDatabase`). Returns what
    /// to close in the service; the caller connects again.
    pub fn retarget(&mut self, i: usize, database: &str, reconnect: bool) -> Closed {
        let Some(c) = self.connections.get_mut(i) else {
            return Closed::default();
        };
        let mut sessions = Vec::new();
        c.tabs.retain_mut(|t| {
            let keep = t.kind == ObjectKind::Sql;
            if reconnect || !keep {
                sessions.extend(t.session.take());
            }
            keep
        });
        let connection = match c.state {
            State::Connecting { handle, .. } | State::Connected { handle, .. } if reconnect => {
                Some(handle)
            }
            _ => None,
        };
        c.active_tab = (!c.tabs.is_empty()).then_some(0);
        let databases = std::mem::take(&mut c.catalog.databases);
        c.catalog = Catalog {
            database: Some(database.to_string()),
            ..Catalog::default()
        };
        if reconnect {
            c.cfg.database = Some(database.to_string());
        } else {
            c.catalog.databases = databases;
        }
        Closed {
            sessions,
            connection,
        }
    }

    /// A saved change to connection `i`'s profile: `cfg` replaces it, and
    /// the connection is to connect again with it (its sessions took the
    /// old one). Its table and view tabs close; SQL tabs stay, their text
    /// kept, on no session until they run again. Returns what to close in
    /// the service; the caller connects again.
    pub fn reconfigure(&mut self, i: usize, cfg: ConnectionConfig) -> Closed {
        let Some(c) = self.connections.get_mut(i) else {
            return Closed::default();
        };
        let mut sessions = Vec::new();
        c.tabs.retain_mut(|t| {
            sessions.extend(t.session.take());
            t.kind == ObjectKind::Sql
        });
        let connection = match c.state {
            State::Connecting { handle, .. } | State::Connected { handle, .. } => Some(handle),
            State::Failed(_) => None,
        };
        c.active_tab = (!c.tabs.is_empty()).then_some(0);
        c.catalog = Catalog::default();
        c.cfg = cfg;
        Closed {
            sessions,
            connection,
        }
    }

    /// The database ⌘K switched connection `i` to, where its sessions
    /// stay open and must be told (`Job::UseDatabase`): an engine that
    /// reads every database from one connection (MySQL). `None` while the
    /// sessions are on the profile's own database.
    pub fn switched_database(&self, i: usize) -> Option<&str> {
        let c = self.connections.get(i)?;
        let db = c.catalog.database.as_deref()?;
        (!c.cfg.engine.info().one_database_per_connection && c.cfg.database.as_deref() != Some(db))
            .then_some(db)
    }

    /// Open in New Tab: always a new tab, even for an open object.
    pub fn open_new_tab(&mut self, tab: ObjectTab) {
        let Some(c) = self.current_mut() else { return };
        c.tabs.push(tab);
        c.active_tab = Some(c.tabs.len() - 1);
    }

    /// ⌘W: the current object tab, or with none, the connection.
    pub fn close_current(&mut self) -> Closed {
        let Some(a) = self.active else {
            return Closed::default();
        };
        let Some(c) = self.connections.get_mut(a) else {
            return Closed::default();
        };
        let Some(t) = c.active_tab.filter(|&t| t < c.tabs.len()) else {
            return self.close_connection(a);
        };
        let tab = c.tabs.remove(t);
        c.active_tab = after_remove(c.active_tab, t, c.tabs.len());
        Closed {
            sessions: tab.session.into_iter().collect(),
            connection: None,
        }
    }

    /// Closes the object tab on `session`, wherever it is.
    pub fn close_tab_on(&mut self, session: SessionId) -> Closed {
        for c in &mut self.connections {
            if let Some(t) = c.tabs.iter().position(|t| t.session == Some(session)) {
                c.tabs.remove(t);
                c.active_tab = after_remove(c.active_tab, t, c.tabs.len());
                return Closed {
                    sessions: vec![session],
                    connection: None,
                };
            }
        }
        Closed::default()
    }

    /// ⌃Tab (`1`) and ⌃⇧Tab (`-1`): the next or previous object tab, wrapping.
    pub fn step_tab(&mut self, by: isize) {
        let Some(c) = self.current_mut() else { return };
        let (Some(t), n) = (c.active_tab, c.tabs.len() as isize) else {
            return;
        };
        c.active_tab = Some((t as isize + by).rem_euclid(n) as usize);
    }
}

/// "Running", then "Running 3 s" after the first second.
pub fn running(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        0 => "Running".into(),
        s => format!("Running {s} s"),
    }
}

/// "41 ms" under a second, then "2.4 s".
pub fn took(d: Duration) -> String {
    if d < Duration::from_secs(1) {
        format!("{} ms", d.as_millis())
    } else {
        format!("{:.1} s", d.as_secs_f64())
    }
}

/// One query log row as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub seq: u64,
    /// Local, "14:03:21".
    pub time: String,
    pub connection: String,
    /// The statement as sent: what Copy copies.
    pub statement: String,
    /// On one line: runs of whitespace as one space.
    pub line: String,
    /// Sent by the app, not typed by the user.
    pub internal: bool,
    /// "2 rows", "1 row affected", "Done", "Cancelled" or the failure's class.
    pub what: String,
    pub failed: bool,
    pub took: String,
}

/// The rows a statement changed, as its line reports them. The drivers
/// report DDL and transaction control as `Some(0)`: for those a 0
/// counted nothing, so the line reads "Done".
/// The first of `all` that isn't a database `engine`'s server keeps for
/// itself; `None` when there are only those (⌘K picks one).
pub fn first_user_database(engine: rt_core::Engine, all: Vec<String>) -> Option<String> {
    let system = engine.info().system_databases;
    all.into_iter().find(|d| !system.contains(&d.as_str()))
}

pub fn counted(kind: rt_sql::classify::StatementKind, affected: Option<u64>) -> Option<u64> {
    let counts = !matches!(
        kind,
        rt_sql::classify::StatementKind::Ddl | rt_sql::classify::StatementKind::Transaction
    );
    affected.filter(|&n| counts || n > 0)
}

/// A statement's outcome as its Messages line and its log row read it:
/// "2 rows", "1 row affected" or "Done" (`returned`: the rows it sent,
/// `with_rows`: whether it sent a result at all). One wording for both
/// (the log once said "3 rows" for an UPDATE … RETURNING that Messages
/// called "3 rows affected").
pub fn outcome_text(
    kind: rt_sql::classify::StatementKind,
    returned: u64,
    affected: Option<u64>,
    with_rows: bool,
) -> String {
    use rt_sql::classify::StatementKind::{Ddl, Transaction};
    match counted(kind, affected) {
        _ if kind.is_read() => rows_text(returned),
        // A schema change's reply (MongoDB's `{ ok: 1 }`) is no count.
        None if matches!(kind, Ddl | Transaction) => "Done".into(),
        Some(0) | None if with_rows => rows_text(returned),
        Some(n) => format!("{} affected", rows_text(n)),
        None => "Done".into(),
    }
}

/// `e` as a query log row, its time in `tz`; `kind` its statement's, which
/// decides "Done" as on a Messages line.
pub fn log_line(
    e: &rt_service::LogEntry,
    kind: rt_sql::classify::StatementKind,
    connection: &str,
    tz: &jiff::tz::TimeZone,
) -> LogLine {
    let time = jiff::Timestamp::try_from(e.started)
        .map(|t| {
            t.to_zoned_datetime(tz.clone())
                .strftime("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_default();
    let (what, failed) = match &e.error {
        Some(DbError::Cancelled) => ("Cancelled".to_string(), false),
        Some(err) => (
            crate::model::connections::connect_result::statement_failed(err).0,
            true,
        ),
        None => (outcome_text(kind, e.rows, e.affected, e.rows > 0), false),
    };
    LogLine {
        seq: e.seq,
        time,
        connection: connection.to_string(),
        statement: e.sql.clone(),
        line: e.sql.split_whitespace().collect::<Vec<_>>().join(" "),
        internal: e.internal,
        what,
        failed,
        took: took(e.duration),
    }
}

/// A plan's rows as text: one text column (Postgres, MySQL's TREE and JSON) gives its
/// lines; SQLite's `id, parent, notused, detail` gives each step's detail,
/// indented two spaces per level; anything else, each row's cells by two
/// spaces.
pub fn plan_text(columns: &[String], rows: &[Vec<rt_core::Value>]) -> String {
    let text = |v: &rt_core::Value| v.grid_text().map(|t| t.into_owned()).unwrap_or_default();
    let shape: Vec<&str> = columns.iter().map(String::as_str).collect();
    if shape == ["id", "parent", "notused", "detail"] {
        let mut depth: HashMap<String, usize> = HashMap::new();
        let mut lines = Vec::new();
        for r in rows {
            let [id, parent, _, detail] = r.as_slice() else {
                continue;
            };
            let d = depth.get(&text(parent)).map_or(0, |d| d + 1);
            depth.insert(text(id), d);
            lines.push(format!("{}{}", "  ".repeat(d), text(detail)));
        }
        return lines.join("\n");
    }
    rows.iter()
        .map(|r| r.iter().map(text).collect::<Vec<_>>().join("  "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The active index once item `removed` has gone from a list now `len`
/// long: the same item where it is still there, its right-hand neighbour
/// (or the last) where it was the one removed, none once the list is empty.
fn after_remove(active: Option<usize>, removed: usize, len: usize) -> Option<usize> {
    match active? {
        _ if len == 0 => None,
        a if a > removed => Some(a - 1),
        a => Some(a.min(len - 1)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    /// The clock stops while a sheet waits and carries over a pause.
    #[test]
    fn a_phase_times_only_the_run() {
        use super::Phase;
        let since = std::time::Instant::now()
            .checked_sub(Duration::from_secs(5))
            .unwrap();
        assert_eq!(Phase::Asking.elapsed(), Duration::ZERO);
        assert!(Phase::Running { since }.elapsed() >= Duration::from_secs(5));
        assert!(Phase::Paused { since, rows: 1_000 }.elapsed() >= Duration::from_secs(5));
    }

    #[test]
    fn log_lines_read_as_designed() {
        use rt_service::{ConnectionHandle, JobId, LogEntry};
        let at = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(13 * 3600 + 3 * 60 + 21);
        let entry = |sql: &str, rows, affected, error| LogEntry {
            seq: 7,
            connection: ConnectionHandle(1),
            job: JobId(1),
            sql: sql.to_string(),
            internal: false,
            started: at,
            duration: Duration::from_millis(3),
            rows,
            affected,
            error,
        };
        let utc = jiff::tz::TimeZone::UTC;
        let l = super::log_line(
            &entry("SELECT  id\n  FROM t", 2, Some(2), None),
            rt_sql::classify::StatementKind::Read,
            "local",
            &utc,
        );
        assert_eq!(
            (
                l.time.as_str(),
                l.line.as_str(),
                l.what.as_str(),
                l.failed,
                l.took.as_str()
            ),
            ("13:03:21", "SELECT id FROM t", "2 rows", false, "3 ms")
        );
        assert_eq!(l.statement, "SELECT  id\n  FROM t", "copied as sent");
        use rt_sql::classify::StatementKind::{Ddl, Read, Transaction, Write};
        let what = |kind, rows, affected, error| {
            super::log_line(&entry("x", rows, affected, error), kind, "c", &utc).what
        };
        assert_eq!(what(Write, 0, Some(1), None), "1 row affected");
        // As on a Messages line: an UPDATE that matched nothing
        // says so; DDL and BEGIN, reported as 0, read "Done"; a read its rows.
        assert_eq!(what(Write, 0, Some(0), None), "0 rows affected");
        // An UPDATE … RETURNING reads as Messages reads it.
        assert_eq!(what(Write, 3, Some(3), None), "3 rows affected");
        assert_eq!(what(Ddl, 0, Some(0), None), "Done");
        assert_eq!(what(Transaction, 0, Some(0), None), "Done");
        assert_eq!(what(Read, 0, None, None), "0 rows");
        assert_eq!(what(Write, 0, None, None), "Done");
        assert_eq!(what(Write, 0, None, Some(DbError::Cancelled)), "Cancelled");
        let failed = super::log_line(
            &entry(
                "x",
                0,
                None,
                Some(DbError::Syntax {
                    message: "m".into(),
                    code: None,
                    position: None,
                }),
            ),
            Write,
            "c",
            &utc,
        );
        assert_eq!(
            (failed.what.as_str(), failed.failed),
            ("Syntax error.", true)
        );
        // Local time follows the zone given.
        let tokyo = jiff::tz::TimeZone::get("Asia/Tokyo").unwrap();
        assert_eq!(
            super::log_line(&entry("x", 0, None, None), Write, "c", &tokyo).time,
            "22:03:21"
        );
    }

    #[test]
    fn plan_text_per_shape() {
        use rt_core::Value;
        let t = |s: &str| Value::Text(s.into());
        let cols = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Postgres: one line per row.
        let pg = super::plan_text(
            &cols(&["QUERY PLAN"]),
            &[
                vec![t("Seq Scan on t  (cost=0.00..1.01 rows=1 width=4)")],
                vec![t("  Filter: (id = 1)")],
            ],
        );
        assert_eq!(
            pg,
            "Seq Scan on t  (cost=0.00..1.01 rows=1 width=4)\n  Filter: (id = 1)"
        );
        // MySQL TREE: one value holding the lines.
        let my = super::plan_text(
            &cols(&["EXPLAIN"]),
            &[vec![t("-> Filter\n    -> Table scan")]],
        );
        assert_eq!(my, "-> Filter\n    -> Table scan");
        // SQLite: indented by the parent chain.
        let lite = super::plan_text(
            &cols(&["id", "parent", "notused", "detail"]),
            &[
                vec![t("2"), t("0"), t("0"), t("SCAN t")],
                vec![t("5"), t("2"), t("0"), t("CORRELATED SCALAR SUBQUERY 1")],
                vec![t("9"), t("5"), t("0"), t("SEARCH u USING INDEX i (a=?)")],
                vec![t("12"), t("0"), t("0"), t("USE TEMP B-TREE FOR ORDER BY")],
            ],
        );
        assert_eq!(
            lite,
            "SCAN t\n  CORRELATED SCALAR SUBQUERY 1\n    SEARCH u USING INDEX i (a=?)\nUSE TEMP B-TREE FOR ORDER BY"
        );
        // Anything else: cells by two spaces; NULL as nothing.
        let other = super::plan_text(&cols(&["a", "b"]), &[vec![t("1"), Value::Null]]);
        assert_eq!(other, "1  ");
    }

    #[test]
    fn grouped_digits() {
        for (n, want) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (10_000, "10,000"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(crate::model::text::thousands(n), want);
        }
    }

    use rt_core::{Endpoint, Engine, EnvTag, SafeMode, SecretRef, TlsConfig};

    use super::*;

    fn cfg(name: &str) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: name.into(),
            group: None,
            engine: Engine::Sqlite,
            env: EnvTag::Local,
            safe_mode: SafeMode::Off,
            endpoint: Endpoint::File("/tmp/x.sqlite".into()),
            user: None,
            database: None,
            secret: SecretRef::None,
            tls: TlsConfig::default(),
            ssh: None,
            startup_sql: None,
            keep_audit_values: false,
            deny_file_access: false,
            mongo: Default::default(),
        }
    }

    fn connecting(n: u64) -> impl FnOnce() -> State {
        move || State::Connecting {
            handle: ConnectionHandle(n),
            job: JobId(n),
        }
    }

    fn tab(name: &str, session: u64) -> ObjectTab {
        ObjectTab {
            session: Some(SessionId(session)),
            ..ObjectTab::new(ObjectKind::Table, None, name)
        }
    }

    #[test]
    fn connection_tabs_open_once_and_close_to_a_neighbour() {
        let mut w = Workspace::default();
        let (a, b, c) = (cfg("a"), cfg("b"), cfg("c"));
        assert!(w.open(a.clone(), connecting(1)));
        assert!(w.open(b.clone(), connecting(2)));
        assert!(w.open(c.clone(), connecting(3)));
        assert!(!w.open(a.clone(), connecting(9)), "brought forward");
        assert_eq!((w.connections.len(), w.active), (3, Some(0)));
        assert!(w.by_job(JobId(2)).is_some_and(|o| o.cfg.id == b.id));

        w.active = Some(1);
        w.open_tab(tab("t", 7));
        let closed = w.close_connection(1);
        assert_eq!(
            closed,
            Closed {
                sessions: vec![SessionId(7)],
                connection: Some(ConnectionHandle(2)),
            }
        );
        assert_eq!(
            w.current().map(|o| o.cfg.id),
            Some(c.id),
            "the right neighbour"
        );
        w.close_connection(1);
        assert_eq!(
            w.current().map(|o| o.cfg.id),
            Some(a.id),
            "then the left one"
        );
        w.close_connection(0);
        assert_eq!(w.active, None);
        assert_eq!(w.close_current(), Closed::default());
    }

    /// Edit connection, then Connect or Retry: a failed connection tries the
    /// profile as edited; a live one keeps the one it connected with.
    #[test]
    fn the_listed_database_is_shown_then_profile_then_engine_then_first_user() {
        let mut w = Workspace::default();
        let pg = ConnectionConfig {
            engine: Engine::Postgres,
            endpoint: Endpoint::Tcp {
                host: "h".into(),
                port: 5432,
            },
            ..cfg("pg")
        };
        w.open(pg, connecting(1));
        let c = &mut w.connections[0];
        assert_eq!(c.listed_database(), None);
        let all = ["template0", "template1", "app", "b"]
            .map(String::from)
            .to_vec();
        let pg = Engine::Postgres;
        assert_eq!(first_user_database(pg, all), Some("app".into()));
        assert_eq!(first_user_database(pg, vec!["template1".into()]), None);
        c.cfg.database = Some("profile".into());
        assert_eq!(c.listed_database(), Some("profile".into()));
        c.catalog.database = Some("shown".into());
        assert_eq!(c.listed_database(), Some("shown".into()));
        w.open(cfg("lite"), connecting(2));
        assert_eq!(w.connections[1].listed_database(), Some("main".into()));
    }

    #[test]
    fn a_failed_connection_takes_the_edited_profile() {
        let mut w = Workspace::default();
        let a = cfg("a");
        w.open(a.clone(), || State::Failed(DbError::Cancelled));
        let edited = ConnectionConfig {
            secret: SecretRef::AskEveryTime,
            ..a.clone()
        };
        assert!(!w.open(edited.clone(), connecting(9)));
        assert_eq!(w.connections[0].cfg, edited);

        let b = cfg("b");
        w.open(b.clone(), connecting(2));
        let renamed = ConnectionConfig {
            name: "b2".into(),
            ..b.clone()
        };
        w.open(renamed, connecting(9));
        assert_eq!(w.connections[1].cfg, b, "a live connection keeps its own");
    }

    /// A tab's × closed it and then the tab's own click named its index:
    /// a stale index reads as no tab and ⌘W on it closes the connection's
    /// tabs no further than they are.
    #[test]
    fn a_stale_tab_index_is_no_tab() {
        let mut w = Workspace::default();
        w.open(cfg("a"), connecting(1));
        w.open_tab(tab("x", 1));
        w.current_mut().unwrap().active_tab = Some(5);
        assert!(w.current().unwrap().current_tab().is_none());
        let closed = w.close_current();
        assert!(
            closed.connection.is_some(),
            "no tab: ⌘W closes the connection"
        );
        w.active = Some(3);
        assert!(w.close_current().connection.is_none());
    }

    #[test]
    fn object_tabs_cycle_and_close() {
        let mut w = Workspace::default();
        w.open(cfg("a"), connecting(1));
        w.open_tab(tab("x", 1));
        w.open_tab(tab("y", 2));
        w.open_tab(tab("z", 3));
        w.open_tab(tab("x", 99));
        w.open_new_tab(tab("x", 4));
        assert_eq!(w.current().unwrap().tabs.len(), 4, "Open in New Tab");
        assert_eq!(w.current().unwrap().active_tab, Some(3));
        w.close_current();
        w.current_mut().unwrap().active_tab = Some(0);
        let names = |w: &Workspace| {
            w.current()
                .unwrap()
                .tabs
                .iter()
                .map(|t| t.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&w),
            ["x", "y", "z"],
            "an open object is selected, not opened twice"
        );
        assert_eq!(w.current().unwrap().active_tab, Some(0));
        w.step_tab(-1);
        assert_eq!(w.current().unwrap().active_tab, Some(2), "wraps backwards");
        w.step_tab(1);
        assert_eq!(w.current().unwrap().active_tab, Some(0), "wraps forwards");
        w.step_tab(1);
        assert_eq!(
            w.close_current(),
            Closed {
                sessions: vec![SessionId(2)],
                connection: None,
            }
        );
        assert_eq!(names(&w), ["x", "z"]);
        assert_eq!(
            w.current().unwrap().active_tab,
            Some(1),
            "the next tab moves in"
        );
        w.close_current();
        w.close_current();
        assert_eq!(w.current().unwrap().active_tab, None);
        // With no object tab, ⌘W closes the connection.
        assert_eq!(w.close_current().connection, Some(ConnectionHandle(1)));
        assert!(w.connections.is_empty());
    }

    #[test]
    fn catalog_keeps_selection_and_schema_on_reload() {
        let o = |schema: &str, name: &str| DbObject {
            schema: Some(schema.into()),
            name: name.into(),
            kind: rt_core::ObjectKind::Table,
            table: None,
            estimated_rows: None,
        };
        let mut c = Catalog::default();
        c.set_objects(
            vec![
                o("audit", "log"),
                o("public", "orders"),
                o("public", "users"),
            ],
            Some("public"),
        );
        assert_eq!(c.schema.as_deref(), Some("public"));
        assert_eq!(c.rows.len(), 3, "a label and the two public tables");
        c.selected = Some(2);
        c.schema = Some("audit".into());
        c.set_objects(
            vec![o("public", "users"), o("audit", "log")],
            Some("public"),
        );
        assert_eq!(c.schema.as_deref(), Some("audit"), "a chosen schema stays");
        assert_eq!(c.selected, Some(0), "users, found again by name");
        c.filter = "zz".into();
        c.refilter();
        assert!(c.rows.is_empty());
    }

    /// The completion index lists the tables, views, schemas and
    /// functions, with the columns read so far; it follows the schema
    /// shown, and a reload reads columns again.
    #[test]
    fn completion_index_follows_columns_schema_and_reloads() {
        let o = |schema: &str, name: &str, kind| DbObject {
            schema: Some(schema.into()),
            name: name.into(),
            kind,
            table: None,
            estimated_rows: None,
        };
        use rt_core::ObjectKind::{Function, Table, Trigger, View};
        let mut c = Catalog::default();
        c.set_objects(
            vec![
                o("public", "users", Table),
                o("public", "active", View),
                o("audit", "log", Table),
                o("public", "touch", Function),
                o("public", "users_audit", Trigger),
            ],
            Some("public"),
        );
        let index = c.completion_index();
        assert_eq!(index.schemas, ["audit", "public"]);
        assert_eq!(index.default_schema.as_deref(), Some("public"));
        let tables: Vec<(&str, bool)> = index
            .tables
            .iter()
            .map(|t| (t.name.as_str(), t.view))
            .collect();
        assert_eq!(tables, [("users", false), ("active", true), ("log", false)]);
        assert!(index.tables.iter().all(|t| t.columns.is_none()));
        assert_eq!(index.functions, ["touch"]);

        let users = TableRef {
            database: None,
            schema: Some("public".into()),
            name: "users".into(),
        };
        c.set_columns(&users, vec!["id".into(), "name".into()]);
        let index = c.completion_index();
        assert_eq!(
            index.tables[0].columns.as_deref(),
            Some(&["id".to_string(), "name".to_string()][..])
        );
        assert_eq!(index.tables[2].columns, None, "audit.log not read");

        c.schema = Some("audit".into());
        assert_eq!(
            c.completion_index().default_schema.as_deref(),
            Some("audit")
        );

        c.set_objects(vec![o("public", "users", Table)], Some("public"));
        assert_eq!(c.completion_index().tables[0].columns, None, "read again");
    }

    #[test]
    fn dropping_a_table_keeps_the_active_tab() {
        let mut c = Workspace::default();
        c.open(cfg("a"), connecting(1));
        let c = c.current_mut().unwrap();
        for (schema, name) in [("public", "orders"), ("public", "x"), ("sales", "orders")] {
            c.tabs
                .push(ObjectTab::new(ObjectKind::Table, Some(schema.into()), name));
        }
        c.active_tab = Some(2);
        c.close_object_tabs(Some("public"), "x");
        assert_eq!(c.active_tab, Some(1));
        assert_eq!(
            c.tabs[1].schema.as_deref(),
            Some("sales"),
            "still sales.orders"
        );
        assert_eq!(after_remove(Some(0), 0, 0), None);
        assert_eq!(after_remove(Some(2), 2, 2), Some(1));
        assert_eq!(after_remove(None, 0, 3), None);
    }

    #[test]
    fn retarget_closes_object_tabs_and_connection() {
        let mut w = Workspace::default();
        w.open(cfg("a"), connecting(7));
        w.open_tab(tab("x", 1));
        w.open_tab(ObjectTab {
            session: None,
            ..tab("y", 0)
        });
        w.open_tab(ObjectTab {
            session: Some(SessionId(4)),
            ..ObjectTab::new(ObjectKind::Sql, None, "Query 1")
        });
        w.current_mut().unwrap().catalog.filter = "ord".into();
        let closed = w.retarget(0, "fleet_archive", true);
        assert_eq!(
            closed,
            Closed {
                sessions: vec![SessionId(1), SessionId(4)],
                connection: Some(ConnectionHandle(7)),
            }
        );
        let c = w.current().unwrap();
        // The SQL tab stays (its text is the user's), on no session yet.
        assert_eq!(c.tabs.len(), 1);
        assert_eq!(c.tabs[0].name, "Query 1");
        assert_eq!(c.tabs[0].session, None);
        assert_eq!(c.active_tab, Some(0));
        assert_eq!(c.cfg.database.as_deref(), Some("fleet_archive"));
        assert_eq!(c.catalog.database.as_deref(), Some("fleet_archive"));
        assert_eq!(c.catalog.filter, "");
    }

    #[test]
    fn reconfigure_takes_the_profile_and_reconnects() {
        let mut w = Workspace::default();
        w.open(cfg("a"), connecting(7));
        w.open_tab(tab("x", 1));
        w.open_tab(ObjectTab {
            session: Some(SessionId(4)),
            ..ObjectTab::new(ObjectKind::Sql, None, "Query 1")
        });
        let mut saved = cfg("a renamed");
        saved.id = w.current().unwrap().cfg.id;
        let closed = w.reconfigure(0, saved.clone());
        assert_eq!(
            closed,
            Closed {
                sessions: vec![SessionId(1), SessionId(4)],
                connection: Some(ConnectionHandle(7)),
            }
        );
        let c = w.current().unwrap();
        assert_eq!(c.cfg, saved);
        assert_eq!(c.tabs.len(), 1, "the SQL tab stays");
        assert_eq!(c.tabs[0].session, None);
    }

    #[test]
    fn what_a_tab_browses() {
        let mut w = Workspace::default();
        let mut pg = cfg("pg");
        pg.engine = Engine::Postgres;
        w.open(pg, connecting(1));
        let c = w.current_mut().unwrap();
        c.catalog.database = Some("fleet".into());
        c.catalog.set_objects(
            vec![DbObject {
                schema: Some("sales".into()),
                name: "orders".into(),
                kind: rt_core::ObjectKind::Table,
                table: None,
                estimated_rows: Some(48_210),
            }],
            Some("public"),
        );
        w.open_tab(ObjectTab {
            schema: Some("sales".into()),
            ..tab("orders", 1)
        });
        let c = w.current().unwrap();
        let t = c.browsing().unwrap();
        assert_eq!(
            c.table_ref(t),
            TableRef::in_schema("sales", "orders"),
            "no database on Postgres"
        );
        assert_eq!(c.estimate(t), Some(48_210));
        assert!(c.table_key(t).ends_with("/fleet/sales/orders"));

        w.open(cfg("lite"), connecting(2));
        let c = w.current_mut().unwrap();
        c.catalog.database = Some("main".into());
        w.open_tab(tab("t", 2));
        let c = w.current().unwrap();
        let t = c.browsing().unwrap();
        assert_eq!(c.table_ref(t).database.as_deref(), Some("main"));
        assert_eq!(c.estimate(t), None);
        w.open_tab(ObjectTab {
            kind: ObjectKind::Function,
            ..tab("f", 3)
        });
        assert!(
            w.current().unwrap().browsing().is_none(),
            "a function has no rows"
        );
        w.open_tab(ObjectTab {
            structure: true,
            ..tab("t", 2)
        });
        assert!(
            w.current().unwrap().browsing().is_none(),
            "Structure shows no rows"
        );
    }

    #[test]
    fn title_block_text() {
        assert_eq!(running(Duration::from_millis(900)), "Running");
        assert_eq!(running(Duration::from_millis(3_400)), "Running 3 s");
        assert_eq!(took(Duration::from_millis(41)), "41 ms");
        assert_eq!(took(Duration::from_millis(2_440)), "2.4 s");
    }

    #[test]
    fn a_session_is_saved_and_its_tabs_come_back_in_order() {
        use crate::storage::store::{SavedConnection, SavedTab};
        let mut w = Workspace::default();
        let mut pg = cfg("pg");
        pg.engine = Engine::Postgres;
        w.open(pg.clone(), connecting(1));
        w.open(cfg("lite"), connecting(2));
        {
            let c = &mut w.connections[0];
            c.catalog.database = Some("fleet_archive".into());
            c.tabs = vec![
                ObjectTab::new(ObjectKind::Table, Some("public".into()), "orders"),
                ObjectTab::new(ObjectKind::Sql, None, "SQL Query 1"),
                ObjectTab {
                    structure: true,
                    ..ObjectTab::new(ObjectKind::View, Some("public".into()), "late")
                },
            ];
            c.active_tab = Some(2);
        }
        w.connections[1].catalog.database = Some("main".into());
        w.active = Some(0);
        let s = w.session(&HashMap::new());
        assert_eq!(s.current, Some(0));
        let saved = s.open[0].clone();
        assert_eq!(saved.database.as_deref(), Some("fleet_archive"));
        assert_eq!(saved.active, Some(2));
        assert_eq!(
            s.open[1].database, None,
            "SQLite's only database isn't kept"
        );

        // Waiting to connect: kept as saved, whatever the tabs show now.
        let mut waiting = HashMap::new();
        let later = SavedConnection {
            id: w.connections[1].cfg.id,
            database: None,
            tabs: vec![SavedTab {
                kind: ObjectKind::Table,
                schema: None,
                name: "kb".into(),
                structure: false,
            }],
            active: Some(0),
        };
        waiting.insert(later.id, later.clone());
        assert_eq!(w.session(&waiting).open[1], later);

        // Back: SQL tabs restored first (with their text) are put in place;
        // a SQL tab whose text is gone is left out; an unlisted one stays.
        let mut c = w.connections[0].clone();
        c.tabs = vec![
            ObjectTab::new(ObjectKind::Sql, None, "Scratch"),
            ObjectTab::new(ObjectKind::Sql, None, "SQL Query 1"),
        ];
        c.active_tab = None;
        let mut gone = saved.clone();
        gone.tabs.insert(
            0,
            SavedTab {
                kind: ObjectKind::Sql,
                schema: None,
                name: "Deleted".into(),
                structure: false,
            },
        );
        gone.active = Some(3);
        c.restore_tabs(&gone);
        let names: Vec<_> = c
            .tabs
            .iter()
            .map(|t| (t.name.as_str(), t.structure))
            .collect();
        assert_eq!(
            names,
            [
                ("orders", false),
                ("SQL Query 1", false),
                ("late", true),
                ("Scratch", false)
            ]
        );
        assert_eq!(c.active_tab, Some(2), "the view, as it was");
        let mut none = saved;
        none.active = None;
        c.tabs.clear();
        c.restore_tabs(&none);
        assert_eq!(c.active_tab, Some(0));
    }
}
