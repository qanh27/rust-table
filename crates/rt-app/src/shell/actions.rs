//! Every user action, defined once: menus, toolbar buttons,
//! context menus and shortcuts all bind to these. Key bindings are scoped by
//! key context, so the same keys can mean different things in the list and
//! in the grid.

use gpui_kit::component::input::ShowCompletions;
use gpui_kit::{Action, App, KeyBinding};
use serde::Deserialize;

/// Key context of the connections window's list (and its search field).
pub const CONNECTION_LIST: &str = "ConnectionList";
/// Key context of the editable connection form.
pub const FORM: &str = "ConnectionForm";
/// Key context of the main window (connection and object tabs).
pub const WORKSPACE: &str = "Workspace";
/// Key context of the object sidebar.
pub const SIDEBAR: &str = "Sidebar";
/// Key context of the ⌘K/⌘P picker.
pub const PICKER: &str = "Picker";
/// Key context of a data grid.
pub const GRID: &str = "Grid";
/// The grid's keys, off while a cell editor (an `Input`) inside it has
/// focus: Space, ⌘A, arrows and ↵ then belong to the editor.
const GRID_KEYS: &str = "Grid && !Input";
/// Key context of the cell editor inside a grid's cell.
pub const CELL_EDITOR: &str = "CellEditor";
/// Key context of the filter bar.
pub const FILTER_BAR: &str = "FilterBar";
/// Key context of the Explain tab's plan tree.
pub const PLAN: &str = "Plan";
/// Key context of a destructive confirmation sheet (↵ cancels).
pub const CONFIRM: &str = "Confirm";
/// Key context of a sheet whose choice is safe (↵ chooses it).
pub const SHEET: &str = "Sheet";
/// The Settings window.
pub const SETTINGS: &str = "Settings";
/// The Schema Diff window.
pub const SCHEMA_DIFF: &str = "SchemaDiff";

/// The Audit Log window.
pub const AUDIT: &str = "AuditLog";
/// The About window.
pub const ABOUT: &str = "About";
/// A tab's name being edited.
pub const RENAME: &str = "Rename";
/// Around the SQL editor: its own bindings are under it.
pub const SQL_EDITOR: &str = "SqlEditor";
/// Every window's root (`views::Main`).
pub const ROOT: &str = "Window";
/// Key context of the overview's map.
pub const MAP: &str = "Map";
/// Key context of the overview's Objects list.
pub const OBJECT_LIST: &str = "ObjectList";

gpui_kit::actions!(
    connections,
    [
        /// Open, or bring forward, the connections window.
        ShowConnections,
        NewConnection,
        Connect,
        EditConnection,
        DuplicateConnection,
        /// The selected connection as a URL, without its password.
        CopyConnectionUrl,
        /// Asks first ([`Confirm`] / [`Cancel`]).
        DeleteConnection,
        /// Move the selected connection into a new group.
        NewGroup,
        FocusSearch,
        ClearSearch,
        SelectNext,
        SelectPrevious,
        /// Show the unreadable `connections.json.broken` in Finder.
        RevealBrokenFile,
        /// Save the connection being edited.
        SaveConnection,
        /// Connect with the form as it is, run a ping and close.
        TestConnection,
    ]
);

gpui_kit::actions!(
    workspace,
    [
        /// ⌘S: the shown table's pending revision, to the service.
        IssueRevision,
        /// ⌥⌘Z: drop the shown table's pending lines, after asking.
        DiscardRevision,
        /// The review sheet's Copy SQL.
        CopyRevisionSql,
        /// The review sheet's "Only if rows are unchanged since loaded".
        ToggleOnlyIfUnchanged,
        /// ⌘W: the object tab, or with none, the connection.
        CloseTab,
        /// ⌘E: a new SQL tab, "SQL Query N".
        NewSqlTab,
        /// ⌘↩: the statement at the caret, or those selected.
        RunStatement,
        /// ⌘⇧↩: every statement in the SQL tab.
        RunAll,
        /// ⌘⌥F: the SQL tab's text, or the selection's statements, formatted.
        FormatSql,
        /// ⌘⌥E: the plan of the statement at the caret, or those selected.
        ExplainStatement,
        /// ⌘⌥⇧E: a plan with each step timed (EXPLAIN ANALYZE), which runs
        /// the statement, after the safety gate: the shown plan's statement,
        /// or else those ⌘⌥E would explain. Reads only; a write is
        /// explained without running.
        AnalyzePlan,
        /// The Explain tab's plan as a tree, or as the server's own text.
        ShowPlanTree,
        ShowPlanRaw,
        /// A run paused at the row cap: the next rows up to the cap.
        LoadMoreRows,
        /// A run paused at the row cap: all the rest.
        LoadAllRows,
        /// ⇥ or ↵ in the SQL editor: the highlighted completion with the
        /// list open, else the editor's own ⇥ or ↵.
        AcceptCompletion,
        /// ⌃Tab, wrapping.
        NextTab,
        /// ⌃⇧Tab, wrapping.
        PreviousTab,
        /// ⌘.: cancel the running query.
        CancelQuery,
        /// Connect again after a failed connect.
        RetryConnect,
        /// After a connect stopped at an SSH host not yet known: record its
        /// key, then connect again.
        TrustHostAndConnect,
        /// ⌘R: read the sidebar's objects again.
        Refresh,
        /// The sidebar's selected object, in its tab (or a new one).
        OpenObject,
        OpenObjectInNewTab,
        /// The selected object's tab, showing Structure.
        OpenStructure,
        /// The selected object's plain name, to the clipboard.
        CopyObjectName,
        /// The selected table, emptied, after the service asks.
        TruncateTable,
        /// The selected table or view, dropped, after the service asks.
        DropObject,
        /// The export sheet for the sidebar's selected table or view: all
        /// its rows.
        ExportObject,
        /// ⌘⇧E: the export sheet for what the tab shows: a table under its
        /// filters and sort, or a SQL tab's shown result.
        Export,
        /// The title block's Cancel on the running export shown.
        CancelExport,
        /// The EXPORT cell's close control: ended exports go.
        DismissExport,
        /// The finished export's file, in Finder.
        RevealExport,
        /// Sidebar Import CSV…: the open panel, then the import sheet for
        /// the selected table.
        ImportCsv,
        /// The title block's Cancel on the running import shown.
        CancelImport,
        /// The IMPORT cell's close control: ended imports go.
        DismissImport,
        /// ⌘K: switch database or schema.
        SwitchDatabase,
        /// ⌘P: open a table, view or function by name.
        OpenAnything,
        /// The pager's next page.
        NextPage,
        PreviousPage,
        /// The table's exact row count (`COUNT(*)`).
        CountRows,
        /// Load the page shown again (after a failed load).
        ReloadPage,
        /// ⌘F: open the filter bar's editor.
        ShowFilters,
        /// Esc in the filter bar: close the editor, keep what was applied.
        CloseFilters,
        /// "+ Filter": a new line in the editor.
        AddFilter,
        ApplyFilters,
        /// Remove every filter and show all rows.
        ClearFilters,
        /// ⌘Y: the statements run from SQL editors, searchable.
        ShowHistory,
        /// ⌘⇧S: the SQL tab's text as a saved query named as the tab.
        SaveQuery,
        /// The SQL tab's saved query removed; the tab stays.
        DeleteSavedQuery,
        /// Edit the SQL tab's name (as a double-click on it does).
        RenameSqlTab,
        /// "Raw SQL" / "Filter rows": the editor's WHERE condition or its
        /// column · operator · value lines.
        ToggleRawFilter,
        /// ⌘⌥R: the row detail panel, on or off.
        ToggleRowDetail,
        /// ⌘⇧L: the query log panel, on or off.
        ToggleQueryLog,
        /// The query log's own statements (catalog reads, `USE`, …), shown or hidden.
        ToggleAppStatements,
        /// The query log's selected statement to the clipboard.
        CopyLogStatement,
        /// ⌘[: a table tab's rows.
        ShowData,
        /// ⌘]: a table tab's structure.
        ShowStructure,
        /// The Structure view's DDL, to the clipboard.
        CopyDdl,
        /// The cell viewer's Copy: the value as stored.
        CopyCellValue,
        /// The cell viewer's "Load full value" for a cut value.
        LoadFullValue,
    ]
);

/// A SQL tab's result tab: a result's grid (its index), or `None` for
/// Messages.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = workspace, no_json)]
pub struct ShowResult {
    pub index: Option<usize>,
}

gpui_kit::actions!(
    overview,
    [
        /// The connection's database as a map of its tables, and its
        /// views, triggers and functions: the Overview tab.
        OpenOverview,
        /// The server's users and roles, what each may do, and who can
        /// do what on a table: the Users & roles tab.
        OpenUsers,
        /// The Users & roles tab, asked who can use the table shown.
        WhoCanOnTable,
        /// The Overview tab's map, or its Objects list.
        ShowMap,
        ShowObjects,
        /// The whole map in the window.
        ZoomToFit,
        ZoomIn,
        ZoomOut,
        /// ⌘F on the map: the find field.
        FindOnMap,
        /// The selected table and its neighbours only (Focus), or the
        /// whole database again.
        FocusSelected,
        ShowWholeDatabase,
        /// Lines guessed from column names (`customer_id` → customers),
        /// for databases that declare no foreign keys.
        ToggleInferredLinks,
        /// Tables with no keys either way: shown, or left off the map.
        ToggleUnlinked,
        /// Only the tables matching the find text (a name, a prefix, a
        /// schema), or all again.
        FilterToMatches,
        /// Lays the map out again, forgetting dragged places.
        TidyMap,
        /// The part of the map shown (Focus, Only matches) kept under the
        /// name typed in the toolbar.
        SaveSubset,
        /// The map as Mermaid or DBML text, to the clipboard.
        CopyMermaid,
        CopyDbml,
        /// The whole map as a picture: a save panel, PNG or SVG by the
        /// name's extension.
        SaveMapImage,
        /// The two selected tables' shortest join, as SQL: to the
        /// clipboard, or in a new SQL tab.
        CopyJoinSql,
        OpenJoinInSql,
        /// ↵ on the map: the selected table's (or view's) tab.
        OpenSelectedTable,
        /// The selected object's definition: to the clipboard, or in a new
        /// SQL tab.
        CopyDefinition,
        OpenDefinitionInSql,
        /// Every definition read, then searched for the Objects tab's
        /// search text; Cancel stops the reading.
        SearchCode,
        CancelSearchCode,
    ]
);

/// An arrow key on the map: the nearest linked table that way.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = overview, no_json)]
pub struct StepOnMap {
    /// 0 left, 1 right, 2 up, 3 down.
    pub dir: u8,
}

/// A saved subset of the map, by its place in the list: shown alone, or
/// forgotten.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = overview, no_json)]
pub struct ShowSubset {
    pub index: usize,
}

#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = overview, no_json)]
pub struct ForgetSubset {
    pub index: usize,
}

/// Focus's reach: the selected table and tables this many keys away.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = overview, no_json)]
pub struct FocusHops {
    pub hops: u8,
}

/// An Explain hint's SQL (an index, ANALYZE), to the clipboard.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = workspace, no_json)]
pub struct CopyHintSql {
    pub index: usize,
}

gpui_kit::actions!(
    app,
    [
        /// ⌘Q.
        Quit,
        /// ⌘H.
        Hide,
        /// ⌥⌘H.
        HideOthers,
        ShowAll,
        /// ⌘M: the focused window.
        Minimize,
        Zoom,
        /// ⇥: the next control.
        FocusNext,
        /// ⇧⇥: the previous control.
        FocusPrevious,
    ]
);

gpui_kit::actions!(
    settings,
    [
        /// ⌘,: the Settings window, opened or brought forward.
        OpenSettings,
        /// Every setting back to its default.
        RestoreDefaults,
        /// Show settings.toml.broken in Finder.
        RevealSettingsFile,
        /// Esc or ⌘W in the Settings window.
        CloseSettings,
    ]
);

gpui_kit::actions!(
    about,
    [
        /// rust-table › About rust-table.
        ShowAbout,
        /// The About window's Show in Finder: the log file.
        RevealLog,
        /// The About window's Open: the bundle's licence notices.
        OpenLicences,
        /// Esc or ⌘W in the About window.
        CloseAbout,
    ]
);

// A debug build's Debug menu.
#[cfg(debug_assertions)]
gpui_kit::actions!(
    debug,
    [
        /// Debug › Force Panic: tries the crash alert.
        ForcePanic,
    ]
);

gpui_kit::actions!(
    audit,
    [
        /// Window › Audit Log: every change the app made, opened or
        /// brought forward.
        OpenAuditLog,
        /// The Audit Log, filtered to the current connection.
        AuditLogForConnection,
        /// The selected entry's undo statements in a new SQL tab of its
        /// connection; never run by the log.
        OpenUndoSql,
        CopyUndoSql,
        /// The entries shown, to a file.
        ExportAuditJson,
        ExportAuditCsv,
        /// ↑ / ↓ in the list.
        AuditPrevious,
        AuditNext,
        /// Esc or ⌘W in the Audit Log window.
        CloseAuditLog,
    ]
);

gpui_kit::actions!(
    schema_diff,
    [
        /// File › Schema Diff…: compare two schemas and get the script
        /// that makes one match the other.
        OpenSchemaDiff,
        /// Reads both sides again and compares them.
        CompareSchemas,
        /// Source and target change places.
        SwapDiffSides,
        /// The picked changes' script in a new SQL tab of the target's
        /// connection; never run by the diff.
        OpenDiffScript,
        CopyDiffScript,
        /// A side's schema, saved as a snapshot file.
        SaveSourceSnapshot,
        SaveTargetSnapshot,
        /// ↑ / ↓ in the change list.
        DiffPrevious,
        DiffNext,
        /// Space: the selected change in or out of the script.
        TogglePicked,
        /// Esc or ⌘W in the Schema Diff window.
        CloseSchemaDiff,
    ]
);

/// A choice in the Schema Diff window's option bar or list.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = schema_diff, no_json)]
pub struct DiffChoice(pub crate::model::schema_diff::Choice);

/// A segment of the Audit Log's filter bar.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = audit, no_json)]
pub struct AuditChoice(pub crate::model::audit::Choice);

/// A segment or checkbox of the Settings window.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = settings, no_json)]
pub struct SettingChoice(pub crate::storage::settings::Choice);

/// A segment or checkbox of the export sheet.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = workspace, no_json)]
pub struct ExportChoice(pub crate::model::transfer::export::Choice);

/// A grid cell's Copy As ›: the selection in this format.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct CopyAs(pub crate::model::transfer::export::CopyFormat);

/// A segment or checkbox of the import sheet.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = workspace, no_json)]
pub struct ImportChoice(pub crate::model::transfer::import::Choice);

/// The editor's × on one line.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = workspace, no_json)]
pub struct RemoveFilter {
    pub line: usize,
}

gpui_kit::actions!(
    grid,
    [
        /// ⇧Space: the active cell's row.
        SelectGridRow,
        /// ⌃Space: the active cell's column.
        SelectGridColumn,
        /// ⌘A in a grid.
        SelectAllCells,
        /// ⌘C in a grid: the selection as TSV.
        CopyCells,
        /// Space: the active cell in the cell viewer.
        ViewCell,
        /// ↵: edit the active cell, or pick from its open editor menu.
        EditCell,
        /// ⌥↓ in a date cell's editor: its calendar.
        OpenCalendar,
        /// ⌘I: a new row.
        InsertRow,
        /// ⌘D: a new row per selected row, holding its values.
        DuplicateRow,
        /// ⌫: mark the selected rows for deletion, or unmark them.
        DeleteRow,
        /// ⌘⌫: NULL in the selected cells that take it.
        SetNull,
        /// DEFAULT in the selected cells that take it.
        SetDefault,
        /// An empty string in the selected text cells.
        SetEmptyString,
        /// A document's field gone from the selected cells' documents.
        RemoveField,
        /// Header menu: every hidden column back.
        ShowAllColumns,
        /// Header menu: measured widths, the table's order, nothing hidden.
        ResetColumns,
    ]
);

/// Header menu: hide a column (its index in the table's own columns).
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct HideColumn {
    pub column: usize,
}

/// A header click: sort by the column (its index in the table's own
/// columns); `add` (⇧) makes it the next key.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct SortColumn {
    pub column: usize,
    pub add: bool,
}

/// A cell's context menu: filter the rows to those whose `column` (its
/// index in the table's own columns) has the value in `row`.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct FilterByCell {
    pub row: usize,
    pub column: usize,
}

/// A foreign-key cell's link mark, or its menu: the referenced table opened
/// on the row the cell's key points at (`row`, `column` as for
/// [`FilterByCell`]).
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct FollowKey {
    pub row: usize,
    pub column: usize,
}

/// A row detail "Referenced by" line: the rows of that line's table whose
/// key points at the active row.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct FollowReference {
    pub line: usize,
}

/// A click on a row detail value: the active row's `column` (its index in
/// the grid's data) in the cell viewer.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct ViewRowValue {
    pub column: usize,
}

/// A click on a row detail value box: edits the active row's
/// `column` in the panel, or opens the viewer when it can't be edited.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct EditRowValue {
    pub column: usize,
}

/// A click on a revision table line: selects its cell or row
/// when it is on the page shown. `line` counts from 1.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct ShowRevisionLine {
    pub line: usize,
}

/// A grid key with ⇧ or ⌘. The plain arrows,
/// Page Up/Down and Home/End are the table's own actions, which the grid
/// takes over.
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = grid, no_json)]
pub struct MoveSelection {
    pub to: crate::model::grid::Move,
    pub extend: bool,
}

gpui_kit::actions!(
    sheet,
    [
        /// The sheet's choice (trust, connect, delete).
        Confirm,
        /// Close a sheet, or leave the form without saving.
        Cancel,
        /// The open-transaction sheet: roll back, then close.
        RollBack,
    ]
);

/// Move the selected connection into a group (`None`: no group).
#[derive(Clone, PartialEq, Debug, Deserialize, Action)]
#[action(namespace = connections, no_json)]
pub struct MoveToGroup {
    pub group: Option<String>,
}

fn grid_moves() -> Vec<KeyBinding> {
    use crate::model::grid::Move::*;
    let keys = [
        ("shift-up", Up, true),
        ("shift-down", Down, true),
        ("shift-left", Left, true),
        ("shift-right", Right, true),
        ("shift-pageup", PageUp, true),
        ("shift-pagedown", PageDown, true),
        ("shift-home", Top, true),
        ("shift-end", Bottom, true),
        ("cmd-up", Top, false),
        ("cmd-down", Bottom, false),
        ("cmd-shift-up", Top, true),
        ("cmd-shift-down", Bottom, true),
        ("cmd-left", RowStart, false),
        ("cmd-right", RowEnd, false),
        ("cmd-shift-left", RowStart, true),
        ("cmd-shift-right", RowEnd, true),
    ];
    keys.into_iter()
        .map(|(k, to, extend)| KeyBinding::new(k, MoveSelection { to, extend }, Some(GRID_KEYS)))
        .collect()
}

/// The words of actions that more than one menu shows (the menu bar and a
/// context menu), so they can't drift apart (the context menu once
/// said "Set DEFAULT", the menu bar "Set Default").
pub mod label {
    pub const HIDE_COLUMN: &str = "Hide Column";
    pub const SHOW_ALL_COLUMNS: &str = "Show All Columns";
    pub const RESET_COLUMNS: &str = "Reset Columns";
    pub const COPY_AS: &str = "Copy As";
    pub const CSV: &str = "CSV";
    pub const JSON: &str = "JSON";
    pub const MARKDOWN: &str = "Markdown";
    pub const SQL_INSERT: &str = "SQL INSERT";
    pub const SET_NULL: &str = "Set NULL";
    pub const OPEN_REFERENCED_ROW: &str = "Open Referenced Row";
    pub const SET_DEFAULT: &str = "Set DEFAULT";
    pub const SET_EMPTY_STRING: &str = "Set Empty String";
    pub const REMOVE_FIELD: &str = "Remove Field";
    pub const INSERT_ROW: &str = "Insert Row";
    pub const DUPLICATE_ROW: &str = "Duplicate Row";
    pub const DELETE_ROW: &str = "Delete Row";
    pub const RESTORE_ROW: &str = "Restore Row";
    pub const OPEN: &str = "Open";
    pub const OPEN_IN_NEW_TAB: &str = "Open in New Tab";
    pub const OPEN_STRUCTURE: &str = "Open Structure";
    pub const COPY_NAME: &str = "Copy Name";
    pub const EXPORT: &str = "Export…";
}

pub fn bind_keys(cx: &mut App) {
    let list = Some(CONNECTION_LIST);
    let confirm = Some(CONFIRM);
    cx.bind_keys([
        KeyBinding::new("cmd-shift-o", ShowConnections, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-n", NewConnection, None),
        // In the root context: a binding with none would outrank every
        // field's own ⇥ (GPUI ranks it deepest).
        KeyBinding::new("tab", FocusNext, Some(ROOT)),
        KeyBinding::new("shift-tab", FocusPrevious, Some(ROOT)),
        KeyBinding::new("escape", CloseSchemaDiff, Some(SCHEMA_DIFF)),
        KeyBinding::new("cmd-w", CloseSchemaDiff, Some(SCHEMA_DIFF)),
        KeyBinding::new("up", DiffPrevious, Some(SCHEMA_DIFF)),
        KeyBinding::new("down", DiffNext, Some(SCHEMA_DIFF)),
        KeyBinding::new("space", TogglePicked, Some(SCHEMA_DIFF)),
        KeyBinding::new("cmd-r", CompareSchemas, Some(SCHEMA_DIFF)),
        KeyBinding::new("escape", CloseAuditLog, Some(AUDIT)),
        KeyBinding::new("cmd-w", CloseAuditLog, Some(AUDIT)),
        KeyBinding::new("up", AuditPrevious, Some(AUDIT)),
        KeyBinding::new("down", AuditNext, Some(AUDIT)),
        KeyBinding::new("escape", CloseSettings, Some(SETTINGS)),
        KeyBinding::new("cmd-w", CloseSettings, Some(SETTINGS)),
        KeyBinding::new("escape", CloseAbout, Some(ABOUT)),
        KeyBinding::new("cmd-w", CloseAbout, Some(ABOUT)),
        KeyBinding::new("enter", Connect, list),
        KeyBinding::new("cmd-d", DuplicateConnection, list),
        KeyBinding::new("cmd-backspace", DeleteConnection, list),
        KeyBinding::new("cmd-f", FocusSearch, list),
        KeyBinding::new("escape", ClearSearch, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("up", SelectPrevious, list),
        KeyBinding::new("cmd-s", SaveConnection, Some(FORM)),
        KeyBinding::new("escape", Cancel, Some(FORM)),
        // ↵ is the safe choice; deleting needs a click or ⌘⌫.
        KeyBinding::new("enter", Cancel, confirm),
        KeyBinding::new("escape", Cancel, confirm),
        KeyBinding::new("cmd-backspace", Confirm, confirm),
        KeyBinding::new("cmd-enter", Confirm, confirm),
        KeyBinding::new("cmd-w", CloseTab, Some(WORKSPACE)),
        KeyBinding::new("cmd-s", IssueRevision, Some(WORKSPACE)),
        KeyBinding::new("alt-cmd-z", DiscardRevision, Some(WORKSPACE)),
        KeyBinding::new("cmd-e", NewSqlTab, Some(WORKSPACE)),
        KeyBinding::new("cmd-f", FindOnMap, Some(MAP)),
        KeyBinding::new("cmd-0", ZoomToFit, Some(MAP)),
        KeyBinding::new("cmd-=", ZoomIn, Some(MAP)),
        KeyBinding::new("cmd--", ZoomOut, Some(MAP)),
        KeyBinding::new("enter", OpenSelectedTable, Some(MAP)),
        KeyBinding::new("left", StepOnMap { dir: 0 }, Some(MAP)),
        KeyBinding::new("right", StepOnMap { dir: 1 }, Some(MAP)),
        KeyBinding::new("up", StepOnMap { dir: 2 }, Some(MAP)),
        KeyBinding::new("down", StepOnMap { dir: 3 }, Some(MAP)),
        KeyBinding::new("down", SelectNext, Some(OBJECT_LIST)),
        KeyBinding::new("up", SelectPrevious, Some(OBJECT_LIST)),
        KeyBinding::new("cmd-enter", RunStatement, Some(WORKSPACE)),
        KeyBinding::new("cmd-shift-enter", RunAll, Some(WORKSPACE)),
        // In the editor, ahead of its own ⌘↩ (submit) and ⌘. (code
        // actions): same depth, bound later.
        KeyBinding::new("cmd-enter", RunStatement, Some("SqlEditor > Input")),
        KeyBinding::new("cmd-shift-enter", RunAll, Some("SqlEditor > Input")),
        KeyBinding::new("cmd-alt-f", FormatSql, Some(WORKSPACE)),
        KeyBinding::new("cmd-alt-e", ExplainStatement, Some(WORKSPACE)),
        KeyBinding::new("cmd-alt-shift-e", AnalyzePlan, Some(WORKSPACE)),
        KeyBinding::new("cmd-.", CancelQuery, Some("SqlEditor > Input")),
        // Completion: ⌃Space and ⌥⎋ open the editor's list; ⇥ and ↵
        // accept from it, and fall through to the editor's own when the list
        // is closed (the handler propagates). The editor's ↵ alone would also
        // add a newline: its list propagates what it handles.
        KeyBinding::new("ctrl-space", ShowCompletions, Some("SqlEditor > Input")),
        KeyBinding::new("alt-escape", ShowCompletions, Some("SqlEditor > Input")),
        KeyBinding::new("tab", AcceptCompletion, Some("SqlEditor > Input")),
        KeyBinding::new("enter", AcceptCompletion, Some("SqlEditor > Input")),
        KeyBinding::new("escape", Cancel, Some(RENAME)),
        KeyBinding::new("ctrl-tab", NextTab, Some(WORKSPACE)),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, Some(WORKSPACE)),
        KeyBinding::new("cmd-.", CancelQuery, Some(WORKSPACE)),
        KeyBinding::new("cmd-r", Refresh, Some(WORKSPACE)),
        KeyBinding::new("cmd-k", SwitchDatabase, Some(WORKSPACE)),
        KeyBinding::new("cmd-shift-e", Export, Some(WORKSPACE)),
        KeyBinding::new("cmd-p", OpenAnything, Some(WORKSPACE)),
        KeyBinding::new("cmd-y", ShowHistory, Some(WORKSPACE)),
        KeyBinding::new("cmd-shift-s", SaveQuery, Some(WORKSPACE)),
        KeyBinding::new("cmd-f", ShowFilters, Some(WORKSPACE)),
        KeyBinding::new("cmd-alt-r", ToggleRowDetail, Some(WORKSPACE)),
        KeyBinding::new("cmd-shift-l", ToggleQueryLog, Some(WORKSPACE)),
        KeyBinding::new("cmd-[", ShowData, Some(WORKSPACE)),
        KeyBinding::new("cmd-]", ShowStructure, Some(WORKSPACE)),
        KeyBinding::new("space", ViewCell, Some(GRID_KEYS)),
        KeyBinding::new("enter", EditCell, Some(GRID_KEYS)),
        KeyBinding::new("cmd-i", InsertRow, Some(GRID_KEYS)),
        KeyBinding::new("cmd-d", DuplicateRow, Some(GRID_KEYS)),
        KeyBinding::new("backspace", DeleteRow, Some(GRID_KEYS)),
        KeyBinding::new("cmd-backspace", SetNull, Some(GRID_KEYS)),
        KeyBinding::new("alt-down", OpenCalendar, Some(CELL_EDITOR)),
        KeyBinding::new("escape", CloseFilters, Some(FILTER_BAR)),
        KeyBinding::new("escape", Cancel, Some(PICKER)),
        KeyBinding::new("down", SelectNext, Some(PLAN)),
        KeyBinding::new("up", SelectPrevious, Some(PLAN)),
        KeyBinding::new("down", SelectNext, Some(SIDEBAR)),
        KeyBinding::new("up", SelectPrevious, Some(SIDEBAR)),
        KeyBinding::new("enter", OpenObject, Some(SIDEBAR)),
        KeyBinding::new("escape", ClearSearch, Some(SIDEBAR)),
        KeyBinding::new("enter", Confirm, Some(SHEET)),
        KeyBinding::new("shift-space", SelectGridRow, Some(GRID_KEYS)),
        KeyBinding::new("ctrl-space", SelectGridColumn, Some(GRID_KEYS)),
        KeyBinding::new("cmd-a", SelectAllCells, Some(GRID_KEYS)),
        KeyBinding::new("cmd-c", CopyCells, Some(GRID_KEYS)),
        KeyBinding::new("escape", Cancel, Some(SHEET)),
    ]);
    cx.bind_keys(grid_moves());
}
