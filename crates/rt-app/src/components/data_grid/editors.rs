//! Drawing the open cell editor: one line, the multi-line box, binary, the choices menu, and tags.

use super::*;

/// The 22px tag under a cell or the box ("Not a number", "Not JSON: …",
/// a file not loaded), in `ink` (`err`) on `panel`.
pub(super) fn tag(text: impl Into<SharedString>, p: &Palette) -> impl IntoElement {
    deferred(tag_box(text, p).top(px(metrics::ROW)).left_0())
}

/// The "Not a number" / "Not JSON" tag itself, in `err` on `panel`; its
/// caller places it.
fn tag_box(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .absolute()
        .h(px(TAG_HEIGHT))
        .px(px(metrics::SPACE[2]))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .bg(color(p.panel))
        .border_1()
        .border_color(color(p.err))
        .text_color(color(p.err))
        .font(fonts::ui(FontWeight::NORMAL))
        .text_size(px(type_scale::META))
        .child(text.into())
}

/// The 2px inset ring of an open editor, in `ink`.
pub(super) fn ring(ink: u32) -> Div {
    div()
        .absolute()
        .inset_0()
        .border(px(metrics::FRAME))
        .border_color(color(ink))
}

/// The editor in the cell (`DESIGN.md`, Grid → Editing): `panel`, a 2px
/// inset ring (`err` on "Not a number"), the value 600. The input's own
/// 4px padding plus the cell's keeps the text where it was. A date cell
/// has its calendar icon at the right, and the calendar under it.
pub(super) fn editing_line(
    cell: Stateful<Div>,
    input: &Entity<InputState>,
    kind: Kind,
    invalid: Option<Invalid>,
    calendar: Option<Date>,
    p: &Palette,
    cx: &mut Context<TableState<DataGrid>>,
) -> Stateful<Div> {
    let grid = cx.entity();
    let ring = if invalid.is_some() { p.err } else { p.focus };
    let has_calendar = matches!(kind, Kind::Date { calendar: true, .. });
    let cell = cell
        .key_context(CELL_EDITOR)
        .px(px(metrics::SPACE[3] - INPUT_PADDING))
        .bg(color(p.panel))
        .font(fonts::ui(FontWeight::SEMIBOLD))
        .text_size(px(type_scale::BODY))
        .text_color(color(p.ink))
        // While the calendar is open its keys move the day, not the caret.
        .capture_action(cx.listener(|s, _: &MoveLeft, _, cx| calendar_step(s, -1, 0, cx)))
        .capture_action(cx.listener(|s, _: &MoveRight, _, cx| calendar_step(s, 1, 0, cx)))
        .capture_action(cx.listener(|s, _: &MoveUp, _, cx| calendar_step(s, -7, 0, cx)))
        .capture_action(cx.listener(|s, _: &MoveDown, _, cx| calendar_step(s, 7, 0, cx)))
        .capture_action(cx.listener(|s, _: &MovePageUp, _, cx| calendar_step(s, 0, -1, cx)))
        .capture_action(cx.listener(|s, _: &MovePageDown, _, cx| calendar_step(s, 0, 1, cx)))
        .capture_action(cx.listener(|s, _: &Enter, window, cx| {
            if let Some(day) = s.delegate().calendar() {
                pick_day(s, day, window, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|s, _: &Escape, _, cx| {
            if let Some(e) = s.delegate_mut().editing.as_mut()
                && e.calendar.take().is_some()
            {
                cx.notify();
                cx.stop_propagation();
            }
        }))
        .on_action(cx.listener(|s, _: &OpenCalendar, _, cx| toggle_calendar(s, cx)))
        .on_action(cx.listener(|s, _: &Escape, window, cx| cancel(s, window, cx)))
        // ↵ stages and moves down (the input passes its `Enter` on).
        .on_action(cx.listener(|s, _: &Enter, window, cx| finish(s, Some(Move::Down), window, cx)))
        .on_action(
            cx.listener(|s, _: &IndentInline, window, cx| finish(s, Some(Move::Right), window, cx)),
        )
        .on_action(
            cx.listener(|s, _: &OutdentInline, window, cx| finish(s, Some(Move::Left), window, cx)),
        )
        .child(
            div().flex_1().min_w_0().child(
                Input::new(input)
                    .appearance(false)
                    .with_size(SIZE)
                    .on_paste(move |item, window, cx| {
                        let Some(text) = item.text().filter(|t| cell_edit::multi_line(t)) else {
                            return false;
                        };
                        grid.update(cx, |s, cx| paste_to_box(s, &text, window, cx));
                        true
                    }),
            ),
        )
        .when(has_calendar, |d| {
            let muted = p.muted;
            let ink = p.ink;
            d.child(
                div()
                    .id("calendar")
                    .flex_none()
                    .px(px(INPUT_PADDING))
                    .text_color(color(muted))
                    .hover(move |s| s.text_color(color(ink)))
                    .cursor_pointer()
                    .child(Icon::new(IconName::Calendar).size(px(CALENDAR_ICON)))
                    // Keep the editor's focus (the grid would take it).
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|s, _, _, cx| toggle_calendar(s, cx))),
            )
        })
        .child(self::ring(ring))
        .when_some(invalid, |d, i| d.child(tag(i.message(), p)));
    let Some(keyed) = calendar else {
        return cell;
    };
    let shown = cell_edit::date_in(&input.read(cx).value()).map(|(d, _)| d);
    cell.child(calendar_panel(keyed, shown, p, cx))
}

/// The multi-line box under the cell (`DESIGN.md`, Multi-line value).
pub(super) fn editing_box(
    input: &Entity<TextareaState>,
    width: f32,
    invalid: Option<Invalid>,
    p: &Palette,
    cx: &mut Context<TableState<DataGrid>>,
) -> impl IntoElement {
    let border = if invalid.is_some() { p.err } else { p.focus };
    deferred(
        div()
            .absolute()
            .top(px(metrics::ROW))
            .left_0()
            .w(px(width))
            .p(px(metrics::SPACE[0]))
            .bg(color(p.panel))
            .border(px(metrics::FRAME))
            .border_color(color(border))
            .shadow(shadow(elevation::MENU))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .text_color(color(p.ink))
            .occlude()
            .on_action(cx.listener(|s, _: &Escape, window, cx| cancel(s, window, cx)))
            // ⌘↵ stages: the box keeps a plain ↵ (a new line) and passes
            // only ⌘↵ on as `Enter`.
            .on_action(
                cx.listener(|s, _: &Enter, window, cx| finish(s, Some(Move::Down), window, cx)),
            )
            .child(Textarea::new(input).appearance(false).with_size(SIZE))
            // "Not JSON: …" under the box.
            .when_some(invalid, |d, i| {
                d.child(
                    tag_box(i.message(), p)
                        .top(relative(1.))
                        .left(px(-metrics::FRAME))
                        .mt(px(metrics::FRAME)),
                )
            }),
    )
}

/// A binary cell's menu (`DESIGN.md`, Binary): the size, not pickable;
/// Load from File…; Set NULL when the column takes it.
pub(super) fn editing_binary(
    size: &str,
    nullable: bool,
    at: usize,
    p: &Palette,
    cx: &mut Context<TableState<DataGrid>>,
) -> impl IntoElement + use<> {
    let (muted, null) = (p.muted, p.null);
    let mut items = vec![popup::Choice {
        label: div()
            .text_color(color(muted))
            .child(size.to_string())
            .into_any_element(),
        chosen: false,
        rule_above: false,
        info: true,
        pick: std::rc::Rc::new(|_: &mut TableState<DataGrid>, _, _| {}),
    }];
    let line = |ix: usize, label: AnyElement| popup::Choice {
        label,
        chosen: ix == at,
        rule_above: true,
        info: false,
        pick: std::rc::Rc::new(move |s: &mut TableState<DataGrid>, window, cx| {
            pick_binary(s, ix, window, cx)
        }),
    };
    items.push(line(0, "Load from File…".into_any_element()));
    if nullable {
        items.push(line(
            1,
            div()
                .text_color(color(null))
                .child("Set NULL")
                .into_any_element(),
        ));
    }
    // A click outside closes it, as the bool and enum menu does.
    popup::menu_at(
        items,
        metrics::ROW,
        |s: &mut TableState<DataGrid>| s.delegate_mut().editing = None,
        p,
        cx,
    )
}

/// A bool or enum cell's menu: the current value checked, the keys' line
/// `sel`, Set NULL after a rule.
pub(super) fn editing_menu(
    choices: &[cell_edit::Choice],
    at: usize,
    (row, col): (usize, usize),
    p: &Palette,
    cx: &mut Context<TableState<DataGrid>>,
) -> impl IntoElement + use<> {
    let null = p.null;
    let items = choices
        .iter()
        .enumerate()
        .map(|(ix, c)| {
            let value = c.value.clone();
            let mark = div()
                .w(px(type_scale::BODY))
                .flex_none()
                .when(c.current, |d| {
                    d.child(Icon::new(IconName::Check).size(px(type_scale::BODY)))
                });
            let label = div()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[1]))
                .child(mark)
                .child(c.label.clone())
                .when(c.null, |d| d.text_color(color(null)));
            popup::Choice {
                label: label.into_any_element(),
                chosen: ix == at,
                rule_above: c.null,
                info: false,
                pick: std::rc::Rc::new(move |s: &mut TableState<DataGrid>, window, cx| {
                    s.delegate_mut().stage(row, col, value.clone());
                    s.focus_handle(cx).focus(window, cx);
                }),
            }
        })
        .collect();
    popup::menu_at(
        items,
        metrics::ROW,
        |s: &mut TableState<DataGrid>| s.delegate_mut().editing = None,
        p,
        cx,
    )
}
