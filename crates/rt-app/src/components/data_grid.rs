//! `DataGrid`, read-only: gpui-component's `DataTable` with our own
//! delegate. Rows and columns are virtual; the header is sticky; the row
//! gutter is frozen. Selection and keys; column widths, order and hiding.
//! Editing a table's cells into the tab's pending `ChangeSet` (the rules are
//! in `cell_edit`).
//! Child modules: `delegate` (the `TableDelegate`), `edit` (an edit's
//! life), `editors` (drawing the open editor), `calendar`.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveLeft, MovePageDown,
    MovePageUp, MoveRight, MoveUp, OutdentInline, Textarea, TextareaState,
};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::civil::Date;
use rt_core::{ChangeSet, Value};
use rt_sql::Dialect;
use rt_sql::browse::SortKey;

use crate::components::popup;
use crate::model::grid::cell_edit::{self, Editor, Invalid, Kind};
use crate::model::grid::{self, Align, GridColumn, Layout, Move, Pos, Selection, Shown};
use crate::shell::actions::{
    CELL_EDITOR, CopyAs, CopyCells, DeleteRow, DuplicateRow, EditCell, FilterByCell, FollowKey,
    GRID, HideColumn, InsertRow, MoveSelection, OpenCalendar, RemoveField, ResetColumns,
    SelectAllCells, SelectGridColumn, SelectGridRow, SetDefault, SetEmptyString, SetNull,
    ShowAllColumns, SortColumn, label,
};
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, elevation, metrics, radius, shadow, type_scale};

mod calendar;
mod delegate;
mod edit;
mod editors;

use calendar::{calendar_panel, calendar_step, pick_day, toggle_calendar};
use edit::{begin, cancel, finish, leave_editor, paste_to_box, pick, pick_binary};
pub use edit::{
    detail_editor, edit_in_detail, load_file, set_editable, set_insert_into, set_locked,
};
use editors::{editing_binary, editing_box, editing_line, editing_menu, ring, tag};

/// What the grid shows: its columns and the loaded rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GridData {
    pub columns: Vec<GridColumn>,
    pub rows: Vec<Vec<Value>>,
}

/// A sorted header's arrow, in px.
const SORT_ARROW: f32 = 12.;

/// Told of every layout change, to keep it (`state.json`).
pub type OnLayout = Rc<dyn Fn(&Layout, &mut App)>;

/// The table a grid's rows come from, so its cells can be edited.
pub struct Editable {
    /// `None`: a collection's documents (fields typed as `rt_core::document`
    /// reads them, no DEFAULT, Remove Field).
    pub dialect: Option<Dialect>,
    /// Each of the grid's columns as the table's column; `None` for one
    /// the table doesn't have, which can't be edited.
    pub columns: Vec<Option<rt_core::Column>>,
    /// The tab's pending edits.
    pub changes: ChangeSet,
    /// Columns whose loaded values the user may not update (column
    /// grants); a new row's cells stay editable.
    pub locked: Vec<usize>,
}

/// What Copy As SQL INSERT writes into: a table, as its tab or an
/// editable result knows it.
#[derive(Clone)]
pub struct InsertInto {
    pub dialect: Dialect,
    pub table: rt_core::TableRef,
    pub columns: Vec<rt_core::Column>,
}

/// The statement a revision failed at: its lines, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Failed {
    pub lines: Vec<crate::model::grid::revision::Target>,
    pub note: String,
}

/// What a new row's unset cell holds until the server fills in its
/// DEFAULT; and a loaded row's value where there is none.
static NULL: Value = Value::Null;

/// A grid row: one loaded, or a new one, drawn after them.
#[derive(Clone, Copy)]
enum GridRow<'a> {
    Loaded(&'a [Value]),
    New(u64),
}

/// What Set NULL, Set DEFAULT and Set Empty String stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Null,
    Default,
    Empty,
    /// A document's field removed (`$unset`).
    Missing,
}

/// Which editor is open, as [`DataGrid::editor`] reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    Line {
        invalid: bool,
    },
    Box {
        invalid: bool,
    },
    /// The line the keys are on.
    Menu {
        at: usize,
    },
    /// The pickable line the keys are on: 0 Load from File…, 1 Set NULL.
    Binary {
        at: usize,
    },
}

/// Where an editor is drawn: in its grid cell, or in the row detail
/// panel's field. Either way it stages into the one `ChangeSet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Cell,
    Detail,
}

/// The cell being edited.
struct Editing {
    place: Place,
    row: usize,
    /// Index into `data.columns`.
    col: usize,
    how: How,
    /// Text that can't be staged ("Not a number", "Not JSON: …").
    invalid: Option<Invalid>,
    /// The calendar under a date cell, open on the keys' day.
    calendar: Option<Date>,
    _events: Option<Subscription>,
}

impl Editing {
    /// A fresh edit of the cell (`row`, `col`), shown at `place`.
    fn new(
        place: Place,
        (row, col): (usize, usize),
        how: How,
        events: Option<Subscription>,
    ) -> Self {
        Editing {
            place,
            row,
            col,
            how,
            invalid: None,
            calendar: None,
            _events: events,
        }
    }
}

enum How {
    /// In the cell.
    Line(Entity<InputState>, Kind),
    /// In the box under the cell (a line break in the value, or JSON).
    Box(Entity<TextareaState>, Kind),
    /// The menu under the cell, and the line the keys are on.
    Menu(Vec<cell_edit::Choice>, usize),
    /// A binary cell's menu: the size line, and the
    /// pickable line the keys are on.
    Binary {
        size: String,
        nullable: bool,
        at: usize,
    },
}

/// The calendar: its icons, its ‹ › and a
/// day's cell, in px.
const CALENDAR_ICON: f32 = 14.;
/// A foreign-key cell's link mark.
const LINK_ICON: f32 = 12.;
const CALENDAR_ARROW: f32 = 24.;
const CALENDAR_DAY: (f32, f32) = (30., 24.);
/// An `XSmall` input's own left and right padding.
const INPUT_PADDING: f32 = 4.;
/// The multi-line box: at least this wide, and at most this many lines.
const BOX_MIN_WIDTH: f32 = 320.;
const BOX_LINES: usize = 8;
/// The tag under an editor ("Not a number", "Not JSON: …", a file not
/// loaded): its height.
const TAG_HEIGHT: f32 = 22.;

pub struct DataGrid {
    data: GridData,
    selection: Selection,
    layout: Layout,
    /// The shown columns, left to right, as indices into `data.columns`.
    view: Vec<usize>,
    /// Each column's width measured from the first page.
    measured: Vec<f32>,
    /// The table's focus, for the header menu's actions.
    focus: Option<FocusHandle>,
    on_layout: Option<OnLayout>,
    /// The sort the rows came in, for the headers' arrows.
    sort: Vec<SortKey>,
    /// Set when the rows are a table's and it has a row key.
    editable: Option<Editable>,
    /// The table its rows are, for Copy As SQL INSERT.
    insert_into: Option<InsertInto>,
    editing: Option<Editing>,
    /// A file Load from File… didn't load, told under its cell until the
    /// next key or click: (row, column, message).
    notice: Option<(usize, usize, &'static str)>,
    /// The revision lines' numbers on this page, worked out when first
    /// drawn after a change.
    marks: std::cell::RefCell<Option<Rc<Marks>>>,
    /// `lines`, by table name, until the changes change (with `marks`):
    /// the workspace asks every frame.
    lines: std::cell::RefCell<Option<(String, Rc<Vec<crate::model::grid::revision::Line>>)>>,
    /// The grid's width at the last paint (`grid`).
    width: std::cell::Cell<f32>,
    /// A cell took the press the row sees next: the row leaves it alone.
    cell_pressed: bool,
    /// The header cells drawn since `take_drawn_headers` (tests).
    drawn_headers: std::cell::RefCell<Vec<usize>>,
    /// The lines of the statement a revision failed at, until a line
    /// changes.
    failed: Option<Failed>,
    /// Where this frame drew a cloud's cell or row; the overlay painted
    /// after the table draws the clouds, which overhang their cells.
    clouds: Rc<std::cell::RefCell<Vec<Cloud>>>,
}

/// The page's revision lines: (row, column) → number for changed cells,
/// row → number for rows to delete or insert.
#[derive(Default)]
struct Marks {
    cells: std::collections::HashMap<(usize, usize), usize>,
    rows: std::collections::HashMap<usize, usize>,
    /// The failed statement's rows (`is_failed_row`), found once.
    failed: std::collections::HashSet<usize>,
}

/// A part of a cloud this frame: one cell's bounds, or a part of a row's.
#[derive(Clone, Copy)]
struct Cloud {
    bounds: Bounds<Pixels>,
    /// The row, when the cloud goes round the whole row.
    row: Option<usize>,
}

impl DataGrid {
    /// The table's state, which the view keeps and draws with [`grid`]:
    /// widths measured from the first page, then the user's `layout`.
    pub fn state(
        data: GridData,
        layout: Layout,
        on_layout: Option<OnLayout>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<TableState<DataGrid>> {
        let measured = measure(&data, &null_text(cx), window);
        let view = layout.view(&data.columns);
        let state = cx.new(|cx| {
            TableState::new(
                DataGrid {
                    data,
                    selection: Selection::default(),
                    layout,
                    view,
                    measured,
                    focus: None,
                    on_layout,
                    sort: Vec::new(),
                    editable: None,
                    insert_into: None,
                    editing: None,
                    notice: None,
                    marks: Default::default(),
                    lines: Default::default(),
                    width: Default::default(),
                    cell_pressed: false,
                    drawn_headers: Default::default(),
                    failed: None,
                    clouds: Default::default(),
                },
                window,
                cx,
            )
            .col_resizable(true)
            .col_movable(true)
            // The grid keeps its own selection (`Selection`); the table's
            // row selection painted a second one nothing read.
            .row_selectable(false)
        });
        state.update(cx, |s, cx| {
            s.delegate_mut().focus = Some(s.focus_handle(cx));
            cx.subscribe_self(|s: &mut TableState<DataGrid>, e: &TableEvent, cx| {
                if let TableEvent::ColumnWidthsChanged(widths) = e {
                    s.delegate_mut().widths_changed(widths, cx);
                }
            })
            .detach();
        });
        state
    }

    pub fn data(&self) -> &GridData {
        &self.data
    }

    /// The sort the rows shown came in.
    pub fn sort(&self) -> &[SortKey] {
        &self.sort
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The shown columns' names, left to right.
    pub fn shown(&self) -> Vec<&str> {
        self.view
            .iter()
            .filter_map(|&i| self.data.columns.get(i))
            .map(|c| c.name.as_str())
            .collect()
    }

    /// The active cell as (row, index into `data().columns`), once
    /// something is selected.
    pub fn active_cell(&self) -> Option<(usize, usize)> {
        let at = self.selection.active;
        let (i, _) = self.shown_column(at.col + 1)?;
        (self.selection.any && at.row < self.row_count()).then_some((at.row, i))
    }

    /// The selected cells: the shown columns' indices into
    /// `data().columns`, in shown order, and the rows' values for them.
    /// `None` when nothing is selected.
    fn selected(&self) -> Option<(Vec<usize>, Vec<Vec<Value>>)> {
        let (rows, cols) = self.selection.bounds(self.row_count(), self.view.len())?;
        let at: Vec<usize> = self.view[cols].to_vec();
        let picked = rows
            .map(|row| {
                at.iter()
                    .map(|&i| self.value(row, i).cloned().unwrap_or(Value::Null))
                    .collect()
            })
            .collect();
        Some((at, picked))
    }

    /// The selection as TSV: shown columns in
    /// shown order, no header. `None` when nothing is selected.
    pub fn selection_tsv(&self) -> Option<String> {
        let (_, rows) = self.selected()?;
        let mut out = Vec::new();
        rt_service::formats::tsv(&mut out, &[], false, &rows).ok()?;
        String::from_utf8(out).ok()
    }

    /// The selection as Copy As writes it:
    /// with its column names, as Export writes the same rows. `None` when
    /// nothing is selected, or for SQL INSERT when the rows aren't one
    /// table's.
    pub fn selection_as(
        &self,
        format: crate::model::transfer::export::CopyFormat,
    ) -> Option<String> {
        use crate::model::transfer::export::CopyFormat as F;
        use rt_service::formats::{CsvOptions, Format, InsertOptions};
        let (at, rows) = self.selected()?;
        let columns: Vec<rt_core::ColumnMeta> = at
            .iter()
            .filter_map(|&i| self.data.columns.get(i))
            .map(|c| rt_core::ColumnMeta {
                name: c.name.clone(),
                ty: rt_core::ColumnType {
                    engine_name: c.hint.clone(),
                    category: c.category,
                },
                origin: None,
                nullable: None,
            })
            .collect();
        let (format, insert) = match format {
            F::Markdown => {
                let mut out = Vec::new();
                rt_service::formats::markdown(&mut out, &columns, &rows).ok()?;
                return String::from_utf8(out).ok();
            }
            F::Csv => (Format::Csv(CsvOptions::default()), None),
            F::Json => (Format::Json, None),
            F::Insert => {
                let into = self.insert_into.clone()?;
                let format = Format::Insert(InsertOptions {
                    table: into.table,
                    batch: crate::model::transfer::export::INSERT_BATCH,
                    create_table: false,
                });
                (format, Some((into.dialect, into.columns)))
            }
        };
        rt_service::formats::copy(format, columns.into(), &rows, insert).ok()
    }

    /// Whether Copy As SQL INSERT can write these rows.
    pub fn can_insert(&self) -> bool {
        self.insert_into.is_some()
    }

    /// The column shown at table column `ix` (0 is the gutter).
    fn shown_column(&self, ix: usize) -> Option<(usize, &GridColumn)> {
        let i = *self.view.get(ix.checked_sub(1)?)?;
        Some((i, self.data.columns.get(i)?))
    }

    fn width(&self, i: usize) -> f32 {
        let measured = self.measured.get(i).copied().unwrap_or(grid::MEASURED_MIN);
        self.data
            .columns
            .get(i)
            .map_or(measured, |c| self.layout.width(c, measured))
    }

    fn changed(&mut self, cx: &mut App) {
        self.view = self.layout.view(&self.data.columns);
        // A hidden column can take the selection's place with it.
        let rows = self.row_count();
        self.selection.fit(rows, self.view.len());
        if let Some(f) = self.on_layout.clone() {
            f(&self.layout, cx);
        }
    }

    /// A drag on a header's edge (or a double-click): widths that differ
    /// from the measured ones are the user's.
    fn widths_changed(&mut self, widths: &[Pixels], cx: &mut App) {
        let mut changed = false;
        for (ix, w) in widths.iter().enumerate().skip(1) {
            let Some(&i) = self.view.get(ix - 1) else {
                continue;
            };
            let w = f32::from(*w);
            if (self.width(i) - w).abs() >= 0.5 {
                let name = self.data.columns[i].name.clone();
                self.layout.set_width(&name, w);
                changed = true;
            }
        }
        if changed {
            self.changed(cx);
        }
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// The tab's pending edits, when the grid is editable.
    /// The pending revision's lines, numbered from 1 in this order,
    /// for `table`.
    pub fn lines(&self, table: &str) -> Rc<Vec<crate::model::grid::revision::Line>> {
        if let Some((t, lines)) = self.lines.borrow().as_ref()
            && t == table
        {
            return lines.clone();
        }
        let lines = Rc::new(match &self.editable {
            Some(e) => {
                let names: Vec<String> = self.data.columns.iter().map(|c| c.name.clone()).collect();
                crate::model::grid::revision::lines(&e.changes, &names, table)
            }
            None => Vec::new(),
        });
        *self.lines.borrow_mut() = Some((table.to_string(), lines.clone()));
        lines
    }

    /// The changes, the rows or the failure changed: line numbers and
    /// lines are made again when next asked.
    fn forget_marks(&self) {
        self.marks.take();
        self.lines.take();
    }

    /// The changes were edited: line numbers are made again, and the last
    /// failure (it was about the old changes) is cleared.
    fn changes_changed(&mut self) {
        self.forget_marks();
        self.failed = None;
    }

    /// Rows were dropped: the active cell moves up onto the last row.
    fn clamp_active(&mut self) {
        let last = self.row_count().saturating_sub(1);
        let at = self.selection.active;
        if at.row > last {
            self.selection.click_cell(
                Pos {
                    row: last,
                    col: at.col,
                },
                false,
            );
        }
    }

    /// Where a line is on this page: (row, Some(column)) for a cell,
    /// (row, None) for a whole row; `None` when it isn't on the page.
    pub fn line_at(
        &self,
        target: &crate::model::grid::revision::Target,
    ) -> Option<(usize, Option<usize>)> {
        use crate::model::grid::revision::Target;
        let e = self.editable.as_ref()?;
        let key = e.changes.key();
        let find = |loaded: &[Value]| {
            self.data.rows.iter().position(|r| {
                key.iter()
                    .all(|&k| r.get(k).is_some() && r.get(k) == loaded.get(k))
            })
        };
        match target {
            Target::Cell { row, column } => Some((find(row)?, Some(*column))),
            Target::Delete { row } => Some((find(row)?, None)),
            Target::Insert { id } => {
                let at = e.changes.inserts().iter().position(|n| n.id == *id)?;
                Some((self.data.rows.len() + at, None))
            }
        }
    }

    /// Cell (row, column) as a line would name it: found again by its
    /// key after the rows change (`line_at`).
    pub(crate) fn cell_target(
        &self,
        row: usize,
        column: usize,
    ) -> Option<crate::model::grid::revision::Target> {
        use crate::model::grid::revision::Target;
        Some(match self.row(row)? {
            GridRow::Loaded(r) => Target::Cell {
                row: r.to_vec(),
                column,
            },
            GridRow::New(id) => Target::Insert { id },
        })
    }

    fn marks(&self) -> Rc<Marks> {
        if let Some(m) = self.marks.borrow().as_ref() {
            return m.clone();
        }
        let mut m = Marks::default();
        // The targets don't depend on the table's name: any cached lines do.
        let cached = self.lines.borrow().as_ref().map(|(t, _)| t.clone());
        for (n, line) in self
            .lines(cached.as_deref().unwrap_or(""))
            .iter()
            .enumerate()
        {
            match self.line_at(&line.target) {
                Some((row, Some(col))) => {
                    m.cells.insert((row, col), n + 1);
                }
                Some((row, None)) => {
                    m.rows.insert(row, n + 1);
                }
                None => {}
            }
        }
        if let Some(f) = &self.failed {
            m.failed = f
                .lines
                .iter()
                .filter_map(|t| Some(self.line_at(t)?.0))
                .collect();
        }
        let m = Rc::new(m);
        *self.marks.borrow_mut() = Some(m.clone());
        m
    }

    /// The number of the line on a cell (column `Some`) or a whole row.
    /// The row gutter's width: 46px, or wider when the last row's number
    /// needs it (a result past 99,999 rows showed "00000" for 200,000).
    /// Figures are tabular, so the digit count says it.
    /// The header cells drawn since the last call, by column (tests).
    pub fn take_drawn_headers(&self) -> Vec<usize> {
        self.drawn_headers.take()
    }

    pub fn gutter_width(&self, cx: &App) -> f32 {
        let digits = self.row_count().max(1).ilog10() + 1;
        if digits <= 5 {
            return metrics::GUTTER;
        }
        let ts = cx.text_system();
        // Bold, as a selected row's number is.
        let font = ts.resolve_font(&fonts::ui(FontWeight::BOLD));
        let digit = ts
            .advance(font, px(type_scale::META), '0')
            .map(|s| f32::from(s.width))
            .unwrap_or(type_scale::META);
        // The number's right padding, and as much on its left.
        (digit * digits as f32 + 2. * metrics::SPACE[2])
            .ceil()
            .max(metrics::GUTTER)
    }

    pub fn line_number(&self, row: usize, col: Option<usize>) -> Option<usize> {
        let m = self.marks();
        match col {
            Some(c) => m.cells.get(&(row, c)).copied(),
            None => m.rows.get(&row).copied(),
        }
    }

    /// The failed statement's lines and why, while marked.
    pub fn failed(&self) -> Option<&Failed> {
        self.failed.as_ref()
    }

    /// Whether grid row `row` is the failed statement's row.
    pub fn is_failed_row(&self, row: usize) -> bool {
        // Per cell drawn: the rows are found once, with the marks (this
        // scanned every row per cell).
        self.failed.is_some() && self.marks().failed.contains(&row)
    }

    /// What issuing the revision needs: the table's columns in the grid's
    /// order and the pending changes. `None`: the page can't be edited, or
    /// shows a column the table doesn't have.
    pub fn revision(&self) -> Option<(Vec<rt_core::Column>, ChangeSet)> {
        let e = self.editable.as_ref()?;
        let columns = e.columns.iter().cloned().collect::<Option<Vec<_>>>()?;
        Some((columns, e.changes.clone()))
    }

    /// The row key's column names, in key order.
    pub fn key_names(&self) -> Vec<String> {
        let Some(e) = &self.editable else {
            return Vec::new();
        };
        e.changes
            .key()
            .iter()
            .filter_map(|&i| self.data.columns.get(i).map(|c| c.name.clone()))
            .collect()
    }

    /// The table the rows come from, when they can be edited.
    pub fn editable(&self) -> Option<&Editable> {
        self.editable.as_ref()
    }

    pub fn changes(&self) -> Option<&ChangeSet> {
        self.editable.as_ref().map(|e| &e.changes)
    }

    /// Whether a cell editor is open.
    /// Whether these rows are an editable table's (it has a row key).
    pub fn is_editable(&self) -> bool {
        self.editable.is_some()
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// The open editor: its cell (row, index into `data().columns`) and kind.
    pub fn editor(&self) -> Option<(usize, usize, Opened)> {
        let e = self.editing.as_ref()?;
        let invalid = e.invalid.is_some();
        let opened = match &e.how {
            How::Line(..) => Opened::Line { invalid },
            How::Box(..) => Opened::Box { invalid },
            How::Menu(_, at) => Opened::Menu { at: *at },
            How::Binary { at, .. } => Opened::Binary { at: *at },
        };
        Some((e.row, e.col, opened))
    }

    /// The day the open calendar's keys are on.
    pub fn calendar(&self) -> Option<Date> {
        self.editing.as_ref()?.calendar
    }

    /// What the tag under the editor says ("Not a number", "Not JSON: …"),
    /// or under a cell whose file didn't load.
    pub fn tag(&self) -> Option<String> {
        if let Some(e) = &self.editing {
            return e.invalid.map(|i| i.message());
        }
        self.notice.map(|(_, _, m)| m.to_string())
    }

    /// The column whose row detail field has the open editor.
    pub fn detail_column(&self) -> Option<usize> {
        let e = self.editing.as_ref()?;
        (e.place == Place::Detail).then_some(e.col)
    }

    /// Where the open editor is drawn.
    pub fn editor_place(&self) -> Option<Place> {
        Some(self.editing.as_ref()?.place)
    }

    /// The loaded rows and then the new ones.
    pub fn row_count(&self) -> usize {
        self.data.rows.len()
            + self
                .editable
                .as_ref()
                .map_or(0, |e| e.changes.inserts().len())
    }

    fn row(&self, row: usize) -> Option<GridRow<'_>> {
        if let Some(r) = self.data.rows.get(row) {
            return Some(GridRow::Loaded(r));
        }
        let new = self.editable.as_ref()?.changes.inserts();
        new.get(row - self.data.rows.len())
            .map(|n| GridRow::New(n.id))
    }

    /// Whether `row` is a new row, to be inserted.
    pub fn is_new(&self, row: usize) -> bool {
        matches!(self.row(row), Some(GridRow::New(_)))
    }

    /// Whether `row` is a loaded row marked for deletion.
    pub fn is_deleted(&self, row: usize) -> bool {
        match (self.row(row), &self.editable) {
            (Some(GridRow::Loaded(r)), Some(e)) => e.changes.is_deleted(r),
            _ => false,
        }
    }

    /// Whether a cell holds DEFAULT: a new row's cell not given a value,
    /// or a loaded row's set to it.
    pub fn is_default(&self, row: usize, i: usize) -> bool {
        let Some(e) = &self.editable else {
            return false;
        };
        match self.row(row) {
            Some(GridRow::Loaded(r)) => e.changes.is_default(r, i),
            Some(GridRow::New(id)) => e.changes.new_cell(id, i).is_none(),
            None => false,
        }
    }

    /// What a cell shows: its staged edit, else the value as loaded (NULL
    /// for a DEFAULT, which is drawn as such).
    pub fn value(&self, row: usize, i: usize) -> Option<&Value> {
        match self.row(row)? {
            GridRow::Loaded(loaded) if self.is_default(row, i) => loaded.get(i).map(|_| &NULL),
            GridRow::Loaded(loaded) => self.staged(row, i).or_else(|| loaded.get(i)),
            GridRow::New(_) => {
                (i < self.data.columns.len()).then(|| self.staged(row, i).unwrap_or(&NULL))
            }
        }
    }

    /// The value a cell was loaded with (NULL in a new row).
    fn loaded_value(&self, row: usize, i: usize) -> Option<&Value> {
        match self.row(row)? {
            GridRow::Loaded(loaded) => loaded.get(i),
            GridRow::New(_) => (i < self.data.columns.len()).then_some(&NULL),
        }
    }

    /// Whether a cell (row, index into `data().columns`) gets an editor
    /// (`cell_edit::editor`): the rows are an editable table's, the row
    /// isn't marked for deletion, and its column's type has one.
    pub fn can_edit(&self, row: usize, i: usize) -> bool {
        let Some(e) = &self.editable else {
            return false;
        };
        let (Some(Some(column)), Some(value), Some(was)) = (
            e.columns.get(i),
            self.value(row, i),
            self.loaded_value(row, i),
        ) else {
            return false;
        };
        !self.is_deleted(row)
            && !self.is_locked(row, i)
            && cell_edit::editor(e.dialect.as_ref(), column, value, was).is_some()
    }

    /// Whether cell (row, i) is a loaded row's in a column the user may
    /// not update.
    fn is_locked(&self, row: usize, i: usize) -> bool {
        self.editable
            .as_ref()
            .is_some_and(|e| e.locked.contains(&i))
            && matches!(self.row(row), Some(GridRow::Loaded(_)))
    }

    /// Whether `fill` can go in a cell:
    /// NULL where the column takes it, an empty string in text, DEFAULT
    /// anywhere but a computed column (and on SQLite only in a new row).
    pub fn can_fill(&self, row: usize, i: usize, fill: Fill) -> bool {
        let (Some(e), Some(r)) = (&self.editable, self.row(row)) else {
            return false;
        };
        let Some(Some(column)) = e.columns.get(i) else {
            return false;
        };
        if column.generated
            || self.is_locked(row, i)
            || self.is_deleted(row)
            || matches!(self.value(row, i), Some(Value::Truncated { .. }))
        {
            return false;
        }
        let new = matches!(r, GridRow::New(_));
        match (fill, &e.dialect) {
            // Any field of a document can hold null.
            (Fill::Null, d) => column.nullable || d.is_none(),
            (Fill::Empty, _) => column.ty.category == rt_core::TypeCategory::Text,
            (Fill::Default, Some(d)) => new || d.update_default,
            (Fill::Default, None) => false,
            (Fill::Missing, None) => !matches!(self.value(row, i), Some(Value::Missing) | None),
            (Fill::Missing, Some(_)) => false,
        }
    }

    /// The selected cells (or the active cell) as (row, index into
    /// `data.columns`), row by row.
    fn selected_cells(&self) -> Vec<(usize, usize)> {
        let Some((rows, cols)) = self.selection.bounds(self.row_count(), self.view.len()) else {
            return Vec::new();
        };
        let at: Vec<usize> = self.view[cols].to_vec();
        rows.flat_map(|r| at.iter().map(move |&i| (r, i))).collect()
    }

    /// The selected rows (or the active cell's row).
    fn selected_rows(&self) -> std::ops::RangeInclusive<usize> {
        match self.selection.bounds(self.row_count(), self.view.len()) {
            Some((rows, _)) => rows,
            #[allow(clippy::reversed_empty_ranges)]
            None => 1..=0,
        }
    }

    /// Whether any selected cell can take `fill` (the context menu's
    /// entries are unavailable otherwise).
    pub fn any_fill(&self, fill: Fill) -> bool {
        self.selected_cells()
            .into_iter()
            .any(|(r, i)| self.can_fill(r, i, fill))
    }

    /// Whether every selected row is a loaded row marked for deletion
    /// (⌫ then restores them).
    pub fn all_deleted(&self) -> bool {
        let rows = self.selected_rows();
        !rows.is_empty() && rows.into_iter().all(|r| self.is_deleted(r))
    }

    /// The next column after (or before) `i`, in the table's order, whose
    /// cell in `row` can be edited.
    fn next_editable(&self, row: usize, i: usize, forward: bool) -> Option<usize> {
        let n = self.data.columns.len();
        let mut at = i;
        loop {
            at = if forward {
                at.checked_add(1).filter(|&a| a < n)?
            } else {
                at.checked_sub(1)?
            };
            if self.can_edit(row, at) {
                return Some(at);
            }
        }
    }

    /// The staged edit of a cell, if any.
    pub fn staged(&self, row: usize, i: usize) -> Option<&Value> {
        let changes = &self.editable.as_ref()?.changes;
        match self.row(row)? {
            GridRow::Loaded(loaded) => changes.cell(loaded, i),
            GridRow::New(id) => changes.new_cell(id, i),
        }
    }

    /// Stages `value` for a cell (`None`: DEFAULT). A row marked for
    /// deletion can't take one, and none can be by the time an editor
    /// opens on it.
    fn stage_cell(&mut self, row: usize, i: usize, value: Option<Value>) {
        let at = match self.row(row) {
            Some(GridRow::Loaded(r)) => Ok(r.to_vec()),
            Some(GridRow::New(id)) => Err(id),
            None => return,
        };
        self.changes_changed();
        let Some(e) = self.editable.as_mut() else {
            return;
        };
        let done = match (at, value) {
            (Ok(loaded), Some(v)) => e.changes.edit(&loaded, i, v),
            (Ok(loaded), None) => e.changes.set_default(&loaded, i),
            (Err(id), v) => e.changes.edit_new(id, i, v),
        };
        if let Err(refused) = done {
            tracing::warn!("edit not staged: {refused:?}");
        }
    }

    fn stage(&mut self, row: usize, i: usize, value: Value) {
        self.stage_cell(row, i, Some(value));
    }

    /// Set NULL, Set DEFAULT or Set Empty String on the selected cells
    /// that can take it.
    pub fn fill(&mut self, fill: Fill) {
        for (r, i) in self.selected_cells() {
            if self.can_fill(r, i, fill) {
                self.stage_cell(
                    r,
                    i,
                    match fill {
                        Fill::Null => Some(Value::Null),
                        Fill::Empty => Some(Value::text("")),
                        Fill::Default => None,
                        // A new document's field is left out: unset.
                        Fill::Missing if matches!(self.row(r), Some(GridRow::New(_))) => None,
                        Fill::Missing => Some(Value::Missing),
                    },
                );
            }
        }
    }

    /// Insert Row: a new row after the others, its first shown cell
    /// active.
    pub fn insert_row(&mut self) {
        self.changes_changed();
        let Some(e) = self.editable.as_mut() else {
            return;
        };
        e.changes.insert();
        let row = self.row_count() - 1;
        self.selection.click_cell(Pos { row, col: 0 }, false);
    }

    /// Duplicate Row: a new row per selected row with its values but the
    /// key's and computed or identity columns'. A value cut for display
    /// stays DEFAULT, and the tag under it says so.
    pub fn duplicate_rows(&mut self) {
        let Some(e) = &self.editable else {
            return;
        };
        let key = e.changes.key().to_vec();
        let mut copies = Vec::new();
        let mut cut = None;
        for r in self.selected_rows() {
            if self.row(r).is_none() || self.is_deleted(r) {
                continue;
            }
            let mut cells = std::collections::BTreeMap::new();
            for (i, column) in e.columns.iter().enumerate() {
                let Some(column) = column else { continue };
                if key.contains(&i)
                    || column.generated
                    || column.identity.is_some()
                    || self.is_default(r, i)
                {
                    continue;
                }
                match self.value(r, i) {
                    Some(Value::Truncated { .. }) => cut = cut.or(Some((copies.len(), i))),
                    Some(v) => {
                        cells.insert(i, v.clone());
                    }
                    None => {}
                }
            }
            copies.push(cells);
        }
        let first = self.row_count();
        self.changes_changed();
        let Some(e) = self.editable.as_mut() else {
            return;
        };
        let n = copies.len();
        for cells in copies {
            e.changes.insert_with(cells);
        }
        if n > 0 {
            self.selection.click_row(first, false);
            self.selection.click_row(first + n - 1, true);
        }
        if let Some((k, i)) = cut {
            self.notice = Some((first + k, i, "Too long to copy: left as DEFAULT"));
        }
    }

    /// Delete Row: marks the selected loaded rows and drops the new ones;
    /// when they are all marked already, unmarks them.
    pub fn delete_rows(&mut self) {
        let restore = self.all_deleted();
        let rows: Vec<GridRow<'_>> = self.selected_rows().filter_map(|r| self.row(r)).collect();
        let (loaded, new): (Vec<Vec<Value>>, Vec<u64>) =
            rows.into_iter()
                .fold((Vec::new(), Vec::new()), |(mut l, mut n), r| {
                    match r {
                        GridRow::Loaded(v) => l.push(v.to_vec()),
                        GridRow::New(id) => n.push(id),
                    }
                    (l, n)
                });
        self.changes_changed();
        let Some(e) = self.editable.as_mut() else {
            return;
        };
        for row in &loaded {
            if restore {
                e.changes.undelete(row);
            } else if let Err(refused) = e.changes.delete(row) {
                tracing::warn!("row not marked: {refused:?}");
            }
        }
        for id in new {
            e.changes.delete_new(id);
        }
        // Dropped new rows may leave the selection past the end.
        self.clamp_active();
    }

    pub fn selection_mut(&mut self) -> &mut Selection {
        &mut self.selection
    }
}

/// A delta's inset from its cell's top right, and the room a clouded
/// cell keeps for it.
const DELTA_INSET: f32 = 5.;
const DELTA_ROOM: f32 = 26.;

/// Notes where this frame draws a cloud's cell (`row: None`) or a part of
/// row `row`'s cloud, for [`clouds`] to draw.
fn cloud_part(sink: Rc<std::cell::RefCell<Vec<Cloud>>>, row: Option<usize>) -> impl IntoElement {
    canvas(
        move |bounds, _, _| sink.borrow_mut().push(Cloud { bounds, row }),
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// The clouds noted this frame, drawn over the table so they overhang
/// their cells, kept below the header (and a cell's right of the gutter).
fn clouds(state: &Entity<TableState<DataGrid>>) -> impl IntoElement {
    let state = state.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let sink = state.read(cx).delegate().clouds.clone();
            let gutter = state.read(cx).delegate().gutter_width(cx);
            let parts = std::mem::take(&mut *sink.borrow_mut());
            let ink = color(Theme::get(cx).palette().rev);
            let body = Bounds::from_corners(
                point(bounds.left(), bounds.top() + px(metrics::GRID_HEADER)),
                bounds.bottom_right(),
            );
            let right_of_gutter = Bounds::from_corners(
                point(body.left() + px(gutter), body.top()),
                body.bottom_right(),
            );
            // A row's parts make one cloud round the row.
            let mut rows: Vec<(usize, Bounds<Pixels>)> = Vec::new();
            for part in parts {
                match part.row {
                    None => window.with_content_mask(
                        Some(ContentMask {
                            bounds: right_of_gutter,
                        }),
                        |window| {
                            if let Some(path) = crate::components::cloud(part.bounds) {
                                window.paint_path(path, ink);
                            }
                        },
                    ),
                    Some(r) => match rows.iter_mut().find(|(at, _)| *at == r) {
                        Some((_, b)) => *b = b.union(&part.bounds),
                        None => rows.push((r, part.bounds)),
                    },
                }
            }
            window.with_content_mask(Some(ContentMask { bounds: body }), |window| {
                for (_, b) in rows {
                    if let Some(path) = crate::components::cloud(b) {
                        window.paint_path(path, ink);
                    }
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Not editable any more (safe mode Read only): pending lines go.
pub fn set_read_only(state: &Entity<TableState<DataGrid>>, cx: &mut App) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        d.editable = None;
        d.editing = None;
        d.changes_changed();
        cx.notify();
    });
}

/// Marks the lines a revision failed at.
pub fn set_failed(state: &Entity<TableState<DataGrid>>, failed: Failed, cx: &mut App) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        d.failed = Some(failed);
        d.forget_marks();
        cx.notify();
    });
}

/// Drops every pending change (the guard's Discard).
/// Stages what the open cell editor holds, as leaving it would: a revision
/// about to be read includes it. Text that isn't valid stays in the
/// editor, unstaged.
pub fn stage_open_edit(state: &Entity<TableState<DataGrid>>, window: &mut Window, cx: &mut App) {
    state.update(cx, |s, cx| {
        if s.delegate().is_editing() {
            finish(s, None, window, cx);
        }
    });
}

/// `issued` committed: its changes leave the grid, and those staged since
/// stay (`ChangeSet::after_issued`). The marks of what was sent go.
pub fn issued(state: &Entity<TableState<DataGrid>>, issued: &ChangeSet, cx: &mut App) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        d.notice = None;
        d.changes_changed();
        if let Some(e) = d.editable.as_mut() {
            e.changes = e.changes.after_issued(issued);
        }
        cx.notify();
    });
}

pub fn discard(state: &Entity<TableState<DataGrid>>, cx: &mut App) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        d.editing = None;
        d.notice = None;
        d.changes_changed();
        if let Some(e) = d.editable.as_mut() {
            e.changes = ChangeSet::new(e.changes.key().to_vec());
        }
        d.clamp_active();
        cx.notify();
    });
}

/// Selects revision line `target`'s cell (or row) when it is on the page.
pub fn select_line(
    state: &Entity<TableState<DataGrid>>,
    target: &crate::model::grid::revision::Target,
    cx: &mut App,
) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        match d.line_at(target) {
            Some((row, Some(i))) => {
                if let Some(col) = d.view.iter().position(|&v| v == i) {
                    d.selection.click_cell(Pos { row, col }, false);
                }
            }
            Some((row, None)) => d.selection.click_row(row, false),
            None => return,
        }
        reveal(s, cx);
        cx.notify();
    });
}

/// A row action as an action
/// handler: stages any open edit first, then `f`.
fn row_action<A: Action>(
    state: &Entity<TableState<DataGrid>>,
    f: impl Fn(&mut DataGrid) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let state = state.clone();
    move |_, window, cx| {
        state.update(cx, |s, cx| {
            if s.delegate().editable.is_none() || !leave_editor(s, None, window, cx) {
                return;
            }
            s.delegate_mut().notice = None;
            f(s.delegate_mut());
            reveal(s, cx);
            s.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
    }
}

/// Moves the selection by a key and scrolls the active cell into view;
/// with a menu open, ↑ and ↓ move in the menu instead.
pub fn key(state: &Entity<TableState<DataGrid>>, to: Move, extend: bool, cx: &mut App) {
    state.update(cx, |s, cx| {
        s.delegate_mut().notice = None;
        let lines = match &s.delegate().editing {
            Some(Editing {
                how: How::Menu(choices, _),
                ..
            }) => choices.len(),
            Some(Editing {
                how: How::Binary { nullable, .. },
                ..
            }) => 1 + usize::from(*nullable),
            _ => 0,
        };
        match &mut s.delegate_mut().editing {
            Some(Editing {
                how: How::Menu(_, at) | How::Binary { at, .. },
                ..
            }) => {
                match to {
                    Move::Up => *at = at.saturating_sub(1),
                    Move::Down => *at = (*at + 1).min(lines.saturating_sub(1)),
                    _ => {}
                }
                cx.notify();
                return;
            }
            Some(_) => return,
            None => {}
        }
        move_by(s, to, extend, cx);
    });
}

/// Moves (or with `extend`, grows) the selection by a key, a page being
/// the rows in view, and scrolls to it.
fn move_by(
    s: &mut TableState<DataGrid>,
    to: Move,
    extend: bool,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let rows = s.delegate().row_count();
    let cols = s.delegate().view.len();
    let page = s.visible_range().rows().len().saturating_sub(1);
    s.delegate_mut().selection.key(to, extend, rows, cols, page);
    reveal(s, cx);
}

/// Changes the selection some other way (⇧Space, ⌃Space, ⌘A, Esc, tests).
pub fn select(state: &Entity<TableState<DataGrid>>, cx: &mut App, f: impl FnOnce(&mut Selection)) {
    state.update(cx, |s, cx| {
        f(&mut s.delegate_mut().selection);
        reveal(s, cx);
    });
}

fn reveal(s: &mut TableState<DataGrid>, cx: &mut Context<TableState<DataGrid>>) {
    let sel = s.delegate().selection;
    if sel.any {
        s.vertical_scroll_handle
            .scroll_to_item(sel.active.row, ScrollStrategy::Nearest);
        // The gutter is the table's column 0.
        s.scroll_to_col(sel.active.col + 1, cx);
    }
    cx.notify();
}

/// Keys go to the grid once it has focus (a click in it gives it focus).
pub fn focus(state: &Entity<TableState<DataGrid>>, window: &mut Window, cx: &mut App) {
    state.read(cx).focus_handle(cx).focus(window, cx);
}

/// The grid with its keys: the table's own
/// arrows, Page Up/Down, Home/End and Esc move our selection instead.
pub fn grid(state: &Entity<TableState<DataGrid>>) -> impl IntoElement {
    use gpui_kit::base::ElementExt as _;
    use gpui_kit::base::actions::{
        Cancel, SelectDown, SelectFirst, SelectLast, SelectNextColumn, SelectPageDown,
        SelectPageUp, SelectPrevColumn, SelectUp,
    };
    fn take<A: Action>(d: Div, state: &Entity<TableState<DataGrid>>, to: Move) -> Div {
        let state = state.clone();
        d.capture_action(move |_: &A, _, cx| {
            key(&state, to, false, cx);
            cx.stop_propagation();
        })
    }
    /// `f` on action `A`, with its own handle on the grid.
    fn on<A: Action>(
        d: Div,
        state: &Entity<TableState<DataGrid>>,
        f: impl Fn(&A, &Entity<TableState<DataGrid>>, &mut Window, &mut App) + 'static,
    ) -> Div {
        let state = state.clone();
        d.on_action(move |a: &A, window, cx| f(a, &state, window, cx))
    }
    fn copy(text: Option<String>, cx: &mut App) {
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }
    // The table culls its header to the columns in view by the width it
    // had at its last paint, and asks for no new frame when that width
    // changes: a grid widened by nothing else (the revision panel closing)
    // kept its last header cells blank. One more frame then:
    // asked for once this one is drawn, since `refresh` does nothing while
    // the window draws (the frame was never asked for).
    let watched = state.clone();
    let mut d = div()
        .size_full()
        .key_context(GRID)
        .on_prepaint(move |bounds, window, cx| {
            let width = f32::from(bounds.size.width);
            if watched.read(cx).delegate().width.replace(width) != width {
                // The table is drawn inside the view, not as one: notifying
                // it draws nothing; the window draws once more.
                window.on_next_frame(|window, _| window.refresh());
            }
        });
    d = take::<SelectUp>(d, state, Move::Up);
    d = take::<SelectDown>(d, state, Move::Down);
    d = take::<SelectPrevColumn>(d, state, Move::Left);
    d = take::<SelectNextColumn>(d, state, Move::Right);
    d = take::<SelectPageUp>(d, state, Move::PageUp);
    d = take::<SelectPageDown>(d, state, Move::PageDown);
    d = take::<SelectFirst>(d, state, Move::Top);
    d = take::<SelectLast>(d, state, Move::Bottom);
    let esc = state.clone();
    d = d.capture_action(move |_: &Cancel, window, cx| {
        if esc.read(cx).delegate().is_editing() {
            esc.update(cx, |s, cx| cancel(s, window, cx));
        } else {
            select(&esc, cx, Selection::collapse);
        }
        cx.stop_propagation();
    });
    d = on(d, state, |_: &EditCell, state, window, cx| {
        state.update(cx, |s, cx| match &s.delegate().editing {
            Some(Editing {
                how: How::Menu(_, at),
                ..
            }) => {
                let at = *at;
                pick(s, at, window, cx);
            }
            Some(Editing {
                how: How::Binary { at, .. },
                ..
            }) => {
                let at = *at;
                pick_binary(s, at, window, cx);
            }
            Some(_) => {}
            None => {
                s.delegate_mut().notice = None;
                begin(s, None, window, cx);
            }
        });
    });
    d = on(d, state, |a: &MoveSelection, s, _, cx| {
        key(s, a.to, a.extend, cx)
    });
    d = on(d, state, |_: &SelectGridRow, s, _, cx| {
        select(s, cx, Selection::select_row)
    });
    d = on(d, state, |_: &SelectGridColumn, s, _, cx| {
        select(s, cx, Selection::select_column)
    });
    d = on(d, state, |_: &SelectAllCells, s, _, cx| {
        select(s, cx, Selection::select_all)
    });
    d = on(d, state, |_: &CopyCells, s, _, cx| {
        copy(s.read(cx).delegate().selection_tsv(), cx)
    });
    d = on(d, state, |a: &CopyAs, s, _, cx| {
        copy(s.read(cx).delegate().selection_as(a.0), cx)
    });
    d = on(d, state, |a: &HideColumn, s, _, cx| {
        let column = a.column;
        relayout(s, cx, |l, cols| {
            // The last shown column stays.
            if let Some(c) = cols.get(column)
                && l.view(cols).len() > 1
            {
                l.hide(&c.name);
            }
        });
    });
    d = on(d, state, |_: &ShowAllColumns, s, _, cx| {
        relayout(s, cx, |l, _| l.show_all())
    });
    d = on(d, state, |_: &ResetColumns, s, _, cx| {
        relayout(s, cx, |l, _| *l = Layout::default())
    });
    // A typed character starts an edit with it (bindings, Space among
    // them, have had their turn).
    d.on_key_down({
        let state = state.clone();
        move |ev: &KeyDownEvent, window, cx| {
            let k = &ev.keystroke;
            let m = &k.modifiers;
            if m.platform || m.control || m.function {
                return;
            }
            let Some(text) = k
                .key_char
                .clone()
                .filter(|t| !t.chars().any(char::is_control))
            else {
                return;
            };
            let started = state.update(cx, |s, cx| {
                if s.delegate().is_editing() {
                    return false;
                }
                begin(s, Some(text), window, cx);
                s.delegate().is_editing()
            });
            // The character is in the editor already.
            if started {
                cx.stop_propagation();
            }
        }
    })
    .on_action(row_action::<InsertRow>(state, DataGrid::insert_row))
    .on_action(row_action::<DuplicateRow>(state, DataGrid::duplicate_rows))
    .on_action(row_action::<DeleteRow>(state, DataGrid::delete_rows))
    .on_action(row_action::<SetNull>(state, |d| d.fill(Fill::Null)))
    .on_action(row_action::<SetDefault>(state, |d| d.fill(Fill::Default)))
    .on_action(row_action::<SetEmptyString>(state, |d| d.fill(Fill::Empty)))
    .on_action(row_action::<RemoveField>(state, |d| d.fill(Fill::Missing)))
    .relative()
    // gpui-component gives every table's root the same id ("table"): this
    // one makes each grid's path its own, or two grids under one parent
    // (the Structure tab's sections) share accessibility node ids.
    .id(("grid", state.entity_id()))
    .child(table(state))
    .child(clouds(state))
}

/// New rows or columns for a grid already on screen: widths are measured
/// again; the user's layout stays.
pub fn set_data(
    state: &Entity<TableState<DataGrid>>,
    data: GridData,
    window: &mut Window,
    cx: &mut App,
) {
    let measured = measure(&data, &null_text(cx), window);
    state.update(cx, |s, cx| {
        // The rows it was on are going: what was typed stays staged (by
        // the row's key), unless it isn't a number.
        if s.delegate().is_editing() {
            finish(s, None, window, cx);
        }
        let d = s.delegate_mut();
        d.changes_changed();
        d.data = data;
        d.measured = measured;
        d.editing = None;
        d.notice = None;
        d.view = d.layout.view(&d.data.columns);
        // Fewer rows (a filter, the last page): a selection past them is
        // gone, so Delete or Set NULL can't land on a row nobody picked.
        let rows = d.row_count();
        d.selection.fit(rows, d.view.len());
        s.refresh(cx);
    });
}

/// Back to the first row: other rows are shown (another page, another
/// sort), so where the old ones were scrolled to means nothing.
pub fn scroll_to_top(state: &Entity<TableState<DataGrid>>, cx: &mut App) {
    state.update(cx, |s, cx| {
        s.vertical_scroll_handle
            .scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    });
}

/// More rows at the end, as a streamed result reads on; widths stay.
pub fn append_rows(state: &Entity<TableState<DataGrid>>, rows: Vec<Vec<Value>>, cx: &mut App) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        d.data.rows.extend(rows);
        // New rows' marks sit after the loaded rows: they moved.
        d.forget_marks();
        s.refresh(cx);
    });
}

/// The sort the rows shown came in (the headers' arrows).
pub fn set_sort(state: &Entity<TableState<DataGrid>>, sort: Vec<SortKey>, cx: &mut App) {
    state.update(cx, |s, cx| {
        s.delegate_mut().sort = sort;
        cx.notify();
    });
}

/// Changes the layout (hide, show all, reset), tells the owner and redraws.
fn relayout(
    state: &Entity<TableState<DataGrid>>,
    cx: &mut App,
    f: impl FnOnce(&mut Layout, &[GridColumn]),
) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        f(&mut d.layout, &d.data.columns);
        d.changed(cx);
        s.refresh(cx);
        cx.notify();
    });
}

/// How wide each column starts, measured with the grid's own fonts.
/// The word a NULL value shows as (Settings → NULL shown as).
fn null_text(cx: &App) -> SharedString {
    crate::storage::settings::current(cx)
        .null_text
        .clone()
        .into()
}

fn measure(data: &GridData, null: &str, window: &Window) -> Vec<f32> {
    let page = &data.rows[..data.rows.len().min(FIRST_PAGE)];
    let (header, cell) = measurers(window, null);
    grid::measure(&data.columns, page, header, cell)
}

/// The table's size: 26px rows.
const SIZE: gpui_kit::component::Size = gpui_kit::component::Size::XSmall;

/// The first page's rows, which widths are measured from.
const FIRST_PAGE: usize = 300;

fn text_width(window: &Window, text: &str, font: Font, size: f32) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .layout_line(text, px(size), &[run], None)
            .width,
    )
}

/// Measures a header (name, gap, hint) and a cell as drawn.
fn measurers<'a>(
    window: &'a Window,
    null: &'a str,
) -> (
    impl Fn(&GridColumn) -> f32 + 'a,
    impl Fn(&GridColumn, &Shown) -> f32 + 'a,
) {
    // The table keeps its own right padding in a header (room for a sort
    // icon) on top of ours.
    let sort_room = f32::from(SIZE.table_cell_padding().right);
    // And ours: the sort arrow and its position.
    let arrow_room = 2. * metrics::SPACE[1]
        + SORT_ARROW
        + text_width(
            window,
            "9",
            fonts::ui(FontWeight::BOLD),
            type_scale::BLOCK_LABEL,
        );
    let header = move |c: &GridColumn| {
        sort_room
            + arrow_room
            + text_width(
                window,
                &c.name,
                fonts::ui(FontWeight::BOLD),
                type_scale::GRID_HEADER,
            )
            + metrics::SPACE[1]
            + text_width(
                window,
                &c.hint,
                fonts::ui(FontWeight::NORMAL),
                type_scale::GRID_HEADER,
            )
    };
    let cell = move |c: &GridColumn, s: &Shown| {
        let weight = if c.key {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        };
        match s {
            Shown::Null => text_width(window, null, fonts::ui_italic(weight), type_scale::BODY),
            Shown::Missing => text_width(
                window,
                grid::MISSING,
                fonts::ui_italic(weight),
                type_scale::BODY,
            ),
            Shown::Text(runs) => {
                let text: String = runs.iter().map(|r| r.text.as_str()).collect();
                text_width(window, &text, fonts::ui(weight), type_scale::BODY)
            }
        }
    };
    (header, cell)
}

/// The grid element: 26px rows, a 30px header.
pub fn table(state: &Entity<TableState<DataGrid>>) -> DataTable<DataGrid> {
    DataTable::new(state)
        .with_size(SIZE)
        .header_row_height(px(metrics::GRID_HEADER))
        .stripe(false)
}
