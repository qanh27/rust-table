//! The `TableDelegate`: what `DataTable` asks the grid for, header to cell.

use super::*;
use gpui_kit::component::menu::PopupMenu;

impl TableDelegate for DataGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.view.len() + 1
    }

    /// No rows: the header alone, nothing under it; table tabs lay their own empty state
    /// over the grid.
    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div().size_full()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.row_count()
    }

    fn column(&self, ix: usize, cx: &App) -> Column {
        if ix == 0 {
            return Column::new("#", "")
                .width(px(self.gutter_width(cx)))
                .fixed_left()
                .resizable(false)
                .movable(false)
                .p_0();
        }
        match self.shown_column(ix) {
            Some((i, c)) => Column::new(SharedString::from(format!("c{i}")), c.name.clone())
                .width(px(self.width(i)))
                .min_width(px(grid::RESIZE_MIN))
                .resizable(true)
                .p_0(),
            None => Column::new("", ""),
        }
    }

    fn move_column(
        &mut self,
        from: usize,
        to: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        // The gutter can't move, so both are data columns.
        let (Some(from), Some(to)) = (from.checked_sub(1), to.checked_sub(1)) else {
            return;
        };
        self.layout.move_shown(&self.data.columns, from, to);
        self.changed(cx);
    }

    fn fit_column(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let (i, c) = self.shown_column(ix)?;
        let null = null_text(cx);
        let (header, cell) = measurers(window, &null);
        let content = grid::widest(i, c, &self.data.rows, &header, &cell);
        Some(px((content + grid::CELL_PADDING).ceil()))
    }

    fn cell_text(&self, row: usize, col: usize, cx: &App) -> String {
        let value = self.shown_column(col).and_then(|(i, _)| self.value(row, i));
        match value.map(grid::shown) {
            Some(Shown::Text(runs)) => runs.into_iter().map(|r| r.text).collect(),
            Some(Shown::Null) => null_text(cx).into(),
            Some(Shown::Missing) => grid::MISSING.into(),
            None if col == 0 => (row + 1).to_string(),
            None => String::new(),
        }
    }

    fn render_th(
        &mut self,
        ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        self.drawn_headers.borrow_mut().push(ix);
        let p = Theme::get(cx).palette();
        let th = div()
            .id(("th", ix))
            .size_full()
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[1]))
            .px(px(metrics::SPACE[3]))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(px(type_scale::GRID_HEADER));
        let Some((data_ix, c)) = self.shown_column(ix) else {
            return th.into_any_element();
        };
        let col = ix - 1;
        let focus = self.focus.clone();
        let any_hidden = !self.layout.hidden.is_empty();
        let sorted = self
            .sort
            .iter()
            .position(|k| k.column == c.name)
            .map(|i| (i, self.sort[i].descending));
        let numbered = self.sort.len() > 1;
        th.border_r_1()
            .border_color(color(p.hair))
            .when(self.selection.column_selected(col), |d| d.bg(color(p.sel)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, ev: &MouseDownEvent, _, cx| {
                    // ⌥ selects the column; a plain click sorts (below).
                    if ev.modifiers.alt {
                        s.delegate_mut()
                            .selection
                            .click_column(col, ev.modifiers.shift);
                        cx.notify();
                    }
                }),
            )
            // A click, not a drag (a drag moves the column).
            .on_click(move |ev, window, cx| {
                let m = ev.modifiers();
                if !m.alt {
                    let sort = SortColumn {
                        column: data_ix,
                        add: m.shift,
                    };
                    window.dispatch_action(Box::new(sort), cx);
                }
            })
            .child(
                div()
                    .flex_none()
                    .font(fonts::ui(FontWeight::BOLD))
                    .text_color(color(p.ink))
                    .child(c.name.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font(fonts::ui(FontWeight::NORMAL))
                    .text_color(color(p.faint))
                    .child(c.hint.clone()),
            )
            .when_some(sorted, |d, (i, descending)| {
                let icon = if descending {
                    IconName::ArrowDown
                } else {
                    IconName::ArrowUp
                };
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .text_color(color(p.line))
                        .child(Icon::new(icon).size(px(SORT_ARROW)))
                        .when(numbered, |d| {
                            d.child(
                                div()
                                    .font(fonts::ui(FontWeight::BOLD))
                                    .text_size(px(type_scale::BLOCK_LABEL))
                                    .child((i + 1).to_string()),
                            )
                        }),
                )
            })
            .context_menu(move |menu, _, _| {
                let menu = match &focus {
                    Some(f) => menu.action_context(f.clone()),
                    None => menu,
                };
                menu.menu(label::HIDE_COLUMN, Box::new(HideColumn { column: data_ix }))
                    .menu_with_disabled(
                        label::SHOW_ALL_COLUMNS,
                        Box::new(ShowAllColumns),
                        !any_hidden,
                    )
                    .separator()
                    .menu(label::RESET_COLUMNS, Box::new(ResetColumns))
            })
            .into_any_element()
    }

    /// A press on the row's number, or past its last column, selects the
    /// row. Cells see the press first and mark
    /// it theirs.
    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        div().id(("row", row)).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, ev: &MouseDownEvent, window, cx| {
                if std::mem::take(&mut s.delegate_mut().cell_pressed) {
                    return;
                }
                if !leave_editor(s, None, window, cx) {
                    return;
                }
                s.delegate_mut()
                    .selection
                    .click_row(row, ev.modifiers.shift);
                cx.notify();
            }),
        )
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        let sel = self.selection;
        let cell = div()
            .id(("td", row * (self.data.columns.len() + 1) + col))
            .relative()
            .size_full()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap();
        if col == 0 {
            let on = sel.row_selected(row);
            let line = self.line_number(row, None);
            let clouds = self.clouds.clone();
            return cell
                .justify_end()
                .pr(px(metrics::SPACE[2]))
                .bg(color(p.ground))
                .text_size(px(type_scale::META))
                .text_color(color(if on { p.ink } else { p.faint }))
                .when(on, |d| d.font(fonts::ui(FontWeight::BOLD)))
                // A press on the number reaches the row (`render_tr`),
                // which selects it.
                .map(|d| match line {
                    // A row to delete or insert: its delta in place of the
                    // number, and its cloud from here across.
                    Some(n) => d
                        .child(cloud_part(clouds, Some(row)))
                        .child(crate::components::delta(n, p)),
                    None => d.child((row + 1).to_string()),
                })
                .into_any_element();
        }
        let at = Pos { row, col: col - 1 };
        let cell = cell
            .when(sel.contains(at.row, at.col), |d| d.bg(color(p.sel)))
            .when(sel.is_active(at.row, at.col), |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_1()
                        .border_color(color(p.focus)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, ev: &MouseDownEvent, window, cx| {
                    s.delegate_mut().cell_pressed = true;
                    s.delegate_mut().notice = None;
                    let here = s.delegate().shown_column(col).map(|(i, _)| (row, i));
                    if !leave_editor(s, here, window, cx) {
                        return;
                    }
                    s.delegate_mut()
                        .selection
                        .click_cell(at, ev.modifiers.shift);
                    if ev.click_count == 2 && !ev.modifiers.shift {
                        begin(s, None, window, cx);
                        // The table focuses itself on this press after us,
                        // which took the keys from the editor just opened:
                        // it opened, but typing went to the grid.
                        if s.delegate().editing.is_some() {
                            window.prevent_default();
                        }
                    }
                    cx.notify();
                }),
            );
        let Some((i, c)) = self.shown_column(col) else {
            return cell.into_any_element();
        };
        let Some(value) = self.value(row, i) else {
            return cell.into_any_element();
        };
        let (new, deleted, default) = (
            self.is_new(row),
            self.is_deleted(row),
            self.is_default(row, i),
        );
        let cell_line = self.line_number(row, Some(i));
        let row_line = self.line_number(row, None).is_some();
        let failed = self.is_failed_row(row);
        // A loaded row's cell set to DEFAULT is a staged edit too.
        let staged = self.staged(row, i).is_some() || (default && !new);
        let here = |e: &&Editing| (e.row, e.col, e.place) == (row, i, Place::Cell);
        if let Some(e) = self.editing.as_ref().filter(here)
            && let How::Line(input, kind) = &e.how
        {
            return editing_line(cell, input, *kind, e.invalid, e.calendar, p, cx)
                .into_any_element();
        }
        let editing = self.editing.as_ref().filter(here);
        // The quick filter, for text and NULL: by
        // the value as loaded, which is what it filters on, not an edit
        // staged over it; a new row has none.
        let loaded = if new {
            None
        } else {
            self.data.rows.get(row).and_then(|r| r.get(i))
        };
        // Its label is made when the menu opens, not every frame;
        // both clones are reference counts.
        let quick = loaded
            .filter(|v| matches!(v, Value::Null | Value::Text(_)))
            .cloned()
            .map(|v| (c.name.clone(), v));
        let weight = if editing.is_some() {
            FontWeight::SEMIBOLD
        } else if c.key || staged {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        };
        // Staged: `rev-tint` and the value in `rev`.
        // A row to delete or insert is `rev-tint` throughout (Pending
        // delete, Pending insert); one to delete also struck through.
        let (ink, ground) = match (editing.is_some(), staged || deleted) {
            (true, _) => (p.ink, Some(p.panel)),
            (false, true) => (p.rev, Some(p.rev_tint)),
            (false, false) if new => (p.ink, Some(p.rev_tint)),
            (false, false) => (p.ink, None),
        };
        // The row of the statement a revision failed at.
        let ground = if failed && editing.is_none() {
            Some(p.err_tint)
        } else {
            ground
        };
        let cell = cell
            .px(px(metrics::SPACE[3]))
            .border_r_1()
            .border_color(color(p.hair))
            .when_some(ground, |d, g| d.bg(color(g)))
            .when(c.align == Align::Right, |d| d.justify_end());
        let cell = cell.when(deleted, |d| d.line_through());
        // A changed cell: its cloud, and its delta at the top right with
        // room kept for it.
        let cell = match (cell_line, row_line) {
            (Some(n), _) if editing.is_none() => cell
                .pr(px(DELTA_ROOM))
                .child(cloud_part(self.clouds.clone(), None))
                .child(
                    div()
                        .absolute()
                        .top(px(DELTA_INSET))
                        .right(px(DELTA_INSET))
                        .child(crate::components::delta(n, p)),
                ),
            (_, true) => cell.child(cloud_part(self.clouds.clone(), Some(row))),
            _ => cell,
        };
        let cell = match grid::shown(value) {
            // A new row's cell the server fills in, or one set to DEFAULT.
            _ if default => cell
                .font(fonts::ui_italic(weight))
                .text_color(color(if new { p.faint } else { p.rev }))
                .child("DEFAULT"),
            Shown::Null => cell
                .font(fonts::ui_italic(weight))
                .text_color(color(p.null))
                .child(null_text(cx)),
            Shown::Missing => cell
                .font(fonts::ui_italic(weight))
                .text_color(color(p.faint))
                .child(grid::MISSING),
            Shown::Text(runs) => {
                let mut text = String::new();
                let mut faint = Vec::new();
                for r in runs {
                    let start = text.len();
                    text.push_str(&r.text);
                    if r.faint {
                        faint.push((
                            start..text.len(),
                            HighlightStyle {
                                color: Some(color(p.faint).into()),
                                ..HighlightStyle::default()
                            },
                        ));
                    }
                }
                cell.font(fonts::ui(weight)).text_color(color(ink)).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(StyledText::new(text).with_highlights(faint)),
                )
            }
        };
        // A foreign-key cell with a value: its mark opens the row it points at.
        let follow = c.link && loaded.is_some_and(|v| !matches!(v, Value::Null));
        let cell = cell.when(follow && editing.is_none(), |d| {
            d.child(link_mark(row, i, p))
        });
        // The box or menu under an edited cell.
        if let Some(e) = editing {
            let cell = cell.child(ring(p.focus));
            return match &e.how {
                How::Box(input, _) => {
                    let width = self.width(i).max(BOX_MIN_WIDTH);
                    cell.child(editing_box(input, width, e.invalid, p, cx))
                        .into_any_element()
                }
                How::Menu(choices, at) => cell
                    .child(editing_menu(choices, *at, (row, i), p, cx))
                    .into_any_element(),
                How::Binary { size, nullable, at } => cell
                    .child(editing_binary(size, *nullable, *at, p, cx))
                    .into_any_element(),
                How::Line(..) => cell.into_any_element(),
            };
        }
        // A file that didn't load says why under its cell.
        let cell = match self.notice {
            Some((r, c, message)) if (r, c) == (row, i) => cell.child(tag(message, p)),
            _ => cell,
        };
        let m = CellMenu {
            state: cx.entity(),
            focus: self.focus.clone(),
            at,
            quick,
            follow,
            editable: self.editable.is_some(),
            row,
            column: i,
        };
        cell.context_menu(move |menu, window, cx| cell_menu(menu, &m, window, cx))
            .into_any_element()
    }
}

/// What a cell's context menu needs, taken when the cell is drawn.
struct CellMenu {
    state: Entity<TableState<DataGrid>>,
    focus: Option<FocusHandle>,
    /// The cell, in the selection's terms.
    at: Pos,
    /// The column name and loaded value a quick filter filters on.
    quick: Option<(String, Value)>,
    /// A foreign-key cell with a value: Open Referenced Row.
    follow: bool,
    editable: bool,
    row: usize,
    /// Index into `data.columns`.
    column: usize,
}

/// The cell context menu: Copy and
/// Copy As, the quick filter, then the edits when the table is editable.
fn cell_menu(
    menu: PopupMenu,
    m: &CellMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let menu = match &m.focus {
        Some(f) => menu.action_context(f.clone()),
        None => menu,
    };
    // The right-clicked cell, when it isn't selected, becomes the
    // selection the entries act on.
    let at = m.at;
    let insert = m.state.update(cx, |s, _| {
        let d = s.delegate_mut();
        if !d.selection.contains(at.row, at.col) {
            d.selection.click_cell(at, false);
        }
        d.can_insert()
    });
    use crate::model::transfer::export::CopyFormat as F;
    let menu = menu.menu("Copy", Box::new(CopyCells)).submenu(
        label::COPY_AS,
        window,
        cx,
        move |sub, _, _| {
            sub.menu(label::CSV, Box::new(CopyAs(F::Csv)))
                .menu(label::JSON, Box::new(CopyAs(F::Json)))
                .menu(label::MARKDOWN, Box::new(CopyAs(F::Markdown)))
                .menu_with_disabled(label::SQL_INSERT, Box::new(CopyAs(F::Insert)), !insert)
        },
    );
    let menu = match &m.quick {
        Some((name, v)) => menu.separator().menu(
            crate::components::filter_bar::quick_label(name, v),
            Box::new(FilterByCell {
                row: m.row,
                column: m.column,
            }),
        ),
        None => menu,
    };
    let at = FollowKey {
        row: m.row,
        column: m.column,
    };
    let menu = if m.follow {
        menu.menu(label::OPEN_REFERENCED_ROW, Box::new(at))
    } else {
        menu
    };
    if !m.editable {
        return menu;
    }
    let ([null, default, empty, missing], restore, documents) = m.state.update(cx, |s, _| {
        let d = s.delegate_mut();
        (
            [Fill::Null, Fill::Default, Fill::Empty, Fill::Missing].map(|f| d.any_fill(f)),
            d.all_deleted(),
            d.editable.as_ref().is_some_and(|e| e.dialect.is_none()),
        )
    });
    menu.separator()
        .menu_with_disabled(label::SET_NULL, Box::new(SetNull), !null)
        .when(!documents, |m| {
            m.menu_with_disabled(label::SET_DEFAULT, Box::new(SetDefault), !default)
        })
        .menu_with_disabled(label::SET_EMPTY_STRING, Box::new(SetEmptyString), !empty)
        .when(documents, |m| {
            m.menu_with_disabled(label::REMOVE_FIELD, Box::new(RemoveField), !missing)
        })
        .separator()
        .menu(label::INSERT_ROW, Box::new(InsertRow))
        .menu(label::DUPLICATE_ROW, Box::new(DuplicateRow))
        .menu(
            if restore {
                label::RESTORE_ROW
            } else {
                label::DELETE_ROW
            },
            Box::new(DeleteRow),
        )
}

/// A foreign-key cell's link mark: a press opens the row the key points at
/// (`FollowKey`), not the cell.
fn link_mark(row: usize, column: usize, p: &Palette) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("follow-{row}-{column}")))
        .flex_none()
        .ml(px(metrics::SPACE[0]))
        .cursor_pointer()
        .text_color(color(p.faint))
        .hover(|d| d.text_color(color(p.ink)))
        .child(Icon::new(IconName::Link).size(px(LINK_ICON)))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.dispatch_action(Box::new(FollowKey { row, column }), cx);
        })
}
