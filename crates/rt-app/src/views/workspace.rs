//! The main window: connection tabs in the title bar,
//! the toolbar, object tabs, the body and the title block. The sidebar
//! and a table's pages fill the body.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::input::{InputEvent, MoveDown, MoveUp};
use gpui_kit::component::input::{
    EditorState, Input, InputState, RangeDecoration, RangeDecorationCollection,
    RangeDecorationStyle, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::table::TableState;
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::{
    CatalogData, CatalogRequest, ColumnType, ConnectionConfig, ConnectionId, DbError, DbObject,
    RowKey, TableKind, Value,
};
use rt_service::{Destroy, EventKind, Job};

use crate::backend::{
    Backend, Fetched, catalog, fetch, fetch_events, fetch_with, table_schema, until_done,
};
use crate::components::confirm_dialog::{Choice, ConfirmDialog};
use crate::components::data_grid::{self, DataGrid, GridData, OnLayout};
use crate::components::filter_bar::{self, Applied, FilterBar};
use crate::components::{
    ButtonKind, button, button_off, drafting_grid, empty_state, env_plate, error_banner, form,
    group_label, note, skeleton_bars,
};
use crate::components::{popup, sql_editor};
use crate::components::{revision_table, row_detail};
use crate::model::connections::connect_result;
use crate::model::connections::connection_list::{env_label, safe_mode_label, where_line};
use crate::model::grid::GridColumn;
use crate::model::grid::cell_view;
use crate::model::grid::pager::{Count, Pager};
use crate::model::text::rows_text;
use crate::model::workspace::picker::{self, Pick, Picker};
use crate::model::workspace::sidebar::Row;
use crate::model::workspace::{
    self, Activity, Loaded, LogLine, ObjectKind, ObjectTab, Phase, State, Workspace,
};
use crate::shell::actions::*;
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, elevation, metrics, radius, shadow, type_scale};
use crate::storage::history::History;
use rt_sql::browse::SortKey;

mod body;
mod cells;
mod chrome;
mod closing;
mod definition;
mod destroy;
mod export;
mod filters;
mod import;
mod jobs;
mod log;
mod overview;
mod paging;
mod persist;
mod picker_view;
mod plan;
mod references;
mod results;
mod review;
mod sheets;
mod sidebar;
mod sql;
mod structure;
mod table;
mod users;

use export::{csv_option_rows, export_cell, sheet_row};
use plan::PlanView;
use sql::Mode;
use table::{applied, bottom_bar, over_grid, sorted_text, view_toggle, watch};

/// What the window asks its owner to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceEvent {
    /// Edit connection, after a failed connect.
    Edit(ConnectionId),
}

pub struct WorkspaceWindow {
    ws: Workspace,
    home: Option<PathBuf>,
    focus: FocusHandle,
    _ticker: Option<Task<()>>,
    /// A SQL tab's run pauses after this many rows.
    /// The last SQL tab run's id.
    next_run: u64,
    filter: Entity<InputState>,
    sidebar_focus: FocusHandle,
    /// The Explain tab's tree (↑ and ↓ move its selection).
    plan_focus: FocusHandle,
    list: UniformListScrollHandle,
    _filter_events: Subscription,
    /// The one sheet up.
    sheet: Option<Sheet>,
    /// Sheets jobs raised while another was up, in the order they came.
    queued: VecDeque<Waiting>,
    /// Editor statements not yet in the history: their connection and its
    /// name.
    /// An editor job's connection, its name, and its statement's kind.
    history_jobs:
        HashMap<rt_service::JobId, (ConnectionId, String, rt_sql::classify::StatementKind)>,
    /// The last query log entry the history has seen.
    history_seq: u64,
    /// Table tabs' rows, by `OpenConnection::table_key`.
    tables: HashMap<String, TableView>,
    /// A followed foreign key's row, by the referenced table's tab key:
    /// its filter (column, value), applied once that tab knows its columns.
    follows: HashMap<String, Vec<(String, String)>>,
    /// Row detail's "Referenced by" counts, for the row they were read for.
    referenced: Option<references::Referenced>,
    /// The row detail panel is open; it stays across tabs.
    detail: bool,
    /// The sheet's choices, kept until the app quits.
    export_draft: crate::model::transfer::export::Draft,
    /// Exports running or ended, for the title block's EXPORT cell.
    exports: crate::model::transfer::export::Exports,
    /// The folder the last export was saved in.
    export_dir: Option<PathBuf>,
    /// Its options, kept until the app quits.
    import_draft: crate::model::transfer::import::Draft,
    /// Tab sessions with a transaction open (`EventKind::TxState`).
    open_tx: HashSet<rt_service::SessionId>,
    /// The revision sent to the service and not yet ended.
    issuing: Option<Issuing>,
    /// The review sheet's "Only if rows are unchanged since loaded".
    only_if_unchanged: bool,
    /// Revisions sent, so one sent again (the checkbox) ignores how the
    /// old job ends.
    sent: u64,
    /// Revisions issued per connection since it was opened; the pending
    /// one is the next.
    issued: HashMap<ConnectionId, u32>,
    /// SQL tabs' editors, by `sql_key`.
    editors: HashMap<String, SqlTab>,
    /// Saved text of SQL tabs not shown yet, by `sql_key`.
    sql_text: HashMap<String, String>,
    /// Connections whose saved SQL tabs are back: only theirs are saved.
    sql_restored: HashSet<ConnectionId>,
    _sql_save: Option<Task<()>>,
    /// Saved connection tabs reopened, waiting to connect before their
    /// tabs come back.
    waiting: HashMap<ConnectionId, crate::storage::store::SavedConnection>,
    /// The session last written to `state.json`, and the write to come.
    session: Option<crate::storage::store::Session>,
    _session_save: Option<Task<()>>,
    /// The window's place and size, as the session keeps them.
    bounds: Option<[f32; 4]>,
    /// The pane sizes the user dragged.
    panes: crate::shell::panes::Panes,
    _quit: Subscription,
    _bounds: Subscription,
    _changed: Subscription,
    /// Focus of editors and grids just closed: if one still has it at the
    /// next render, the workspace takes it (actions sent from a focus that
    /// is no longer drawn reach nothing).
    closed_focus: Vec<FocusHandle>,
    /// Where the focus was when the first sheet opened: it goes back
    /// there when the last closes.
    sheet_return: Option<FocusHandle>,
    /// The revision panel's lines in view, and what they were laid out
    /// for: the lines, the line being edited, the failed lines.
    revision_list: ListState,
    revision_shown: Option<RevisionShown>,
    /// ⌘⇧L's panel, while shown.
    log: Option<LogPanel>,
    renaming: Option<Renaming>,
    /// Table tabs' structure, by `OpenConnection::table_key`.
    _settings: Subscription,
    structures: HashMap<String, StructureView>,
    /// Overview tabs, by connection and database.
    overviews: HashMap<(ConnectionId, String), overview::OverviewView>,
    /// Each connection's Users & roles tab, by connection and database.
    users: HashMap<(ConnectionId, String), users::UsersView>,
    /// A definition read, waiting for the window to show it highlighted.
    pending_text: Option<rt_core::ObjectRef>,
    /// Function tabs' definitions, by connection and function.
    functions: HashMap<(ConnectionId, rt_core::ObjectRef), definition::FunctionText>,
}

type Grid = Entity<TableState<DataGrid>>;

/// A table tab's Structure view.
#[derive(Default)]
struct StructureView {
    /// Each section's label, row count and grid (none when empty).
    sections: Vec<(&'static str, usize, Option<Grid>)>,
    columns: usize,
    /// `None` while it loads.
    ddl: Option<Result<String, DbError>>,
    loading: bool,
    failed: Option<DbError>,
    /// Under the sections: what about the user's access couldn't be read.
    note: Option<String>,
}

/// The cell viewer's contents, read when it opens.
/// The SQL preview sheet: a job the
/// safety gate holds until the user answers.
struct Confirming {
    job: rt_service::JobId,
    statements: Vec<String>,
    focus: FocusHandle,
    /// The name to type first, and its field (truncate or drop on
    /// production).
    typed: Option<(String, Entity<InputState>)>,
    _typing: Option<Subscription>,
    /// The `muted` line, where the job says more than its statements (an
    /// import's rows). On a review sheet, the warning that the revision
    /// can't be rolled back together: Issue then takes a second click.
    note: Option<String>,
    /// That second click is next.
    armed: bool,
}

/// A truncate or drop that failed.
struct Failure {
    title: String,
    connection: String,
    error: DbError,
    focus: FocusHandle,
    /// Before the error's title: where an import stopped ("Row 9,001: ").
    row: Option<String>,
    /// The last line: what an import left ("Nothing was imported.").
    after: Option<String>,
}

impl Failure {
    fn new(title: String, connection: String, error: DbError, cx: &mut App) -> Failure {
        Failure {
            title,
            connection,
            error,
            focus: cx.focus_handle(),
            row: None,
            after: None,
        }
    }
}

/// What closing waits for.
#[derive(Clone, Copy, PartialEq)]
enum Closing {
    /// The object tab on this session.
    Tab(rt_service::SessionId),
    Connection(ConnectionId),
    Window,
}

/// What the pending lines guard does after Discard.
type Then = Box<dyn FnOnce(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>)>;

/// The pending lines guard:
/// the tables whose lines going on drops, and what going on is.
struct Guard {
    tables: Vec<String>,
    lines: usize,
    then: Option<Then>,
    /// What Cancel puts back (the filter bar's applied filters).
    cancel: Option<Then>,
    focus: FocusHandle,
    /// The Discard sheet (⌥⌘Z) rather than the guard.
    discard: bool,
}

/// Each sheet the window can show; one is up at a time (`sheet`).
macro_rules! sheets {
    ($($variant:ident($ty:ty): $get:ident, $get_mut:ident, $into:ident;)*) => {
        enum Sheet {
            $($variant($ty),)*
        }

        impl Sheet {
            $(
                fn $get(&self) -> Option<&$ty> {
                    match self {
                        Sheet::$variant(s) => Some(s),
                        _ => None,
                    }
                }

                // Made for every sheet; not every sheet changes in place.
                #[allow(dead_code)]
                fn $get_mut(&mut self) -> Option<&mut $ty> {
                    match self {
                        Sheet::$variant(s) => Some(s),
                        _ => None,
                    }
                }

                // `Err` is the sheet handed back to its slot, moved once
                // per close: its size doesn't matter.
                #[allow(clippy::result_large_err)]
                fn $into(self) -> Result<$ty, Sheet> {
                    match self {
                        Sheet::$variant(s) => Ok(s),
                        s => Err(s),
                    }
                }
            )*
        }
    };
}

sheets! {
    Picker(PickerView): picker, picker_mut, into_picker;
    Viewer(CellViewer): viewer, viewer_mut, into_viewer;
    Confirming(Confirming): confirming, confirming_mut, into_confirming;
    Failure(Failure): failure, failure_mut, into_failure;
    Export(ExportSheet): export_sheet, export_sheet_mut, into_export_sheet;
    Import(ImportSheet): import_sheet, import_sheet_mut, into_import_sheet;
    Ending(Ending): ending, ending_mut, into_ending;
    Guard(Guard): guard, guard_mut, into_guard;
}

/// A sheet a job raised while another was up: shown when its turn comes.
enum Waiting {
    /// The safety gate's question, built when shown (its typed-name field
    /// needs the window then).
    Ask {
        job: rt_service::JobId,
        statements: Vec<String>,
        typed: Option<String>,
        note: Option<String>,
    },
    Failure(Failure),
}

/// Takes the sheet up out of `slot` if `into` picks it; else leaves it.
fn take_sheet<T>(slot: &mut Option<Sheet>, into: fn(Sheet) -> Result<T, Sheet>) -> Option<T> {
    match into(slot.take()?) {
        Ok(t) => Some(t),
        Err(s) => {
            *slot = Some(s);
            None
        }
    }
}

type Answer = fn(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>);

/// The full-window layer a sheet sits in: Esc runs `cancel`, ↵ `confirm`.
/// A sheet's own actions are added on; its dialog is the child.
fn sheet_layer(cx: &mut Context<WorkspaceWindow>, cancel: Answer, confirm: Option<Answer>) -> Div {
    let layer = div()
        .absolute()
        .inset_0()
        .on_action(cx.listener(move |this, _: &Cancel, window, cx| cancel(this, window, cx)));
    match confirm {
        Some(confirm) => layer
            .on_action(cx.listener(move |this, _: &Confirm, window, cx| confirm(this, window, cx))),
        None => layer,
    }
}

/// Takes the sheet `into` matches down and gives focus back to the window.
fn close_sheet<T>(
    this: &mut WorkspaceWindow,
    into: fn(Sheet) -> Result<T, Sheet>,
    window: &mut Window,
    cx: &mut Context<WorkspaceWindow>,
) -> Option<T> {
    let taken = take_sheet(&mut this.sheet, into);
    this.focus.focus(window, cx);
    cx.notify();
    taken
}

/// A revision sent to the service: its review sheet's lines, and
/// what goes on once it commits (the guard's Issue revision).
struct Issuing {
    sent: u64,
    job: rt_service::JobId,
    connection: ConnectionId,
    grid: Entity<TableState<DataGrid>>,
    source: Source,
    table: String,
    lines: Vec<crate::model::grid::revision::Line>,
    /// The change set sent: once committed, only it leaves the grid.
    changes: rt_core::ChangeSet,
    then: Option<Then>,
    /// The statement it stopped at, from `CommitStopped`.
    stopped: Option<usize>,
    /// What else it does, for the review sheet's notes.
    effects: Effects,
}

/// A revision's triggers and the rows its deletes reach, each counted.
#[derive(Default)]
struct Effects {
    triggers: Vec<String>,
    reach: Vec<(crate::model::effects::Reach, crate::model::effects::Count)>,
    /// The count reads, cancelled once the sheet no longer needs them.
    jobs: Vec<rt_service::JobId>,
}

/// The pending revision of the table tab shown.
/// What the revision panel's rows were measured for: another value means
/// they are measured again.
type RevisionShown = (
    Rc<Vec<crate::model::grid::revision::Line>>,
    Option<usize>,
    Option<Vec<usize>>,
);

use crate::components::revision_table::Pending;

/// The open-transaction sheet: the tabs whose transaction closing ends.
struct Ending {
    closing: Closing,
    /// Session, tab name, connection name.
    tabs: Vec<(rt_service::SessionId, String, String)>,
    focus: FocusHandle,
}

/// A SQL tab's editor.
struct SqlTab {
    editor: Entity<EditorState>,
    /// The running statement's background.
    running: RangeDecorationCollection,
    /// Its range, while one runs.
    running_range: Option<std::ops::Range<usize>>,
    /// The last run's failure, until the next run.
    failure: Option<StatementFailure>,
    /// The wavy underline on the token the failure points at.
    error_mark: TextDecorationCollection,
    /// The last run's results; `None` before the first run.
    output: Option<RunOutput>,
    /// That run's id: a dropped run's late events are ignored.
    run: u64,
    _events: Subscription,
}

/// The import sheet's body height before it scrolls: its header and
/// footer stay on a 800pt-tall window.
const IMPORT_BODY_MAX: f32 = 520.;

/// The import sheet.
struct ImportSheet {
    table: rt_core::TableRef,
    /// Its table page's key, read again after the import.
    key: String,
    name: String,
    connection: ConnectionId,
    connection_name: String,
    handle: rt_service::ConnectionHandle,
    path: PathBuf,
    size: u64,
    /// The table's columns, once read (or why they couldn't be).
    columns: Option<Result<Vec<rt_core::Column>, String>>,
    /// The file's preview, once read with the options shown.
    read: Option<Result<rt_service::import::Preview, String>>,
    /// Which read `read` waits for.
    reading: u64,
    /// Per column of the table, the file column it takes.
    mapping: Vec<Option<usize>>,
    /// The column whose popup is open.
    open: Option<usize>,
    grid: Option<Entity<TableState<DataGrid>>>,
    focus: FocusHandle,
}

/// The import sheet as it reads (tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportShown {
    pub title: String,
    pub scope: String,
    /// Each column, and what it takes: "Skip", "1 · id", "generated".
    pub lines: Vec<(String, String)>,
    pub summary: Option<String>,
    /// Rows in the preview, once read.
    pub rows: Option<usize>,
    pub misfit: Option<String>,
    /// The line over an empty preview: "The file has no rows."
    pub empty: Option<&'static str>,
    /// "Couldn't read orders.csv: It isn't UTF-8 text (byte 4)."
    pub error: Option<String>,
    pub can_import: bool,
}

/// What an export sheet is opened for.
struct ExportTarget {
    /// The table's name, or "Result 2".
    name: String,
    /// The `muted` line.
    scope: String,
    connection: ConnectionId,
    connection_name: String,
    handle: rt_service::ConnectionHandle,
    source: rt_service::Exported,
    /// What SQL INSERTs go into; `None` for a result that isn't editable.
    table: Option<rt_core::TableRef>,
    /// A document connection's: JSON keeps each document whole; no SQL.
    documents: bool,
}

/// The export sheet.
struct ExportSheet {
    target: ExportTarget,
    /// Rows per INSERT, read when the format is.
    batch: Entity<InputState>,
    focus: FocusHandle,
    /// Typing redraws the sheet (Export… on or off).
    _typing: Subscription,
}

/// Where a SQL tab's run sends its results as they come.
type Stream =
    Box<dyn FnMut(&mut WorkspaceWindow, EventKind, &mut Window, &mut Context<WorkspaceWindow>)>;

/// A SQL tab's results.
#[derive(Default)]
struct RunOutput {
    grids: Vec<ResultGrid>,
    messages: Vec<RunMessage>,
    /// The tab shown: a grid's index, or `None` for Messages.
    shown: Option<usize>,
    took: Duration,
    failed: bool,
    /// The running statement's: what it has streamed, its open grid.
    tally: Tally,
    open_grid: Option<usize>,
    /// ⌘⌥E's run: its results are plans.
    plan: bool,
    /// The statement running and where it is in the editor, as sent.
    statement: Option<(std::ops::Range<usize>, String)>,
}

impl RunOutput {
    /// The result tab shown and its index; `None` when Messages is.
    fn shown_grid(&self) -> Option<(usize, &ResultGrid)> {
        let i = self.shown?;
        Some((i, self.grids.get(i)?))
    }
}

struct ResultGrid {
    grid: Entity<TableState<DataGrid>>,
    rows: usize,
    /// Its statement's time, once it has ended.
    took: Option<Duration>,
    /// Widths measured from its first rows.
    measured: bool,
    /// A plan: its rows, kept to read and to show as text.
    plan: Option<PlanView>,
    /// Its columns as the server named them (their origins).
    meta: std::sync::Arc<[rt_core::ColumnMeta]>,
    /// Its statement, once it ended as a read (run again after a commit).
    sql: Option<String>,
    /// The table its rows are edited in, once checked editable.
    table: Option<rt_core::TableRef>,
    /// Why it can't be edited, once checked, and the banner's sentence;
    /// safe mode Read only has no reason, only the sentence.
    read_only: Option<(Option<rt_core::ReadOnlyReason>, String)>,
    /// Repaints the toolbar and title block as its lines change.
    _watch: Option<Subscription>,
}

/// Where a revision's rows came from: a table tab's page, or a
/// SQL tab's result.
enum Source {
    Page(String),
    Result {
        editor: Entity<EditorState>,
        run: u64,
        index: usize,
    },
}

/// One statement's line in Messages.
struct RunMessage {
    /// The statement's first line.
    sql: String,
    /// "2 rows", "1 row affected", "Done", or the failure's class.
    what: String,
    failed: bool,
    notices: Vec<String>,
    /// `None`: never sent (cancelled at its confirmation sheet).
    took: Option<Duration>,
}

/// What the running statement has streamed so far.
#[derive(Default)]
struct Tally {
    returned: u64,
    affected: Option<u64>,
    /// It returned rows (a result had columns).
    with_rows: bool,
    notices: Vec<String>,
}

/// The query log panel: this window's
/// connections' statements, read from the service's log as they come.
/// The query log panel keeps this many lines, the newest.
pub(super) const LOG_LINES: usize = 10_000;

struct LogPanel {
    /// Oldest first.
    lines: Vec<LogLine>,
    /// The last log entry read.
    seen: u64,
    /// The app's own statements are shown.
    app: bool,
    /// The selected row's entry.
    selected: Option<u64>,
    tz: jiff::tz::TimeZone,
    list: UniformListScrollHandle,
}

impl LogPanel {
    /// The rows shown, newest first.
    fn shown(&self) -> Vec<&LogLine> {
        self.lines
            .iter()
            .rev()
            .filter(|l| self.app || !l.internal)
            .collect()
    }
}

/// A statement that failed.
struct StatementFailure {
    class: SharedString,
    message: SharedString,
    code: Option<SharedString>,
    /// The underlined token, in the editor's text, and its 1-based line and
    /// column there.
    at: Option<(std::ops::Range<usize>, usize, usize)>,
}

/// A SQL tab's name being edited.
struct Renaming {
    connection: ConnectionId,
    tab: usize,
    field: Entity<InputState>,
    _events: Subscription,
}

/// A SQL tab's key among the window's editors.
fn sql_key(connection: ConnectionId, name: &str) -> String {
    format!("{}/sql/{name}", connection.0)
}

/// A tab's guard key: its table's page, or its SQL tab.
fn tab_key(c: &workspace::OpenConnection, t: &ObjectTab) -> String {
    match t.kind {
        ObjectKind::Sql => sql_key(c.cfg.id, &t.name),
        _ => c.table_key(t),
    }
}

/// How long typing pauses before SQL tabs are saved.
const SQL_SAVE_DELAY: Duration = Duration::from_millis(500);

struct CellViewer {
    column: String,
    hint: String,
    /// "orders, row 12 · 1,204 characters".
    subtitle: String,
    body: cell_view::Body,
    /// What Copy puts on the clipboard.
    stored: Option<String>,
    focus: FocusHandle,
    /// A cut value's read whole, by the row's key.
    load: Option<rt_service::Read>,
    loading: bool,
    /// The key didn't find exactly one row.
    problem: Option<String>,
    category: rt_core::TypeCategory,
}

/// A table tab's rows: its grid, pager and page field.
struct TableView {
    grid: Option<Entity<TableState<DataGrid>>>,
    pager: Pager,
    /// The row key, read from the table's structure before the first page.
    order: Option<Vec<String>>,
    /// The user's sort, kept while the tab is open.
    sort: Vec<SortKey>,
    /// The columns and their types as the catalog spells them (filters
    /// cast to these); the page's own types when the structure can't be read.
    columns: Vec<(String, ColumnType)>,
    /// The catalog's row estimate, shown while nothing is filtered.
    estimate: Option<u64>,
    /// The filter bar, made the first time it is needed.
    bar: Option<Entity<FilterBar>>,
    _bar_events: Option<Subscription>,
    /// The filters the rows shown were read with (the guard's Cancel puts
    /// the bar back to them).
    filters: rt_sql::filter::Filters,
    /// Columns that can't be NULL (the row detail panel says so).
    not_null: Vec<String>,
    /// The table's structure, once read: its cells are editable when it
    /// is a table with a row key.
    schema: Option<std::sync::Arc<rt_core::TableSchema>>,
    /// What the user may do on the table, read with its structure: rows
    /// it can't change are read only, and columns it can't update locked.
    access: Option<std::sync::Arc<rt_core::Access>>,
    /// Redraws the row detail panel as the grid's selection moves.
    _grid_events: Option<Subscription>,
    loading: bool,
    /// A page asked for while the tab wasn't shown (a revision issued, a
    /// truncate, an import, its structure read late): loaded when it is.
    stale: Option<u64>,
    failed: Option<DbError>,
    page_field: Entity<InputState>,
    _page_events: Subscription,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Switch,
    Open,
    History,
}

/// The open ⌘K/⌘P picker.
struct PickerView {
    which: Which,
    model: Picker,
    input: Entity<InputState>,
    list: UniformListScrollHandle,
    /// Where focus goes back to.
    back: Option<FocusHandle>,
    _events: Subscription,
}

impl EventEmitter<WorkspaceEvent> for WorkspaceWindow {}

impl WorkspaceWindow {
    /// The revision panel's first line in view (0-based), and scrolls it
    /// there when `to` is given.
    pub fn revision_scroll(&self, to: Option<usize>) -> usize {
        if let Some(item_ix) = to {
            self.revision_list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
        self.revision_list.logical_scroll_top().item_ix
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // Closing the window (or quitting) with a transaction open asks.
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                this.request_close(Closing::Window, window, cx)
            })
            .unwrap_or(true)
        });
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter objects"));
        let _filter_events =
            cx.subscribe_in(&filter, window, |this, input, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    if let Some(c) = this.ws.current_mut()
                        && c.catalog.filter != text
                    {
                        c.catalog.filter = text;
                        c.catalog.refilter();
                        this.list.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }
                }
            });
        WorkspaceWindow {
            ws: Workspace::default(),
            home: std::env::var_os("HOME").map(PathBuf::from),
            focus,
            _ticker: None,
            next_run: 0,
            filter,
            sidebar_focus: cx.focus_handle().tab_stop(true),
            plan_focus: cx.focus_handle().tab_stop(true),
            list: UniformListScrollHandle::new(),
            _filter_events,
            sheet: None,
            queued: VecDeque::new(),
            history_jobs: HashMap::new(),
            history_seq: 0,
            detail: false,
            export_draft: crate::model::transfer::export::Draft::default(),
            exports: crate::model::transfer::export::Exports::default(),
            export_dir: None,
            import_draft: crate::model::transfer::import::Draft::default(),
            open_tx: HashSet::new(),
            issuing: None,
            only_if_unchanged: true,
            sent: 0,
            issued: HashMap::new(),
            editors: HashMap::new(),
            sql_text: HashMap::new(),
            sql_restored: HashSet::new(),
            _sql_save: None,
            waiting: HashMap::new(),
            session: None,
            _session_save: None,
            // What a write still to come would lose is written now.
            _quit: cx.on_app_quit(|this, cx| {
                this.flush(cx);
                async {}
            }),
            bounds: Some(bounds_of(window)),
            panes: saved_panes(cx),
            _bounds: cx.observe_window_bounds(window, |this, window, cx| {
                this.bounds = Some(bounds_of(window));
                this.remember_session(cx);
            }),
            _changed: cx.observe_self(|this, cx| this.remember_session(cx)),
            closed_focus: Vec::new(),
            sheet_return: None,
            // How far past the view the list draws ahead (not layout).
            revision_list: ListState::new(0, ListAlignment::Top, px(200.)),
            revision_shown: None,
            log: None,
            renaming: None,
            tables: HashMap::new(),
            follows: HashMap::new(),
            referenced: None,
            structures: HashMap::new(),
            overviews: HashMap::new(),
            users: HashMap::new(),
            pending_text: None,
            functions: HashMap::new(),
            _settings: cx
                .observe_global_in::<crate::storage::settings::Settings>(window, |this, _, cx| {
                    this.settings_changed(cx)
                }),
        }
    }

    /// Settings changed: open editors take the tab size; table tabs read
    /// their first page again when shown (`ensure_rows`); the rest is read
    /// where it is used.
    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let tab = sql_editor::tab_size(cx);
        for t in self.editors.values() {
            t.editor.update(cx, |e, cx| e.set_tab_size(tab, cx));
        }
        cx.notify();
    }

    pub fn workspace(&self) -> &Workspace {
        &self.ws
    }

    /// The pane sizes as dragged.
    pub fn panes(&self) -> crate::shell::panes::Panes {
        self.panes
    }

    /// Opens the connection's tab and connects; one already open (and not
    /// failed) is only brought forward.
    pub fn connect(&mut self, cfg: ConnectionConfig, window: &mut Window, cx: &mut Context<Self>) {
        let id = cfg.id;
        let failed = State::Failed(DbError::Cancelled);
        let added = self.ws.open(cfg, || failed);
        let i = self.ws.find(id);
        if let Some(i) = i
            && (added || matches!(self.ws.connections[i].state, State::Failed(_)))
        {
            self.start(i, window, cx);
        }
        cx.notify();
    }

    /// A connection tab in a given state, without the service (snapshots).
    pub fn insert(&mut self, cfg: ConnectionConfig, state: State, cx: &mut Context<Self>) {
        self.ws.open(cfg, || state);
        cx.notify();
    }

    /// Opens an object tab on the current connection (the sidebar).
    pub fn open_object(
        &mut self,
        kind: ObjectKind,
        schema: Option<String>,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        self.ws.open_tab(ObjectTab::new(kind, schema, name));
        cx.notify();
    }

    /// Sets the title block's last cell (snapshots).
    pub fn set_activity(&mut self, activity: Activity, cx: &mut Context<Self>) {
        if let Some(t) = self.ws.current_mut().and_then(|c| c.current_tab_mut()) {
            t.activity = activity;
        }
        cx.notify();
    }

    fn start(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(backend) = cx.try_global::<Backend>() else {
            self.ws.connections[i].state =
                State::Failed(DbError::other("the session service didn't start"));
            return;
        };
        let c = backend.service.connect(self.ws.connections[i].cfg.clone());
        let events = backend.watch(c.job);
        self.ws.connections[i].state = State::Connecting {
            handle: c.connection,
            job: c.job,
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = until_done(&events).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                let Some(open) = this.ws.by_job(c.job) else {
                    return;
                };
                open.state = match result {
                    Ok(Some(server)) => State::Connected {
                        handle: c.connection,
                        server,
                    },
                    Ok(None) => State::Failed(DbError::ConnectionLost),
                    Err(e) => State::Failed(e),
                };
                let id = open.cfg.id;
                if let State::Failed(e) = &open.state
                    && let Some(b) = cx.try_global::<Backend>()
                {
                    if let Some(s) = &b.secrets {
                        s.after_failed_connect(id, e);
                    }
                    b.service.close_connection(c.connection);
                } else {
                    this.restore_sql(id, cx);
                    if let (Some(saved), Some(i)) = (this.waiting.remove(&id), this.ws.find(id)) {
                        this.ws.connections[i].restore_tabs(&saved);
                    }
                    this.load_catalog(id, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// The window's place and size: x, y, width, height.
/// The pane sizes the last session left, within their limits.
fn saved_panes(cx: &App) -> crate::shell::panes::Panes {
    cx.try_global::<crate::storage::store::Store>()
        .and_then(|s| s.load_state().ok())
        .map(|s| s.value.session.panes.clamped())
        .unwrap_or_default()
}

fn bounds_of(window: &Window) -> [f32; 4] {
    let b = window.window_bounds().get_bounds();
    [
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
    ]
}

impl Render for WorkspaceWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A sheet waiting behind one that closed comes up now.
        self.show_waiting(window, cx);
        // A table tab shown for the first time loads its first page.
        self.ensure_rows(window, cx);
        self.ensure_editor(window, cx);
        self.ensure_structure(window, cx);
        self.ensure_overview(window, cx);
        self.ensure_users(window, cx);
        self.ensure_function(window, cx);
        self.ensure_definition_view(window, cx);
        // Focus lost with its element (a closed editor, a closed tab): the
        // window takes it, so its keys and actions still reach this view.
        self.read_log(cx);
        // No sheet up: the focus goes back where it was, unless the
        // answer put it somewhere (it is still on the window's own).
        if self.sheet.is_none()
            && let Some(back) = self.sheet_return.take()
            && (window.focused(cx).is_none() || self.focus.is_focused(window))
        {
            back.focus(window, cx);
        }
        let closed = std::mem::take(&mut self.closed_focus);
        if window.focused(cx).is_none() || closed.iter().any(|f| f.is_focused(window)) {
            self.focus.focus(window, cx);
        }
        let theme = *Theme::get(cx);
        let p = theme.palette();
        let pending = self.pending(cx);
        let counts = pending.as_ref().map(|x| (x.revision, x.lines.len()));
        let editable = self
            .revision_grid()
            .is_some_and(|(g, _, _)| g.read(cx).delegate().is_editable());
        div()
            .id("workspace")
            .track_focus(&self.focus)
            .on_any_mouse_down(crate::views::blank_click_keeps_focus(&self.focus))
            .key_context(WORKSPACE)
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::new_sql_tab))
            .on_action(cx.listener(Self::open_overview))
            .on_action(cx.listener(Self::open_users))
            .on_action(cx.listener(Self::audit_log_for_connection))
            .on_action(cx.listener(Self::schema_diff))
            .on_action(cx.listener(Self::who_can_on_table))
            .on_action(cx.listener(Self::show_map))
            .on_action(cx.listener(Self::show_objects))
            .on_action(cx.listener(Self::focus_selected))
            .on_action(cx.listener(Self::focus_hops))
            .on_action(cx.listener(Self::save_subset))
            .on_action(cx.listener(Self::show_subset))
            .on_action(cx.listener(Self::forget_subset))
            .on_action(cx.listener(Self::show_whole_database))
            .on_action(cx.listener(Self::filter_to_matches))
            .on_action(cx.listener(Self::toggle_unlinked))
            .on_action(cx.listener(Self::toggle_inferred))
            .on_action(cx.listener(Self::tidy_map))
            .on_action(cx.listener(Self::copy_mermaid))
            .on_action(cx.listener(Self::copy_dbml))
            .on_action(cx.listener(Self::save_map_image))
            .on_action(cx.listener(Self::copy_join_sql))
            .on_action(cx.listener(Self::open_join_in_sql))
            .on_action(cx.listener(Self::copy_definition))
            .on_action(cx.listener(Self::open_definition_in_sql))
            .on_action(cx.listener(Self::search_code))
            .on_action(cx.listener(Self::cancel_search_code))
            .on_action(cx.listener(Self::run_statement))
            .on_action(cx.listener(Self::format_sql))
            .on_action(cx.listener(Self::explain_statement))
            .on_action(cx.listener(Self::analyze_plan))
            .on_action(cx.listener(Self::show_plan_tree))
            .on_action(cx.listener(Self::show_plan_raw))
            .on_action(cx.listener(Self::copy_hint_sql))
            .on_action(cx.listener(Self::run_all))
            .on_action(cx.listener(Self::load_more_rows))
            .on_action(cx.listener(Self::load_all_rows))
            .on_action(cx.listener(|this, a: &ShowResult, _, cx| this.show_result(a.index, cx)))
            .on_action(cx.listener(Self::show_data))
            .on_action(cx.listener(Self::show_structure_action))
            .on_action(cx.listener(Self::copy_ddl))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::cancel_query))
            .on_action(cx.listener(Self::retry))
            .on_action(cx.listener(Self::trust_host))
            .on_action(cx.listener(Self::edit))
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::switch_database))
            .on_action(cx.listener(Self::open_anything))
            .on_action(cx.listener(Self::next_page))
            .on_action(cx.listener(Self::previous_page))
            .on_action(cx.listener(Self::reload_page))
            .on_action(cx.listener(Self::count_rows))
            .on_action(cx.listener(Self::sort_column))
            .on_action(cx.listener(Self::show_filters))
            .on_action(cx.listener(Self::close_filters))
            .on_action(cx.listener(Self::add_filter))
            .on_action(cx.listener(Self::apply_filters))
            .on_action(cx.listener(Self::toggle_raw_filter))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(Self::toggle_query_log))
            .on_action(cx.listener(Self::toggle_app_statements))
            .on_action(cx.listener(Self::copy_log_statement))
            .on_action(cx.listener(Self::save_query))
            .on_action(cx.listener(Self::delete_saved_query))
            .on_action(cx.listener(Self::rename_sql_tab))
            .on_action(cx.listener(Self::clear_filters))
            .on_action(cx.listener(Self::remove_filter))
            .on_action(cx.listener(Self::filter_by_cell))
            .on_action(cx.listener(Self::follow_key))
            .on_action(cx.listener(Self::follow_reference))
            .on_action(cx.listener(Self::toggle_row_detail))
            .on_action(cx.listener(Self::view_cell))
            .on_action(cx.listener(Self::view_row_value))
            .on_action(cx.listener(Self::edit_row_value))
            .on_action(cx.listener(Self::show_revision_line))
            .on_action(cx.listener(Self::issue_revision))
            .on_action(cx.listener(Self::discard_revision))
            .on_action(cx.listener(Self::toggle_only_if_unchanged))
            .on_action(cx.listener(Self::copy_revision_sql))
            .on_action(cx.listener(Self::export_shown))
            .on_action(cx.listener(Self::export_choice))
            .on_action(cx.listener(Self::cancel_export))
            .on_action(cx.listener(Self::dismiss_export))
            .on_action(cx.listener(Self::reveal_export))
            .on_action(cx.listener(Self::import_choice))
            .on_action(cx.listener(Self::cancel_import))
            .on_action(cx.listener(Self::dismiss_import))
            .on_action(cx.listener(Self::copy_cell_value))
            .on_action(cx.listener(Self::load_full_value))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.ground))
            .text_color(color(p.ink))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .child(self.title_bar(p, cx))
            .child(self.toolbar(counts.map(|(_, n)| n), editable, p))
            .children(self.object_tabs(p, cx))
            .child({
                let sidebar = self.sidebar(p, cx).into_any_element();
                let detail_editor = self.detail_editor(p, cx);
                if let Some(x) = &pending {
                    let same = self.revision_shown.as_ref().is_some_and(|(l, e, f)| {
                        Rc::ptr_eq(l, &x.lines)
                            && *e == x.line_being_edited
                            && f.as_ref() == x.failed.as_ref().map(|(n, _)| n)
                    });
                    if !same {
                        // Measured again, but kept where the reader scrolled
                        // (a staged edit mustn't jump the panel to its top).
                        let top = self.revision_list.logical_scroll_top();
                        self.revision_list.reset(x.lines.len());
                        self.revision_list.scroll_to(top);
                        self.revision_shown = Some((
                            x.lines.clone(),
                            x.line_being_edited,
                            x.failed.as_ref().map(|(n, _)| n.clone()),
                        ));
                    }
                }
                let list_state = self.revision_list.clone();
                let revision =
                    pending.map(|x| revision_table::panel(x, &list_state, p).into_any_element());
                self.body(&theme, p, sidebar, detail_editor, revision, cx)
            })
            .children(self.query_log(p, cx))
            .children(self.title_block(counts, p))
            .children(self.picker_overlay(p, cx))
            .children(self.viewer_overlay(window, p, cx))
            .children(self.confirm_overlay(window, p, cx))
            .children(self.failure_overlay(p, cx))
            .children(self.export_overlay(p, cx))
            .children(self.import_overlay(p, cx))
            .children(self.ending_overlay(p, cx))
            .children(self.guard_overlay(p, cx))
    }
}

/// What lies over a table's grid instead of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    /// Filters on, nothing matches.
    NoMatch,
    /// No filters, no rows.
    Empty,
}
