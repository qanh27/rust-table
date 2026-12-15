//! The date editor's calendar (M3-21): opening it, its keys, picking a day, drawing it.

use super::*;

/// ⌥↓ or the calendar icon: opens a date cell's calendar on the day in
/// its text (else today), or closes it.
pub(super) fn toggle_calendar(
    s: &mut TableState<DataGrid>,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let Some(Editing {
        how: How::Line(input, Kind::Date { calendar: true, .. }),
        ..
    }) = &s.delegate().editing
    else {
        return;
    };
    let text = input.read(cx).value().to_string();
    let day = cell_edit::date_in(&text).map_or_else(cell_edit::today, |(d, _)| d);
    if let Some(e) = s.delegate_mut().editing.as_mut() {
        e.calendar = match e.calendar {
            Some(_) => None,
            None => Some(day),
        };
    }
    cx.notify();
}

/// A key while the calendar is open moves its day: `days`, `months`.
/// `false` (the key is the editor's) when it is closed.
fn calendar_key(
    s: &mut TableState<DataGrid>,
    days: i64,
    months: i64,
    cx: &mut Context<TableState<DataGrid>>,
) -> bool {
    let Some(day) = s
        .delegate_mut()
        .editing
        .as_mut()
        .and_then(|e| e.calendar.as_mut())
    else {
        return false;
    };
    *day = cell_edit::step(*day, days, months);
    cx.notify();
    true
}

/// A caret key in a date editor: the calendar's day when it is open (the
/// key goes no further), else the caret's.
pub(super) fn calendar_step(
    s: &mut TableState<DataGrid>,
    days: i64,
    months: i64,
    cx: &mut Context<TableState<DataGrid>>,
) {
    if calendar_key(s, days, months, cx) {
        cx.stop_propagation();
    }
}

/// Picks `day`: the editor's text gets it, keeping the time typed after
/// the date, and the calendar closes; the editor stays to stage.
pub(super) fn pick_day(
    s: &mut TableState<DataGrid>,
    day: Date,
    window: &mut Window,
    cx: &mut Context<TableState<DataGrid>>,
) {
    let Some(Editing {
        how: How::Line(input, Kind::Date { date_only, .. }),
        ..
    }) = &s.delegate().editing
    else {
        return;
    };
    let (input, date_only) = (input.clone(), *date_only);
    let text = cell_edit::with_day(&input.read(cx).value(), day, date_only);
    let end = text.len();
    input.update(cx, |i, cx| {
        i.set_value(text, window, cx);
        i.set_selected_range(end..end, cx);
        i.focus(window, cx);
    });
    if let Some(e) = s.delegate_mut().editing.as_mut() {
        e.calendar = None;
    }
    cx.notify();
}

/// A date cell's calendar (`DESIGN.md`, Date and time): the month of
/// `keyed` (the keys' day, ringed), `shown` (the editor's day) filled,
/// today in `focus`.
pub(super) fn calendar_panel(
    keyed: Date,
    shown: Option<Date>,
    p: &Palette,
    cx: &mut Context<TableState<DataGrid>>,
) -> impl IntoElement {
    let today = cell_edit::today();
    let (faint, focus, panel, ink, muted, line) =
        (p.faint, p.focus, p.panel, p.ink, p.muted, p.line);
    let arrow = |id: &'static str, icon: IconName, months: i64| {
        div()
            .id(id)
            .size(px(CALENDAR_ARROW))
            .flex()
            .items_center()
            .justify_center()
            .text_color(color(muted))
            .hover(move |s| s.text_color(color(ink)))
            .cursor_pointer()
            .child(Icon::new(icon).size(px(CALENDAR_ICON)))
            .on_click(cx.listener(move |s, _, _, cx| {
                calendar_key(s, 0, months, cx);
            }))
    };
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .pb(px(metrics::SPACE[1]))
        .child(
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .child(cell_edit::month_title(keyed)),
        )
        .child(
            div()
                .flex()
                .child(arrow("prev-month", IconName::ChevronLeft, -1))
                .child(arrow("next-month", IconName::ChevronRight, 1)),
        );
    let weekdays = div()
        .flex()
        .children(["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].map(|d| {
            div()
                .w(px(CALENDAR_DAY.0))
                .flex()
                .justify_center()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::BLOCK_LABEL))
                .text_color(color(faint))
                .child(d)
        }));
    let days = cell_edit::weeks(keyed);
    let week = |w: &[Date]| {
        div().flex().children(w.iter().map(|&day| {
            let chosen = Some(day) == shown;
            let ink = if chosen {
                panel
            } else if day == today {
                focus
            } else if day.month() != keyed.month() {
                faint
            } else {
                ink
            };
            div()
                .id(SharedString::from(format!("day-{day}")))
                .w(px(CALENDAR_DAY.0))
                .h(px(CALENDAR_DAY.1))
                .flex()
                .items_center()
                .justify_center()
                .font(fonts::mono(FontWeight::NORMAL))
                .text_color(color(ink))
                .when(chosen, |d| d.bg(color(focus)))
                .when(day == keyed && !chosen, |d| {
                    d.border_1().border_color(color(focus))
                })
                .cursor_pointer()
                .child(day.day().to_string())
                .on_click(cx.listener(move |s, _, window, cx| pick_day(s, day, window, cx)))
        }))
    };
    deferred(
        div()
            .absolute()
            .top(px(metrics::ROW))
            .left_0()
            .p(px(metrics::SPACE[2]))
            .bg(color(panel))
            .border_1()
            .border_color(color(line))
            .rounded(radius())
            .shadow(shadow(elevation::MENU))
            .text_color(color(ink))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .occlude()
            // Keep the editor's focus (the grid would take it).
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(header)
            .child(weekdays)
            .children(days.chunks(7).map(week)),
    )
}
