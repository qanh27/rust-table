//! Editing a cell: starting, typing, pasting, finishing, cancelling, picking; loading a file; the row detail panel's editor.

use super::*;

/// Copy As SQL INSERT writes the grid's rows into `into`.
pub fn set_insert_into(
    state: &Entity<TableState<DataGrid>>,
    into: Option<InsertInto>,
    cx: &mut App,
) {
    state.update(cx, |s, _| s.delegate_mut().insert_into = into);
}

/// Makes the grid's cells editable: the table's columns for the grid's,
/// and the row key's positions in them. Pending edits stay while the key
/// is the same (another page of the same table).
pub fn set_editable(
    state: &Entity<TableState<DataGrid>>,
    dialect: Option<Dialect>,
    columns: Vec<Option<rt_core::Column>>,
    key: Vec<usize>,
    cx: &mut App,
) {
    state.update(cx, |s, cx| {
        let d = s.delegate_mut();
        d.changes_changed();
        let changes = match d.editable.take() {
            Some(e) if e.changes.key() == key.as_slice() => e.changes,
            _ => ChangeSet::new(key),
        };
        d.editable = Some(Editable {
            dialect,
            columns,
            changes,
            locked: Vec::new(),
        });
        cx.notify();
    });
}

/// Columns (indices into the grid's) whose loaded values can't be
/// updated: the user has no UPDATE on them.
pub fn set_locked(state: &Entity<TableState<DataGrid>>, locked: Vec<usize>, cx: &mut App) {
    state.update(cx, |s, cx| {
        if let Some(e) = s.delegate_mut().editable.as_mut() {
            e.locked = locked;
            cx.notify();
        }
    });
}

/// ↵, a double-click or a typed character (`first`): edits the active
/// cell.
pub(super) fn begin(
    s: &mut TableState<DataGrid>,
    first: Option<String>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    if let Some(at) = s.delegate().active_cell() {
        begin_at(s, at, Place::Cell, first, window, cx);
    }
}

/// Opens the editor for cell (row, index into `data.columns`), drawn at
/// `place`.
fn begin_at(
    s: &mut TableState<DataGrid>,
    (row, i): (usize, usize),
    place: Place,
    first: Option<String>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let d = s.delegate();
    if d.editing.is_some() {
        return;
    }
    let Some(e) = &d.editable else {
        return;
    };
    let (Some(Some(column)), Some(value), Some(was)) =
        (e.columns.get(i), d.value(row, i), d.loaded_value(row, i))
    else {
        return;
    };
    if d.is_deleted(row) {
        return;
    }
    let value = value.clone();
    let menu = |how| Editing::new(place, (row, i), how, None);
    let editor = cell_edit::editor(e.dialect.as_ref(), column, &value, was);
    if first.is_none() && matches!(editor, Some(Editor::Menu(_) | Editor::Binary { .. })) {
        // A menu takes its keys through the grid: give it focus, which a
        // field's editor may have had.
        s.focus_handle(cx).focus(window, cx);
    }
    match editor {
        None => {}
        // A typed character doesn't pick from a menu.
        Some(Editor::Menu(_) | Editor::Binary { .. }) if first.is_some() => {}
        Some(Editor::Menu(choices)) => {
            let at = choices.iter().position(|c| c.current).unwrap_or(0);
            s.delegate_mut().editing = Some(menu(How::Menu(choices, at)));
        }
        Some(Editor::Binary { size, nullable }) => {
            s.delegate_mut().editing = Some(menu(How::Binary {
                size,
                nullable,
                at: 0,
            }));
        }
        Some(Editor::Typed(kind)) => {
            let select = first.is_none();
            let text = first.unwrap_or_else(|| cell_edit::opening_text(&value));
            if kind.boxed() || cell_edit::multi_line(&text) {
                let at = select.then_some(0..text.len());
                open_box(s, place, (row, i), kind, text, at, window, cx);
            } else {
                open_line(s, place, (row, i), kind, text, select, window, cx);
            }
        }
    }
    cx.notify();
}

/// The editor in the cell: `select` selects the text, else the caret
/// ends it.
#[allow(clippy::too_many_arguments)]
fn open_line(
    s: &mut TableState<DataGrid>,
    place: Place,
    at: (usize, usize),
    kind: Kind,
    text: String,
    select: bool,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let end = text.len();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
    input.update(cx, |i, cx| {
        i.focus(window, cx);
        // `default_value` leaves the caret at the start.
        i.set_selected_range(if select { 0..end } else { end..end }, cx);
    });
    let events = cx.subscribe_in(
        &input,
        window,
        |s: &mut TableState<DataGrid>, input, ev: &InputEvent, window, cx| {
            // A Blur can arrive after the editor has moved on.
            let current = matches!(&s.delegate().editing, Some(Editing { how: How::Line(e, _), .. }) if e == input);
            if current {
                typed_event(s, ev, window, cx);
            }
        },
    );
    let how = How::Line(input, kind);
    s.delegate_mut().editing = Some(Editing::new(place, at, how, Some(events)));
}

/// The multi-line box under the cell, with `text` and the selection `at`
/// (`None`: the caret at the end).
#[allow(clippy::too_many_arguments)]
fn open_box(
    s: &mut TableState<DataGrid>,
    place: Place,
    cell: (usize, usize),
    kind: Kind,
    text: String,
    at: Option<std::ops::Range<usize>>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let end = text.len();
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(1, BOX_LINES)
            .default_value(text)
    });
    input.update(cx, |i, cx| {
        i.focus(window, cx);
        i.set_selected_range(at.unwrap_or(end..end), cx);
    });
    let events = cx.subscribe_in(
        &input,
        window,
        |s: &mut TableState<DataGrid>, input, ev: &InputEvent, window, cx| {
            let current = matches!(&s.delegate().editing, Some(Editing { how: How::Box(e, _), .. }) if e == input);
            if current {
                typed_event(s, ev, window, cx);
            }
        },
    );
    let how = How::Box(input, kind);
    s.delegate_mut().editing = Some(Editing::new(place, cell, how, Some(events)));
}

/// Leaving the editor stages where it is; typing clears "Not a number".
/// (↵ is taken as the input's `Enter` action, not its later `PressEnter`
/// event: by then the key's "\n" has replaced a selected value.)
fn typed_event(
    s: &mut TableState<DataGrid>,
    ev: &InputEvent,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    match ev {
        InputEvent::Blur => finish(s, None, window, cx),
        InputEvent::Change => {
            if let Some(e) = s.delegate_mut().editing.as_mut()
                && e.invalid.is_some()
            {
                e.invalid = None;
                cx.notify();
            }
        }
        _ => {}
    }
}

/// A paste holding a line break moves the edit into the box, the paste
/// where the selection was.
pub(super) fn paste_to_box(
    s: &mut TableState<DataGrid>,
    pasted: &str,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let Some(Editing {
        place,
        row,
        col,
        how: How::Line(input, kind),
        ..
    }) = s.delegate_mut().editing.take()
    else {
        return;
    };
    let (text, range) = {
        let i = input.read(cx);
        (i.value().to_string(), i.selected_range())
    };
    let (Some(before), Some(after)) = (text.get(..range.start), text.get(range.end..)) else {
        return;
    };
    let caret = before.len() + pasted.len();
    open_box(
        s,
        place,
        (row, col),
        kind,
        format!("{before}{pasted}{after}"),
        Some(caret..caret),
        window,
        cx,
    );
    cx.notify();
}

/// Stages a typed edit and closes the editor, then moves (`then`) and
/// gives the grid its keys back; leaves it open on "Not a number". With
/// no `then` (a click elsewhere), focus stays where the click put it.
pub(super) fn finish(
    s: &mut TableState<DataGrid>,
    then: Option<Move>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let Some(e) = s.delegate().editing.as_ref() else {
        return;
    };
    let (text, kind) = match &e.how {
        How::Line(i, k) => (i.read(cx).value().to_string(), *k),
        How::Box(i, k) => (i.read(cx).value().to_string(), *k),
        How::Menu(..) | How::Binary { .. } => return,
    };
    let (row, col, place) = (e.row, e.col, e.place);
    let before = s.delegate().value(row, col).cloned().unwrap_or(Value::Null);
    match cell_edit::typed(kind, &before, &text) {
        Err(invalid) => {
            if let Some(e) = s.delegate_mut().editing.as_mut() {
                e.invalid = Some(invalid);
                e.calendar = None;
            }
        }
        Ok(staged) => {
            if let Some(v) = staged {
                s.delegate_mut().stage(row, col, v);
            }
            s.delegate_mut().editing = None;
            if place == Place::Detail {
                // Tab and ⇧Tab go on to the next field that can be
                // edited; ↵ gives the grid its keys back.
                let next = match then {
                    Some(Move::Right) => s.delegate().next_editable(row, col, true),
                    Some(Move::Left) => s.delegate().next_editable(row, col, false),
                    _ => None,
                };
                match next {
                    Some(i) => begin_at(s, (row, i), Place::Detail, None, window, cx),
                    None if then.is_some() => s.focus_handle(cx).focus(window, cx),
                    None => {}
                }
            } else if let Some(to) = then {
                move_by(s, to, false, cx);
                s.focus_handle(cx).focus(window, cx);
            }
        }
    }
    cx.notify();
}

/// A click in the grid outside the open editor (`here`: the clicked cell)
/// stages it, as leaving it does, and gives the grid its keys. `false`
/// while the editor stays (not a number), so the click does nothing else.
pub(super) fn leave_editor(
    s: &mut TableState<DataGrid>,
    here: Option<(usize, usize)>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) -> bool {
    let Some(e) = s.delegate().editing.as_ref() else {
        return true;
    };
    if Some((e.row, e.col)) == here {
        return true;
    }
    if !close_editor(s, window, cx) {
        return false;
    }
    s.focus_handle(cx).focus(window, cx);
    true
}

/// Closes the open editor: a menu is dismissed, a typed value staged.
/// `false` when it stays open (not a number, not JSON).
fn close_editor(
    s: &mut TableState<DataGrid>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) -> bool {
    match s.delegate().editing.as_ref().map(|e| &e.how) {
        None => return true,
        Some(How::Menu(..) | How::Binary { .. }) => s.delegate_mut().editing = None,
        Some(_) => finish(s, None, window, cx),
    }
    !s.delegate().is_editing()
}

/// Esc: closes the editor, staging nothing.
pub(super) fn cancel(
    s: &mut TableState<DataGrid>,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    if s.delegate_mut().editing.take().is_some() {
        s.focus_handle(cx).focus(window, cx);
        cx.notify();
    }
}

/// Picks line `ix` of the open menu.
pub(super) fn pick(
    s: &mut TableState<DataGrid>,
    ix: usize,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let Some(Editing {
        row,
        col,
        how: How::Menu(choices, _),
        ..
    }) = s.delegate_mut().editing.take()
    else {
        return;
    };
    if let Some(c) = choices.into_iter().nth(ix) {
        s.delegate_mut().stage(row, col, c.value);
    }
    s.focus_handle(cx).focus(window, cx);
    cx.notify();
}

/// Picks line `at` of a binary cell's menu: Load from File… (0) or Set
/// NULL (1).
pub(super) fn pick_binary(
    s: &mut TableState<DataGrid>,
    at: usize,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let Some(Editing { row, col, .. }) = s.delegate_mut().editing.take() else {
        return;
    };
    s.focus_handle(cx).focus(window, cx);
    cx.notify();
    if at == 1 {
        s.delegate_mut().stage(row, col, Value::Null);
        return;
    }
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Load".into()),
    });
    // The row is held by its key: the page can change while the panel is
    // open.
    let target = s.delegate().cell_target(row, col);
    cx.spawn(async move |this, cx| {
        if let Ok(Ok(Some(paths))) = chosen.await
            && let Some(path) = paths.into_iter().next()
            && let Some(this) = this.upgrade()
            && let Some(target) = target
        {
            cx.update(|cx| load_file_into(&this, target, col, path, cx));
        }
    })
    .detach();
}

/// Reads the file at `path` off the UI thread and stages its bytes into
/// the cell (row, index into `data().columns`), or says under the cell why
/// it can't.
pub fn load_file(
    state: &Entity<TableState<DataGrid>>,
    row: usize,
    col: usize,
    path: std::path::PathBuf,
    cx: &mut App,
) {
    if let Some(target) = state.read(cx).delegate().cell_target(row, col) {
        load_file_into(state, target, col, path, cx);
    }
}

/// As `load_file`, into the cell `target` names, wherever its row is when
/// the bytes are read; nowhere if it has gone.
fn load_file_into(
    state: &Entity<TableState<DataGrid>>,
    target: crate::model::grid::revision::Target,
    col: usize,
    path: std::path::PathBuf,
    cx: &mut App,
) {
    let read = cx
        .background_executor()
        .spawn(async move { cell_edit::read_file(&path) });
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let read = read.await;
        let _ = state.update(cx, |s, cx| {
            let Some((row, _)) = s.delegate().line_at(&target) else {
                return;
            };
            match read {
                Ok(bytes) => s.delegate_mut().stage(row, col, bytes),
                Err(refused) => s.delegate_mut().notice = Some((row, col, refused.message())),
            }
            cx.notify();
        });
    })
    .detach();
}

/// A click on a row detail field: stages any open edit, then
/// edits the active row's column `i` in the panel. `false` when it can't
/// be edited (the panel opens the viewer instead).
pub fn edit_in_detail(
    state: &Entity<TableState<DataGrid>>,
    i: usize,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    state.update(cx, |s, cx| {
        let Some((row, _)) = s.delegate().active_cell() else {
            return false;
        };
        if !s.delegate().can_edit(row, i) {
            return false;
        }
        if let Some(e) = s.delegate().editing.as_ref() {
            if (e.row, e.col, e.place) == (row, i, Place::Detail) {
                return true;
            }
            if !close_editor(s, window, cx) {
                // Not a number or not JSON: that editor stays.
                return true;
            }
        }
        begin_at(s, (row, i), Place::Detail, None, window, cx);
        cx.notify();
        true
    })
}

/// The editor of the row detail field for column `i`, `width` wide, when
/// it is open there: the grid's own editors, drawn in the box.
pub fn detail_editor(
    s: &mut TableState<DataGrid>,
    i: usize,
    width: f32,
    p: &Palette,
    cx: &mut Context<TableState<DataGrid>>,
) -> Option<AnyElement> {
    let e = s
        .delegate()
        .editing
        .as_ref()
        .filter(|e| e.col == i && e.place == Place::Detail)?;
    let row = e.row;
    let field = div()
        .id(("detail-editor", i))
        .relative()
        .h(px(metrics::ROW))
        .w(px(width))
        .flex()
        .items_center();
    Some(match &e.how {
        How::Line(input, kind) => {
            editing_line(field, input, *kind, e.invalid, e.calendar, p, cx).into_any_element()
        }
        How::Box(input, _) => field
            .bg(color(p.panel))
            .child(ring(p.focus))
            .child(editing_box(input, width, e.invalid, p, cx))
            .into_any_element(),
        How::Menu(choices, at) => field
            .bg(color(p.panel))
            .px(px(metrics::SPACE[2]))
            .border(px(metrics::FRAME))
            .border_color(color(p.focus))
            .child(
                s.delegate()
                    .value(row, i)
                    .and_then(|v| v.grid_text().map(|t| t.into_owned()))
                    .unwrap_or_else(|| null_text(cx).into()),
            )
            .child(editing_menu(choices, *at, (row, i), p, cx))
            .into_any_element(),
        How::Binary { size, nullable, at } => field
            .bg(color(p.panel))
            .border(px(metrics::FRAME))
            .border_color(color(p.focus))
            .child(editing_binary(size, *nullable, *at, p, cx))
            .into_any_element(),
    })
}
