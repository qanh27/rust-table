//! The menu bar: every user action in
//! `actions.rs` has an item, except those listed in [`NOT_IN_MENUS`].
//! macOS shows each item's shortcut from the keymap and greys out what the
//! focused view can't take.

use gpui_kit::component::input;
use gpui_kit::*;

use crate::model::transfer::export::CopyFormat;
use crate::shell::actions::*;

fn item(name: &'static str, action: impl Action) -> MenuItem {
    MenuItem::action(name, action)
}

fn text(name: &'static str, action: impl Action, os: OsAction) -> MenuItem {
    MenuItem::os_action(name, action, os)
}

fn menu(name: &'static str, items: Vec<MenuItem>) -> Menu {
    Menu {
        name: name.into(),
        items,
        disabled: false,
    }
}

pub fn menus() -> Vec<Menu> {
    let sep = MenuItem::separator;
    vec![
        menu(
            "rust-table",
            vec![
                item("About rust-table", ShowAbout),
                sep(),
                item("Settings…", OpenSettings),
                sep(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                sep(),
                item("Hide rust-table", Hide),
                item("Hide Others", HideOthers),
                item("Show All", ShowAll),
                sep(),
                item("Quit rust-table", Quit),
            ],
        ),
        menu(
            "File",
            vec![
                item("New Connection", NewConnection),
                item("Connections", ShowConnections),
                item("Connect", Connect),
                item("Retry Connection", RetryConnect),
                sep(),
                item("New SQL Tab", NewSqlTab),
                item("Open Anything", OpenAnything),
                item("Switch Database", SwitchDatabase),
                sep(),
                item("Save Query", SaveQuery),
                item("Rename SQL Tab", RenameSqlTab),
                item("Delete Saved Query", DeleteSavedQuery),
                sep(),
                item("Schema Diff…", OpenSchemaDiff),
                sep(),
                item("Import CSV…", ImportCsv),
                item(label::EXPORT, Export),
                sep(),
                item("Close Tab", CloseTab),
            ],
        ),
        menu(
            "Edit",
            vec![
                text("Undo", input::Undo, OsAction::Undo),
                text("Redo", input::Redo, OsAction::Redo),
                sep(),
                text("Cut", input::Cut, OsAction::Cut),
                text("Copy", input::Copy, OsAction::Copy),
                text("Paste", input::Paste, OsAction::Paste),
                text("Select All", input::SelectAll, OsAction::SelectAll),
                sep(),
                item("Copy Cells", CopyCells),
                MenuItem::submenu(menu(
                    label::COPY_AS,
                    vec![
                        item(label::CSV, CopyAs(CopyFormat::Csv)),
                        item(label::JSON, CopyAs(CopyFormat::Json)),
                        item(label::MARKDOWN, CopyAs(CopyFormat::Markdown)),
                        item(label::SQL_INSERT, CopyAs(CopyFormat::Insert)),
                    ],
                )),
                item("Copy Value", CopyCellValue),
                item("Select All Cells", SelectAllCells),
                item("Select Row", SelectGridRow),
                item("Select Column", SelectGridColumn),
                sep(),
                item("Find", ShowFilters),
            ],
        ),
        menu(
            "Query",
            vec![
                item("Run Statement", RunStatement),
                item("Run All", RunAll),
                item("Cancel", CancelQuery),
                sep(),
                item("Format SQL", FormatSql),
                item("Explain", ExplainStatement),
                item("Explain Analyze", AnalyzePlan),
                sep(),
                item("Load More Rows", LoadMoreRows),
                item("Load All Rows", LoadAllRows),
                sep(),
                item("History", ShowHistory),
            ],
        ),
        menu(
            "Data",
            vec![
                item("Issue Revision…", IssueRevision),
                item("Discard Changes…", DiscardRevision),
                sep(),
                item("Edit Cell", EditCell),
                item("View Cell", ViewCell),
                item("Load Full Value", LoadFullValue),
                sep(),
                item(label::INSERT_ROW, InsertRow),
                item(label::DUPLICATE_ROW, DuplicateRow),
                item(label::DELETE_ROW, DeleteRow),
                item(label::SET_NULL, SetNull),
                item(label::SET_DEFAULT, SetDefault),
                item(label::SET_EMPTY_STRING, SetEmptyString),
                item(label::REMOVE_FIELD, RemoveField),
                sep(),
                item("Add Filter", AddFilter),
                item("Apply Filters", ApplyFilters),
                item("Clear Filters", ClearFilters),
                item("Raw SQL Filter", ToggleRawFilter),
                item("Close Filter Bar", CloseFilters),
                sep(),
                item("Next Page", NextPage),
                item("Previous Page", PreviousPage),
                item("Reload Page", ReloadPage),
                item("Count Rows", CountRows),
                sep(),
                item(label::SHOW_ALL_COLUMNS, ShowAllColumns),
                item(label::RESET_COLUMNS, ResetColumns),
            ],
        ),
        menu(
            "Object",
            vec![
                item(label::OPEN, OpenObject),
                item(label::OPEN_IN_NEW_TAB, OpenObjectInNewTab),
                item(label::OPEN_STRUCTURE, OpenStructure),
                sep(),
                item(label::COPY_NAME, CopyObjectName),
                item("Copy DDL", CopyDdl),
                sep(),
                item(label::EXPORT, ExportObject),
                item("Truncate…", TruncateTable),
                item("Drop…", DropObject),
            ],
        ),
        menu(
            "Connection",
            vec![
                item("Edit", EditConnection),
                item("Duplicate", DuplicateConnection),
                item("Copy as URL", CopyConnectionUrl),
                item("Test", TestConnection),
                item("Save", SaveConnection),
                sep(),
                item("New Group…", NewGroup),
                sep(),
                item("Delete…", DeleteConnection),
                sep(),
                item("Search", FocusSearch),
            ],
        ),
        menu(
            "View",
            vec![
                item("Data", ShowData),
                item("Structure", ShowStructure),
                item("Row Detail", ToggleRowDetail),
                item("Query Log", ToggleQueryLog),
                item("Show App Statements", ToggleAppStatements),
                sep(),
                item("Refresh", Refresh),
                sep(),
                item("Next Tab", NextTab),
                item("Previous Tab", PreviousTab),
            ],
        ),
        menu(
            "Overview",
            vec![
                item("Open Overview", OpenOverview),
                item("Users & Roles", OpenUsers),
                item("Who Can Use This Table", WhoCanOnTable),
                item("Map", ShowMap),
                item("Objects", ShowObjects),
                sep(),
                item("Find on Map", FindOnMap),
                item("Zoom to Fit", ZoomToFit),
                item("Zoom In", ZoomIn),
                item("Zoom Out", ZoomOut),
                sep(),
                item("Focus on Selected", FocusSelected),
                item("Show Whole Database", ShowWholeDatabase),
                item("Only Matches", FilterToMatches),
                item("Inferred Links", ToggleInferredLinks),
                item("Unlinked Tables", ToggleUnlinked),
                item("Tidy Map", TidyMap),
                sep(),
                item("Open Selected Table", OpenSelectedTable),
                item("Copy JOIN", CopyJoinSql),
                item("Open JOIN in SQL Tab", OpenJoinInSql),
                sep(),
                item("Copy Definition", CopyDefinition),
                item("Open Definition in SQL Tab", OpenDefinitionInSql),
                item("Search Code", SearchCode),
                item("Cancel Search", CancelSearchCode),
                sep(),
                item("Copy as Mermaid", CopyMermaid),
                item("Copy as DBML", CopyDbml),
                item("Save Map as Image…", SaveMapImage),
            ],
        ),
        menu(
            "Window",
            vec![
                item("Minimize", Minimize),
                item("Zoom", Zoom),
                sep(),
                item("Audit Log", OpenAuditLog),
                item("Audit Log for This Connection", AuditLogForConnection),
            ],
        ),
        // A debug build's way to try the crash alert.
        #[cfg(debug_assertions)]
        menu("Debug", vec![item("Force Panic", ForcePanic)]),
    ]
}

/// Actions with no menu item, and why: each acts on where it was clicked
/// or is a control of its own sheet, panel or list.
pub const NOT_IN_MENUS: &[(&str, &str)] = &[
    ("app::FocusNext", "⇥"),
    ("workspace::ShowPlanTree", "the Explain tab's Tree switch"),
    ("workspace::ShowPlanRaw", "the Explain tab's Raw switch"),
    (
        "workspace::CopyHintSql",
        "an Explain hint's Copy SQL button",
    ),
    ("app::FocusPrevious", "⇧⇥"),
    ("connections::ClearSearch", "Esc in the list's search"),
    ("connections::SelectNext", "↓ in a list"),
    ("connections::SelectPrevious", "↑ in a list"),
    ("connections::RevealBrokenFile", "the banner's button"),
    (
        "connections::MoveToGroup",
        "the item menu, for the item clicked",
    ),
    ("workspace::CopyRevisionSql", "the review sheet's button"),
    (
        "workspace::TrustHostAndConnect",
        "the failed-connect screen's button",
    ),
    (
        "workspace::ToggleOnlyIfUnchanged",
        "the review sheet's checkbox",
    ),
    (
        "workspace::AcceptCompletion",
        "⇥ or ↵ in the completion list",
    ),
    ("workspace::CancelExport", "the title block's EXPORT cell"),
    ("workspace::DismissExport", "the title block's EXPORT cell"),
    ("workspace::RevealExport", "the title block's EXPORT cell"),
    ("workspace::CancelImport", "the title block's IMPORT cell"),
    ("workspace::DismissImport", "the title block's IMPORT cell"),
    ("workspace::CopyLogStatement", "the query log's row"),
    ("workspace::ShowResult", "a result tab, clicked"),
    ("workspace::RemoveFilter", "a filter line's remove"),
    ("workspace::ExportChoice", "the export sheet's controls"),
    ("workspace::ImportChoice", "the import sheet's controls"),
    ("about::RevealLog", "the About window's Show in Finder"),
    ("about::OpenLicences", "the About window's Open"),
    ("about::CloseAbout", "Esc or ⌘W in the About window"),
    ("settings::RestoreDefaults", "the Settings window's button"),
    ("settings::RevealSettingsFile", "the banner's button"),
    (
        "settings::CloseSettings",
        "Esc or ⌘W in the Settings window",
    ),
    ("settings::SettingChoice", "the Settings window's controls"),
    (
        "schema_diff::CompareSchemas",
        "the Schema Diff's Compare (⌘R there)",
    ),
    ("schema_diff::SwapDiffSides", "the Schema Diff's ⇄"),
    (
        "schema_diff::OpenDiffScript",
        "the Schema Diff's Open script in SQL tab",
    ),
    (
        "schema_diff::CopyDiffScript",
        "the Schema Diff's Copy script",
    ),
    (
        "schema_diff::SaveSourceSnapshot",
        "the Schema Diff's Save snapshot (source)",
    ),
    (
        "schema_diff::SaveTargetSnapshot",
        "the Schema Diff's Save snapshot (target)",
    ),
    ("schema_diff::DiffPrevious", "↑ in the Schema Diff"),
    ("schema_diff::DiffNext", "↓ in the Schema Diff"),
    ("schema_diff::TogglePicked", "Space in the Schema Diff"),
    (
        "schema_diff::CloseSchemaDiff",
        "Esc or ⌘W in the Schema Diff window",
    ),
    (
        "schema_diff::DiffChoice",
        "the Schema Diff's options and checkboxes",
    ),
    ("audit::OpenUndoSql", "the Audit Log's Open undo SQL"),
    ("audit::CopyUndoSql", "the Audit Log's Copy"),
    (
        "audit::ExportAuditJson",
        "the Audit Log's Export JSON lines",
    ),
    ("audit::ExportAuditCsv", "the Audit Log's Export CSV"),
    ("audit::AuditPrevious", "↑ in the Audit Log"),
    ("audit::AuditNext", "↓ in the Audit Log"),
    ("audit::CloseAuditLog", "Esc or ⌘W in the Audit Log window"),
    ("audit::AuditChoice", "the Audit Log's filter bar"),
    ("grid::OpenCalendar", "⌥↓ in a date cell's editor"),
    ("grid::HideColumn", "a column header's menu"),
    ("grid::SortColumn", "a column header, clicked"),
    ("grid::FilterByCell", "a cell's menu, for the cell clicked"),
    ("grid::FollowKey", "a foreign-key cell's link mark or menu"),
    ("grid::FollowReference", "a row detail Referenced by line"),
    ("grid::ViewRowValue", "a row detail field"),
    ("grid::EditRowValue", "a row detail field"),
    ("grid::ShowRevisionLine", "a revision line, clicked"),
    ("grid::MoveSelection", "arrow keys in the grid"),
    ("overview::StepOnMap", "arrow keys on the map"),
    ("overview::FocusHops", "the map's Focus 1, 2, 3 switch"),
    (
        "overview::SaveSubset",
        "↵ in the map toolbar's Save as subset field, which names it",
    ),
    (
        "overview::ShowSubset",
        "a saved subset in the map's side panel",
    ),
    ("overview::ForgetSubset", "a saved subset's remove mark"),
    ("sheet::Confirm", "a sheet's primary button"),
    ("sheet::Cancel", "a sheet's Cancel"),
    ("sheet::RollBack", "the open-transaction sheet's button"),
];

/// Sets the menu bar and the app's own actions.
pub fn install(cx: &mut App) {
    install_actions(cx);
    cx.set_menus(menus());
}

/// The app's own actions (quit, hide, windows, Settings, Connections, New
/// Connection), handled whichever window is in front.
pub fn install_actions(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, _| window.minimize_window());
        }
    });
    cx.on_action(|_: &Zoom, cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, _| window.zoom_window());
        }
    });
    cx.on_action(|_: &ShowConnections, cx| crate::views::show_connections(cx));
    cx.on_action(|_: &OpenSettings, cx| crate::views::show_settings(cx));
    cx.on_action(|_: &OpenAuditLog, cx| crate::views::show_audit(None, cx));
    cx.on_action(|_: &OpenSchemaDiff, cx| crate::views::show_schema_diff(None, cx));
    cx.on_action(|_: &ShowAbout, cx| crate::views::show_about(cx));
    // The Connections list handles it itself when it has the focus.
    cx.on_action(|_: &NewConnection, cx| crate::views::new_connection(cx));
    #[cfg(debug_assertions)]
    cx.on_action(|_: &ForcePanic, _| {
        #[allow(clippy::panic)]
        {
            panic!("Force Panic (the Debug menu)")
        }
    });
}
