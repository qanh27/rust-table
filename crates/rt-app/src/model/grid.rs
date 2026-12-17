//! The data grid's reading of a result, without GPUI: column headers,
//! alignment, default widths, and what a cell shows.

pub mod cell_edit;
pub mod cell_view;
pub mod pager;
pub mod read_only;
pub mod revision;

use std::collections::BTreeMap;

use rt_core::{ColumnMeta, TypeCategory, Value};
use rt_sql::browse::SortKey;

/// At most this many characters of a value are laid out in a cell; the cell
/// clips long before, and the cell viewer shows the whole value.
pub const SHOWN_CHARS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// A column as the grid draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct GridColumn {
    pub name: String,
    /// The server's type name, in `faint` after the name.
    pub hint: String,
    pub align: Align,
    /// Part of the row key: its values are 700.
    pub key: bool,
    /// Part of a foreign key (a table tab's): its cells link to the row
    /// they point at.
    pub link: bool,
    /// What its values are, for Copy As (JSON numbers, Markdown's
    /// alignment).
    pub category: TypeCategory,
}

impl GridColumn {
    pub fn from_meta(meta: &ColumnMeta, key: bool) -> GridColumn {
        GridColumn::typed(&meta.name, &meta.ty, key)
    }

    /// A column of type `ty`: numbers right-aligned, the type as its hint.
    pub fn typed(name: &str, ty: &rt_core::ColumnType, key: bool) -> GridColumn {
        GridColumn {
            name: name.to_string(),
            hint: ty.engine_name.to_lowercase(),
            align: match ty.category {
                TypeCategory::Numeric => Align::Right,
                _ => Align::Left,
            },
            key,
            link: false,
            category: ty.category,
        }
    }

    /// A plain text column with no type hint (the structure tab's
    /// sections).
    pub fn text(name: &str) -> GridColumn {
        GridColumn {
            name: name.to_string(),
            hint: String::new(),
            align: Align::Left,
            key: false,
            link: false,
            category: TypeCategory::Text,
        }
    }
}

/// One run of a cell's text: `faint` runs are the `↵` and `→` that stand in
/// for line breaks and tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub faint: bool,
}

/// What a cell shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// The word NULL, styled; never confused with text.
    Null,
    /// A document's absent field ([`MISSING`]), styled as NULL is.
    Missing,
    Text(Vec<Run>),
}

/// What a document's absent field shows, in the grid and the viewer.
pub const MISSING: &str = "missing";

/// The value's grid text (`Value::grid_text`), one line: line breaks and
/// tabs become `faint` `↵` and `→` (`\r\n` is one break), cut to
/// [`SHOWN_CHARS`] with `…`.
pub fn shown(value: &Value) -> Shown {
    if *value == Value::Missing {
        return Shown::Missing;
    }
    // Only the start: a cell is drawn every frame.
    let Some(text) = value.grid_prefix(SHOWN_CHARS) else {
        return Shown::Null;
    };
    let mut runs: Vec<Run> = Vec::new();
    let mut push = |c: &str, faint: bool| match runs.last_mut() {
        Some(r) if r.faint == faint => r.text.push_str(c),
        _ => runs.push(Run {
            text: c.to_string(),
            faint,
        }),
    };
    let mut chars = text.chars().peekable();
    let mut n = 0;
    while let Some(c) = chars.next() {
        if n == SHOWN_CHARS {
            push("…", false);
            break;
        }
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                push("↵", true);
            }
            '\n' => push("↵", true),
            '\t' => push("→", true),
            c => push(c.encode_utf8(&mut [0; 4]), false),
        }
        n += 1;
    }
    Shown::Text(runs)
}

/// The value's text over at most `lines` lines (the row detail panel):
/// line breaks kept (`\r\n` as one), cut to [`SHOWN_CHARS`], with `…`
/// where it is cut. `None` is NULL.
pub fn shown_lines(value: &Value, lines: usize) -> Option<String> {
    let text = value.grid_prefix(SHOWN_CHARS)?;
    let mut out = String::new();
    let mut cut = false;
    for (i, line) in text.split('\n').enumerate() {
        if i == lines {
            cut = true;
            break;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line.strip_suffix('\r').unwrap_or(line));
    }
    if let Some((at, _)) = out.char_indices().nth(SHOWN_CHARS) {
        out.truncate(at);
        cut = true;
    }
    if cut && !out.ends_with('…') {
        out.push('…');
    }
    Some(out)
}

/// Narrowest and widest a measured column starts.
pub const MEASURED_MIN: f32 = 60.0;
pub const MEASURED_MAX: f32 = 320.0;
/// Narrowest a column can be dragged.
pub const RESIZE_MIN: f32 = 40.0;
/// What a cell adds to its content: 10px padding each side and the 1px
/// `hair` divider.
pub const CELL_PADDING: f32 = 21.0;

/// How many of a column's longest values (by characters) are measured:
/// shaping every value of a 300-column page would take too long, and the
/// widest value is almost always among the longest.
const MEASURED_VALUES: usize = 3;

/// The widest content of column `i`: its header or its widest value in
/// `rows`, without padding. `header` measures a header (name and hint),
/// `cell` one value as shown; both in pixels.
pub fn widest(
    i: usize,
    column: &GridColumn,
    rows: &[Vec<Value>],
    header: &impl Fn(&GridColumn) -> f32,
    cell: &impl Fn(&GridColumn, &Shown) -> f32,
) -> f32 {
    let chars = |s: &Shown| match s {
        Shown::Null => 4,
        Shown::Missing => MISSING.len(),
        Shown::Text(runs) => runs.iter().map(|r| r.text.chars().count()).sum(),
    };
    let mut values: Vec<Shown> = rows.iter().filter_map(|r| r.get(i)).map(shown).collect();
    values.sort_by_key(|s| std::cmp::Reverse(chars(s)));
    values
        .iter()
        .take(MEASURED_VALUES)
        .map(|s| cell(column, s))
        .fold(header(column), f32::max)
}

/// How wide each column starts: its widest
/// content on the first page plus padding, kept within
/// [`MEASURED_MIN`]..=[`MEASURED_MAX`].
pub fn measure(
    columns: &[GridColumn],
    rows: &[Vec<Value>],
    header: impl Fn(&GridColumn) -> f32,
    cell: impl Fn(&GridColumn, &Shown) -> f32,
) -> Vec<f32> {
    columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            // Rounded up: text a fraction wider than its cell is cut.
            (widest(i, c, rows, &header, &cell) + CELL_PADDING)
                .ceil()
                .clamp(MEASURED_MIN, MEASURED_MAX)
        })
        .collect()
}

/// A table's columns as the user left them (`state.json`): widths they
/// dragged, their order and the hidden ones, all by column name, so the
/// layout outlives the session and survives columns being added or
/// dropped.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Layout {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub widths: BTreeMap<String, f32>,
}

impl Layout {
    pub fn is_empty(&self) -> bool {
        self.order.is_empty() && self.hidden.is_empty() && self.widths.is_empty()
    }

    fn is_hidden(&self, column: &GridColumn) -> bool {
        self.hidden.iter().any(|h| h == column.name.as_str())
    }

    /// Every column of the table (by index), in the user's order: the
    /// remembered ones first, then any added since, in the table's order.
    fn all(&self, columns: &[GridColumn]) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::with_capacity(columns.len());
        for name in &self.order {
            if let Some(i) = columns.iter().position(|c| c.name.as_str() == name)
                && !out.contains(&i)
            {
                out.push(i);
            }
        }
        for i in 0..columns.len() {
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out
    }

    /// The shown columns (by index into `columns`), left to right.
    pub fn view(&self, columns: &[GridColumn]) -> Vec<usize> {
        self.all(columns)
            .into_iter()
            .filter(|&i| !self.is_hidden(&columns[i]))
            .collect()
    }

    /// The shown column at `from` dragged to `to` (positions among the
    /// shown columns, as the table counts them: removed, then inserted).
    /// Hidden columns keep their places.
    pub fn move_shown(&mut self, columns: &[GridColumn], from: usize, to: usize) {
        let mut shown = self.view(columns);
        if from >= shown.len() || to >= shown.len() || from == to {
            return;
        }
        let moved = shown.remove(from);
        shown.insert(to, moved);
        let mut next = shown.into_iter();
        let order: Vec<usize> = self
            .all(columns)
            .into_iter()
            .map(|i| match self.is_hidden(&columns[i]) {
                true => i,
                false => next.next().unwrap_or(i),
            })
            .collect();
        self.order = order
            .into_iter()
            .map(|i| columns[i].name.to_string())
            .collect();
    }

    pub fn hide(&mut self, name: &str) {
        if !self.hidden.iter().any(|h| h == name) {
            self.hidden.push(name.to_string());
        }
    }

    pub fn show_all(&mut self) {
        self.hidden.clear();
    }

    pub fn set_width(&mut self, name: &str, width: f32) {
        self.widths.insert(name.to_string(), width.max(RESIZE_MIN));
    }

    /// The column's width: the user's, else the measured one.
    pub fn width(&self, column: &GridColumn, measured: f32) -> f32 {
        self.widths
            .get(column.name.as_str())
            .copied()
            .unwrap_or(measured)
    }

    /// Forgets columns the table no longer has.
    pub fn prune(&mut self, columns: &[GridColumn]) {
        let has = |n: &str| columns.iter().any(|c| c.name.as_str() == n);
        self.order.retain(|n| has(n));
        self.hidden.retain(|n| has(n));
        self.widths.retain(|n, _| has(n));
    }
}

/// A cell: row and column, both counted from 0 over the data (the gutter
/// is not a column).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Cells,
    Rows,
    Columns,
    All,
}

/// Where a key moves the active cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub enum Move {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    /// Home, ⌘↑.
    Top,
    /// End, ⌘↓.
    Bottom,
    /// ⌘←.
    RowStart,
    /// ⌘→.
    RowEnd,
}

/// The grid's selection: what is selected between the anchor and the
/// active cell. `None` until something is clicked or a key is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub kind: Kind,
    pub anchor: Pos,
    pub active: Pos,
    pub any: bool,
}

fn between(x: usize, a: usize, b: usize) -> bool {
    a.min(b) <= x && x <= a.max(b)
}

impl Selection {
    pub fn contains(&self, row: usize, col: usize) -> bool {
        let (a, b) = (self.anchor, self.active);
        self.any
            && match self.kind {
                Kind::Cells => between(row, a.row, b.row) && between(col, a.col, b.col),
                Kind::Rows => between(row, a.row, b.row),
                Kind::Columns => between(col, a.col, b.col),
                Kind::All => true,
            }
    }

    /// The row is selected whole (its gutter number is `ink` 700).
    pub fn row_selected(&self, row: usize) -> bool {
        self.any
            && match self.kind {
                Kind::Rows => between(row, self.anchor.row, self.active.row),
                Kind::All => true,
                _ => false,
            }
    }

    /// The column is selected whole (its header is `sel`).
    pub fn column_selected(&self, col: usize) -> bool {
        self.any
            && match self.kind {
                Kind::Columns => between(col, self.anchor.col, self.active.col),
                Kind::All => true,
                _ => false,
            }
    }

    pub fn is_active(&self, row: usize, col: usize) -> bool {
        self.any && self.active == Pos { row, col }
    }

    fn set(&mut self, kind: Kind, at: Pos, extend: bool) {
        if !extend || !self.any {
            self.anchor = at;
        }
        self.kind = kind;
        self.active = at;
        self.any = true;
    }

    /// A click on a cell; ⇧ extends a range from the active cell.
    pub fn click_cell(&mut self, at: Pos, shift: bool) {
        self.set(Kind::Cells, at, shift);
    }

    /// A click on a row number; ⇧ extends over rows. The active cell keeps
    /// its column.
    pub fn click_row(&mut self, row: usize, shift: bool) {
        let col = if self.any { self.active.col } else { 0 };
        self.set(Kind::Rows, Pos { row, col }, shift);
    }

    /// ⌥-click on a header; ⇧⌥ extends over columns. The active cell keeps
    /// its row.
    pub fn click_column(&mut self, col: usize, shift: bool) {
        let row = if self.any { self.active.row } else { 0 };
        self.set(Kind::Columns, Pos { row, col }, shift);
    }

    /// ⇧Space: the active cell's row.
    pub fn select_row(&mut self) {
        let at = self.active;
        self.set(Kind::Rows, at, false);
    }

    /// ⌃Space: the active cell's column.
    pub fn select_column(&mut self) {
        let at = self.active;
        self.set(Kind::Columns, at, false);
    }

    /// The selected rows and shown columns, as inclusive ranges within
    /// `rows` × `cols`: every selection is a rectangle. `None` when nothing
    /// is selected or the grid is empty.
    pub fn bounds(
        &self,
        rows: usize,
        cols: usize,
    ) -> Option<(
        std::ops::RangeInclusive<usize>,
        std::ops::RangeInclusive<usize>,
    )> {
        if !self.any || rows == 0 || cols == 0 {
            return None;
        }
        let (a, b) = (self.anchor, self.active);
        // Wholly past the end (rows gone since it was made): nothing, never
        // the last row instead.
        if a.row.min(b.row) >= rows || a.col.min(b.col) >= cols {
            return None;
        }
        let span = |x: usize, y: usize, n: usize| x.min(y).min(n - 1)..=x.max(y).min(n - 1);
        let (r, c) = (span(a.row, b.row, rows), span(a.col, b.col, cols));
        Some(match self.kind {
            Kind::Cells => (r, c),
            Kind::Rows => (r, 0..=cols - 1),
            Kind::Columns => (0..=rows - 1, c),
            Kind::All => (0..=rows - 1, 0..=cols - 1),
        })
    }

    /// ⌘A.
    pub fn select_all(&mut self) {
        self.kind = Kind::All;
        self.any = true;
    }

    /// Esc: back to the active cell alone.
    pub fn collapse(&mut self) {
        if self.any {
            let at = self.active;
            self.set(Kind::Cells, at, false);
        }
    }

    /// New rows or columns: a selection that no longer fits is dropped, so
    /// nothing acts on cells the user didn't pick.
    pub fn fit(&mut self, rows: usize, cols: usize) {
        let past = |p: Pos| p.row >= rows || p.col >= cols;
        if self.any && (past(self.anchor) || past(self.active)) {
            *self = Self::default();
        }
    }

    /// A key: moves the active cell within `rows` × `cols` (`page` rows a
    /// screen); ⇧ extends, keeping a row or column selection whole when the
    /// move runs along it, otherwise selecting cells. Nothing selected yet:
    /// the first move selects the first cell.
    pub fn key(&mut self, m: Move, extend: bool, rows: usize, cols: usize, page: usize) {
        if rows == 0 || cols == 0 {
            return;
        }
        if !self.any {
            self.set(Kind::Cells, Pos::default(), false);
            return;
        }
        let (last_row, last_col) = (rows - 1, cols - 1);
        let (row, col) = (self.active.row.min(last_row), self.active.col.min(last_col));
        let page = page.max(1);
        let to = match m {
            Move::Up => Pos {
                row: row.saturating_sub(1),
                col,
            },
            Move::Down => Pos {
                row: (row + 1).min(last_row),
                col,
            },
            Move::Left => Pos {
                row,
                col: col.saturating_sub(1),
            },
            Move::Right => Pos {
                row,
                col: (col + 1).min(last_col),
            },
            Move::PageUp => Pos {
                row: row.saturating_sub(page),
                col,
            },
            Move::PageDown => Pos {
                row: (row + page).min(last_row),
                col,
            },
            Move::Top => Pos { row: 0, col },
            Move::Bottom => Pos { row: last_row, col },
            Move::RowStart => Pos { row, col: 0 },
            Move::RowEnd => Pos { row, col: last_col },
        };
        let vertical = matches!(
            m,
            Move::Up | Move::Down | Move::PageUp | Move::PageDown | Move::Top | Move::Bottom
        );
        let kind = match (extend, self.kind) {
            (true, Kind::Rows) if vertical => Kind::Rows,
            (true, Kind::Columns) if !vertical => Kind::Columns,
            _ => Kind::Cells,
        };
        if extend && self.kind == Kind::All {
            // From everything, ⇧ starts a range at the active cell.
            self.anchor = self.active;
        }
        self.set(kind, to, extend);
    }
}

/// A header click. Plain: `column` alone,
/// stepping ascending → descending → unsorted when it was the whole sort.
/// With ⇧ (`add`): the same steps for `column`'s key, others kept, a new
/// column joining at the end.
pub fn click_sort(sort: &mut Vec<SortKey>, column: &str, add: bool) {
    let at = sort.iter().position(|k| k.column == column);
    if !add {
        let only = sort.len() == 1 && at.is_some();
        let next = match (only, sort.first().map(|k| k.descending)) {
            (true, Some(true)) => None,
            (true, _) => Some(true),
            (false, _) => Some(false),
        };
        sort.clear();
        sort.extend(next.map(|descending| SortKey {
            column: column.to_string(),
            descending,
        }));
        return;
    }
    match at {
        Some(i) if sort[i].descending => {
            sort.remove(i);
        }
        Some(i) => sort[i].descending = true,
        None => sort.push(SortKey {
            column: column.to_string(),
            descending: false,
        }),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn shown_lines_keeps_breaks_up_to_the_limit() {
        let v = Value::text("a\r\nb\n\tc\nd\ne");
        assert_eq!(shown_lines(&v, 4).as_deref(), Some("a\nb\n\tc\nd…"));
        assert_eq!(shown_lines(&v, 9).as_deref(), Some("a\nb\n\tc\nd\ne"));
        assert_eq!(shown_lines(&Value::Null, 4), None);
        let long = Value::text(&"x".repeat(SHOWN_CHARS + 5));
        let shown = shown_lines(&long, 4).unwrap_or_default();
        assert_eq!(shown.chars().count(), SHOWN_CHARS + 1);
        assert!(shown.ends_with('…'));
    }
    use super::*;

    #[test]
    fn selection_bounds_are_rectangles() {
        let mut s = Selection::default();
        assert_eq!(s.bounds(10, 4), None);
        s.click_cell(Pos { row: 5, col: 3 }, false);
        s.click_cell(Pos { row: 2, col: 1 }, true);
        assert_eq!(s.bounds(10, 4), Some((2..=5, 1..=3)));
        s.select_row();
        assert_eq!(s.bounds(10, 4), Some((2..=2, 0..=3)));
        s.select_column();
        assert_eq!(s.bounds(10, 4), Some((0..=9, 1..=1)));
        s.select_all();
        assert_eq!(s.bounds(10, 4), Some((0..=9, 0..=3)));
        // A page with fewer rows than the selection reached: what still
        // fits, and nothing where none of it does.
        s.click_cell(Pos { row: 1, col: 0 }, false);
        s.click_cell(Pos { row: 8, col: 0 }, true);
        assert_eq!(s.bounds(3, 4), Some((1..=2, 0..=0)));
        s.click_cell(Pos { row: 8, col: 0 }, false);
        assert_eq!(s.bounds(3, 4), None);
        assert_eq!(s.bounds(0, 4), None);
    }
    use rt_core::ColumnType;

    #[test]
    fn header_clicks_step_the_sort() {
        let shown = |s: &[SortKey]| {
            s.iter()
                .map(|k| format!("{}{}", k.column, if k.descending { "↓" } else { "↑" }))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut s = Vec::new();
        let steps: [(&str, bool, &str); 10] = [
            ("a", false, "a↑"),
            ("a", false, "a↓"),
            ("a", false, ""),
            ("a", false, "a↑"),
            ("b", true, "a↑ b↑"),
            ("b", true, "a↑ b↓"),
            ("a", true, "a↓ b↓"),
            ("a", true, "b↓"),
            ("c", true, "b↓ c↑"),
            // A plain click on a key of several starts over with it.
            ("c", false, "c↑"),
        ];
        for (column, add, want) in steps {
            click_sort(&mut s, column, add);
            assert_eq!(shown(&s), want, "after {column} add={add}");
        }
    }

    fn run(text: &str, faint: bool) -> Run {
        Run {
            text: text.into(),
            faint,
        }
    }

    #[test]
    fn cells_show_one_line() {
        assert_eq!(shown(&Value::Null), Shown::Null);
        assert_eq!(shown(&Value::Missing), Shown::Missing);
        assert_eq!(
            shown(&Value::text("")),
            Shown::Text(vec![]),
            "empty is not NULL"
        );
        assert_eq!(
            shown(&Value::text("NULL")),
            Shown::Text(vec![run("NULL", false)])
        );
        assert_eq!(
            shown(&Value::text("a\r\nb\n\tc")),
            Shown::Text(vec![
                run("a", false),
                run("↵", true),
                run("b", false),
                run("↵→", true),
                run("c", false)
            ])
        );
        assert_eq!(
            shown(&Value::Bytes(std::sync::Arc::from(&[0xDE, 0xAD][..]))),
            Shown::Text(vec![run("0xDEAD", false)])
        );
        assert_eq!(
            shown(&Value::Truncated {
                prefix: "abc".into(),
                total_len: 10
            }),
            Shown::Text(vec![run("abc…", false)])
        );
        let long = "é".repeat(SHOWN_CHARS + 50);
        match shown(&Value::text(&long)) {
            Shown::Text(runs) => {
                assert_eq!(runs.len(), 1);
                assert_eq!(runs[0].text.chars().count(), SHOWN_CHARS + 1);
                assert!(runs[0].text.ends_with('…'));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn columns_from_meta() {
        let meta = |name: &str, ty: &str, category| ColumnMeta {
            name: name.into(),
            ty: ColumnType {
                engine_name: ty.into(),
                category,
            },
            origin: None,
            nullable: None,
        };
        let id = GridColumn::from_meta(&meta("id", "INT8", TypeCategory::Numeric), true);
        assert_eq!(
            (id.align, id.key, id.hint.as_str()),
            (Align::Right, true, "int8")
        );
        let at = GridColumn::from_meta(&meta("at", "timestamptz", TypeCategory::DateTime), false);
        assert_eq!(at.align, Align::Left);
    }

    fn at(row: usize, col: usize) -> Pos {
        Pos { row, col }
    }

    /// What is selected in a 4 × 3 grid, one string per row.
    fn picture(s: &Selection) -> Vec<String> {
        (0..4)
            .map(|r| {
                (0..3)
                    .map(|c| match (s.is_active(r, c), s.contains(r, c)) {
                        (true, _) => '@',
                        (false, true) => '#',
                        _ => '.',
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn cells_and_ranges() {
        let mut s = Selection::default();
        assert_eq!(picture(&s), ["...", "...", "...", "..."]);
        s.key(Move::Down, false, 4, 3, 2);
        assert_eq!(
            picture(&s),
            ["@..", "...", "...", "..."],
            "the first key selects the first cell"
        );
        s.click_cell(at(1, 1), false);
        s.key(Move::Down, true, 4, 3, 2);
        s.key(Move::Right, true, 4, 3, 2);
        assert_eq!(picture(&s), ["...", ".##", ".#@", "..."], "⇧ arrows extend");
        s.click_cell(at(0, 0), true);
        assert_eq!(
            picture(&s),
            ["@#.", "##.", "...", "..."],
            "⇧-click from the anchor"
        );
        s.collapse();
        assert_eq!(picture(&s), ["@..", "...", "...", "..."], "Esc");
        s.key(Move::Right, false, 4, 3, 2);
        assert_eq!(
            picture(&s),
            [".@.", "...", "...", "..."],
            "an arrow collapses and moves"
        );
    }

    #[test]
    fn rows_columns_all() {
        let mut s = Selection::default();
        s.click_row(1, false);
        s.click_row(2, true);
        assert_eq!(picture(&s), ["...", "###", "@##", "..."]);
        assert!(s.row_selected(1) && s.row_selected(2) && !s.row_selected(0));
        s.key(Move::Down, true, 4, 3, 2);
        assert_eq!(
            picture(&s),
            ["...", "###", "###", "@##"],
            "⇧↓ keeps whole rows"
        );
        s.key(Move::Right, true, 4, 3, 2);
        assert_eq!(
            picture(&s),
            ["...", "##.", "##.", "#@."],
            "⇧→ turns it into cells"
        );

        s.click_column(2, false);
        s.click_column(1, true);
        assert_eq!(picture(&s), [".##", ".##", ".##", ".@#"], "⌥-click columns");
        assert!(s.column_selected(1) && !s.column_selected(0));
        assert!(!s.row_selected(3));

        s.click_cell(at(2, 0), false);
        s.select_row();
        assert_eq!(picture(&s), ["...", "...", "@##", "..."], "⇧Space");
        s.select_column();
        assert_eq!(picture(&s), ["#..", "#..", "@..", "#.."], "⌃Space");
        s.select_all();
        assert_eq!(picture(&s), ["###", "###", "@##", "###"], "⌘A");
        assert!(s.row_selected(0) && s.column_selected(2));
        s.key(Move::Up, true, 4, 3, 2);
        assert_eq!(
            picture(&s),
            ["...", "@..", "#..", "..."],
            "⇧ from all starts at the active cell"
        );
    }

    #[test]
    fn navigation_keys_stop_at_the_edges() {
        let mut s = Selection::default();
        s.click_cell(at(1, 1), false);
        let go = |s: &mut Selection, m| {
            s.key(m, false, 10, 5, 4);
            (s.active.row, s.active.col)
        };
        assert_eq!(go(&mut s, Move::PageDown), (5, 1));
        assert_eq!(go(&mut s, Move::PageDown), (9, 1));
        assert_eq!(go(&mut s, Move::Down), (9, 1), "stops at the last row");
        assert_eq!(go(&mut s, Move::PageUp), (5, 1));
        assert_eq!(go(&mut s, Move::Top), (0, 1));
        assert_eq!(go(&mut s, Move::Up), (0, 1));
        assert_eq!(go(&mut s, Move::Bottom), (9, 1));
        assert_eq!(go(&mut s, Move::RowEnd), (9, 4));
        assert_eq!(go(&mut s, Move::Right), (9, 4));
        assert_eq!(go(&mut s, Move::RowStart), (9, 0));
        assert_eq!(go(&mut s, Move::Left), (9, 0));
        s.key(Move::Top, true, 10, 5, 4);
        assert!(
            s.contains(0, 0) && s.contains(9, 0) && !s.contains(5, 1),
            "⇧Home extends"
        );
        let mut empty = Selection::default();
        empty.key(Move::Down, false, 0, 3, 4);
        assert!(!empty.any, "an empty grid selects nothing");
    }

    /// Rows 250–260 selected, then a page of 12 rows.
    #[test]
    fn a_selection_past_the_rows_selects_nothing() {
        let mut s = Selection::default();
        s.click_cell(Pos { row: 250, col: 1 }, false);
        s.click_cell(Pos { row: 260, col: 1 }, true);
        assert_eq!(s.bounds(12, 3), None, "not the last row instead");
        // A key brings it back inside rather than further out.
        let mut k = s;
        k.key(Move::Up, false, 12, 3, 4);
        assert_eq!(k.active, Pos { row: 10, col: 1 });
        s.fit(12, 3);
        assert!(!s.any);
        let mut kept = Selection::default();
        kept.click_cell(Pos { row: 2, col: 1 }, false);
        kept.fit(12, 3);
        assert!(kept.any, "one that fits stays");
        kept.fit(12, 1);
        assert!(!kept.any, "its column hidden");
    }

    fn cols(names: &[&str]) -> Vec<GridColumn> {
        names
            .iter()
            .map(|n| GridColumn {
                name: (*n).into(),
                hint: "text".into(),
                align: Align::Left,
                key: false,
                link: false,
                category: TypeCategory::Text,
            })
            .collect()
    }

    fn names(c: &[GridColumn], view: &[usize]) -> Vec<String> {
        view.iter().map(|&i| c[i].name.to_string()).collect()
    }

    #[test]
    fn layout_moves_hides_and_survives_schema_changes() {
        let c = cols(&["id", "a", "b", "c"]);
        let mut l = Layout::default();
        assert_eq!(names(&c, &l.view(&c)), ["id", "a", "b", "c"]);
        l.move_shown(&c, 3, 1);
        assert_eq!(names(&c, &l.view(&c)), ["id", "c", "a", "b"]);
        l.hide("a");
        assert_eq!(names(&c, &l.view(&c)), ["id", "c", "b"]);
        // Moving among the shown keeps the hidden one in its place.
        l.move_shown(&c, 2, 0);
        assert_eq!(names(&c, &l.view(&c)), ["b", "id", "c"]);
        assert_eq!(l.order, ["b", "id", "a", "c"].map(String::from));
        l.show_all();
        assert_eq!(names(&c, &l.view(&c)), ["b", "id", "a", "c"]);
        l.move_shown(&c, 0, 9);
        assert_eq!(
            names(&c, &l.view(&c)),
            ["b", "id", "a", "c"],
            "out of range: no move"
        );

        // Survives a restart as JSON.
        l.set_width("c", 12.0);
        assert_eq!(l.width(&c[3], 100.0), RESIZE_MIN);
        assert_eq!(l.width(&c[1], 100.0), 100.0, "measured when not dragged");
        let back: Layout = serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap();
        assert_eq!(back, l);

        // The table changed: "b" dropped, "d" added.
        let c2 = cols(&["id", "a", "c", "d"]);
        assert_eq!(names(&c2, &back.view(&c2)), ["id", "a", "c", "d"]);
        let mut pruned = back.clone();
        pruned.hide("d");
        pruned.prune(&c2);
        assert_eq!(pruned.order, ["id", "a", "c"].map(String::from));
        assert_eq!(pruned.hidden, ["d"].map(String::from));
        assert!(Layout::default().is_empty() && !pruned.is_empty());
    }

    #[test]
    fn measured_widths_are_clamped() {
        let c = cols(&["id", "note", "x"]);
        let rows = vec![
            vec![
                Value::Text("1".into()),
                Value::Text("short".into()),
                Value::Null,
            ],
            vec![
                Value::Text("22".into()),
                Value::Text("x".repeat(500).into()),
                Value::Null,
            ],
        ];
        // One pixel per character shown; headers 30.
        let w = measure(
            &c,
            &rows,
            |_| 30.0,
            |_, s| match s {
                Shown::Null | Shown::Missing => 4.0,
                Shown::Text(runs) => runs.iter().map(|r| r.text.chars().count() as f32).sum(),
            },
        );
        assert_eq!(w, [MEASURED_MIN, MEASURED_MAX, MEASURED_MIN]);
        let w = measure(&c, &rows[..1], |_| 70.0, |_, _| 1.0);
        assert_eq!(w, [91.0, 91.0, 91.0], "the header can be the widest");
    }
}
