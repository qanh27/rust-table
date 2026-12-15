//! Pieces shared by views, drawn from `DESIGN.md` § Components. Colours,
//! type and spacing come from `theme.rs` only.

pub mod confirm_dialog;
pub mod data_grid;
pub mod filter_bar;
pub mod form;
pub mod popup;
pub mod revision_table;
pub mod row_detail;
pub mod sql_editor;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::EnvTag;

use crate::connection_list::env_label;
use crate::fonts;
use crate::theme::{Palette, color, metrics, radius, type_scale};

/// Environment plate: production filled, the others outlined
/// (`DESIGN.md`, The Production Plate Rule).
pub fn env_plate(env: EnvTag, p: &Palette) -> Div {
    let plate = || {
        div()
            .flex_none()
            .px(px(metrics::PLATE_X))
            .py(px(metrics::PLATE_Y))
            .rounded(radius())
            .border_1()
            .font(fonts::ui(FontWeight::BOLD))
            .text_size(px(type_scale::BLOCK_LABEL))
            .child(env_label(env))
    };
    let outline = |c: u32| plate().border_color(color(c)).text_color(color(c));
    match env {
        EnvTag::Production => plate()
            .bg(color(p.env_prod))
            .border_color(color(p.env_prod))
            .text_color(color(p.on_env_prod)),
        EnvTag::Staging => outline(p.warn),
        EnvTag::Development => outline(p.ok),
        EnvTag::Testing => outline(p.teal),
        EnvTag::Local => outline(p.faint),
    }
}

/// A control in the tab order (`DESIGN.md`, Keyboard): the `focus` ring
/// after a key moved focus to it; a click leaves focus where it was.
/// Space (and ↩ where no binding takes it) runs its `on_click`.
pub fn tab_stop(el: Stateful<Div>, p: &Palette) -> Stateful<Div> {
    let ring: Hsla = color(p.focus).into();
    el.tab_index(0)
        .focus_visible(move |s| {
            s.shadow(vec![BoxShadow {
                color: ring,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(metrics::FRAME),
                inset: false,
            }])
        })
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// Keeps ⇥ / ⇧⇥ inside `container` (a sheet): the next stop in it, wrapping.
pub fn trap(el: Div, container: &FocusHandle) -> Div {
    fn advance(
        container: &FocusHandle,
        step: fn(&mut Window, &mut App),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut seen = Vec::new();
        loop {
            step(window, cx);
            if container.contains_focused(window, cx) {
                return;
            }
            let now = window.focused(cx);
            if seen.contains(&now) {
                container.focus(window, cx);
                return;
            }
            seen.push(now);
        }
    }
    let (a, b) = (container.clone(), container.clone());
    el.on_action(move |_: &crate::actions::FocusNext, window, cx| {
        advance(&a, Window::focus_next, window, cx);
        cx.stop_propagation();
    })
    .on_action(move |_: &crate::actions::FocusPrevious, window, cx| {
        advance(&b, Window::focus_prev, window, cx);
        cx.stop_propagation();
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Normal,
    Primary,
    /// Only in confirmation sheets.
    Destructive,
    /// Transparent: toolbar and pager tools.
    Ghost,
    /// Issue on production (`rev`): only on the review sheet.
    Production,
}

/// A 28px button that dispatches `action` when clicked.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    kind: ButtonKind,
    action: Box<dyn Action>,
    p: &Palette,
) -> Stateful<Div> {
    let hover = match kind {
        ButtonKind::Primary => p.line,
        ButtonKind::Production => p.rev,
        _ => p.raised,
    };
    tab_stop(button_look(id, label, icon, kind, p), p)
        .cursor_pointer()
        .hover(move |s| s.bg(color(hover)))
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

/// One segment: its label, whether it is on, and its action (`None`:
/// unavailable).
pub type Segment = (&'static str, bool, Option<Box<dyn Action>>);

/// A segmented control (`DESIGN.md`, Segmented control): 1px `rule`
/// border, 2px corners; the "on" segment is `line` with `on-line` 700, the
/// others `muted`. Each segment dispatches its action; one without is
/// unavailable (45% opacity).
pub fn segmented(id: &'static str, segments: Vec<Segment>, p: &Palette) -> Div {
    let mut d = div()
        .flex_none()
        .flex()
        .border_1()
        .border_color(color(p.rule))
        .rounded(px(metrics::RADIUS));
    for (i, (label, on, action)) in segments.into_iter().enumerate() {
        let seg = div()
            .id((id, i))
            .px(px(metrics::SPACE[4]))
            .py(px(metrics::SPACE[0]))
            .map(|d| match action {
                Some(action) => tab_stop(d, p)
                    .cursor_pointer()
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(action.boxed_clone(), cx)
                    }),
                None => d.opacity(0.45),
            });
        d = d.child(
            if on {
                seg.bg(color(p.line))
                    .text_color(color(p.on_line))
                    .font(fonts::ui(FontWeight::BOLD))
            } else {
                seg.text_color(color(p.muted))
                    .hover(|s| s.bg(color(p.raised)))
            }
            .child(label),
        );
    }
    d
}

/// The same button, unavailable: 45% opacity, nothing on click.
pub fn button_off(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    kind: ButtonKind,
    p: &Palette,
) -> Stateful<Div> {
    button_look(id, label, icon, kind, p).opacity(0.45)
}

fn button_look(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    kind: ButtonKind,
    p: &Palette,
) -> Stateful<Div> {
    let (bg, border, fg, weight) = match kind {
        ButtonKind::Normal => (p.panel, p.rule, p.ink, FontWeight::MEDIUM),
        ButtonKind::Primary => (p.line, p.line, p.on_line, FontWeight::BOLD),
        ButtonKind::Destructive => (p.panel, p.err, p.err, FontWeight::BOLD),
        ButtonKind::Ghost => (p.ground, p.ground, p.ink, FontWeight::MEDIUM),
        ButtonKind::Production => (p.rev, p.rev, p.on_rev, FontWeight::BOLD),
    };
    let label: SharedString = label.into();
    let icon_only = label.is_empty();
    div()
        .id(id)
        .flex_none()
        .h(px(metrics::CONTROL))
        .px(px(metrics::SPACE[3]))
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[1]))
        .rounded(radius())
        .border_1()
        .border_color(color(border))
        .bg(color(bg))
        .text_color(color(fg))
        .font(fonts::ui(weight))
        .text_size(px(type_scale::BODY))
        .when(kind == ButtonKind::Ghost, |b| {
            b.bg(gpui_kit::transparent_black())
                .border_color(gpui_kit::transparent_black())
        })
        .when_some(icon, |b, icon| {
            b.child(Icon::new(icon).size_3p5().text_color(color(fg)))
        })
        .when(icon_only, |b| b.px(px(metrics::SPACE[1])))
        .when(!icon_only, |b| b.child(label))
}

/// Block label over a list section, with an optional count right-aligned.
pub fn group_label(label: &str, count: Option<usize>, p: &Palette) -> Div {
    div()
        .flex()
        .justify_between()
        .px(px(metrics::SPACE[4]))
        .pt(px(metrics::SPACE[3]))
        .pb(px(metrics::SPACE[0]))
        .font(fonts::ui(FontWeight::BOLD))
        .text_size(px(type_scale::GROUP_LABEL))
        .text_color(color(p.faint))
        .child(label.to_uppercase())
        .when_some(count, |d, n| d.child(n.to_string()))
}

/// Error banner (`DESIGN.md`, Banners): bold lead, detail, actions right.
/// The outlined note under the form's actions (`DESIGN.md`, Connections
/// window → Test): `ok` with a check, or `err` with the class in 700, its
/// hint, and the driver's message in `muted`.
pub fn note(note: &crate::connect_result::Note, p: &Palette) -> Div {
    use crate::connect_result::Note;
    let base = div()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[2]))
        .px(px(metrics::SPACE[3]))
        .py(px(metrics::SPACE[1]))
        .border_1()
        .rounded(radius())
        .text_color(color(p.ink));
    match note {
        Note::Ok(text) => base
            .border_color(color(p.ok))
            .child(
                Icon::new(IconName::CircleCheck)
                    .size_3p5()
                    .text_color(color(p.ok)),
            )
            .child(text.clone()),
        Note::Failed {
            title,
            hint,
            detail,
        } => base.max_w_full().border_color(color(p.err)).child(
            // One line each, wrapping inside the note's column: a long
            // driver message must not run off.
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_color(color(p.err))
                        .child(title.clone()),
                )
                .child(div().child(hint.clone()))
                .when_some(detail.clone(), |d, detail| {
                    d.child(div().text_color(color(p.muted)).child(detail))
                }),
        ),
    }
}

pub fn error_banner(
    lead: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    p: &Palette,
) -> Div {
    banner(
        IconName::TriangleAlert,
        p.err,
        p.err_tint,
        lead.into(),
        detail.into(),
        p,
    )
}

/// The read-only banner (`DESIGN.md`, Read-only banner, M3-13): neutral,
/// the lock icon, "Read-only." then why.
pub fn read_only_banner(detail: impl Into<SharedString>, p: &Palette) -> Div {
    banner(
        IconName::Lock,
        p.muted,
        p.raised,
        "Read-only.".into(),
        detail.into(),
        p,
    )
}

/// A strip across the top of a view: an icon, the lead in bold, then the
/// detail.
fn banner(
    icon: IconName,
    icon_ink: u32,
    ground: u32,
    lead: SharedString,
    detail: SharedString,
    p: &Palette,
) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[3]))
        .px(px(metrics::SPACE[5]))
        .py(px(metrics::SPACE[3]))
        .border_b_1()
        .border_color(color(p.rule))
        .bg(color(ground))
        .text_color(color(p.ink))
        .child(Icon::new(icon).size_4().text_color(color(icon_ink)))
        .child(
            div()
                .flex_1()
                .flex()
                .gap(px(metrics::SPACE[0]))
                .child(div().font(fonts::ui(FontWeight::BOLD)).child(lead))
                .child(div().child(detail)),
        )
}

/// The panel's frame: `ground` with a `rule` left edge, as wide as the box
/// it is put in (the right panel's dragged width).
pub(crate) fn frame(p: &Palette) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(color(p.ground))
        .border_l_1()
        .border_color(color(p.rule))
}

/// A right panel's heading: its title (bold, ellipsised) and a muted line
/// under it (the row detail, the revision table).
pub(crate) fn panel_header(
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    p: &Palette,
) -> Div {
    div()
        .flex_none()
        .px(px(metrics::SPACE[4]))
        .pt(px(metrics::SPACE[4]))
        .pb(px(metrics::SPACE[2]))
        .child(
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::PANEL_TITLE))
                .truncate()
                .child(title.into()),
        )
        .child(div().text_color(color(p.muted)).child(sub.into()))
}

/// A quiet button: 22px, `ink` text, no border, `raised` on hover (the
/// title block's Cancel, Load more, Show in Finder). Dispatches `action`.
pub fn quiet_button(
    id: impl Into<ElementId>,
    label: &'static str,
    action: Box<dyn Action>,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(metrics::QUIET_BUTTON))
        .px(px(metrics::SPACE[2]))
        .flex()
        .items_center()
        .rounded(radius())
        .cursor_pointer()
        .text_color(color(p.ink))
        .hover(|s| s.bg(color(p.raised)))
        .child(label)
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

/// SQL shown as code: mono at `size` on `ground`, in a 1px `hair` box
/// (the review sheets, the structure tab's DDL).
pub fn code_box(size: f32, p: &Palette) -> Div {
    div()
        .bg(color(p.ground))
        .border_1()
        .border_color(color(p.hair))
        .rounded(radius())
        .font(crate::fonts::mono(FontWeight::NORMAL))
        .text_size(px(size))
}

/// The title strip of a window with one job (Settings, About): its
/// title, centred, under the traffic lights.
pub fn window_title(title: &'static str, p: &Palette) -> Div {
    div()
        .h(px(metrics::TITLE_BAR))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .bg(color(p.chrome))
        .border_b_1()
        .border_color(color(p.rule))
        .font(crate::fonts::ui(FontWeight::BOLD))
        .child(title)
}

/// Loading skeleton (`DESIGN.md`, Empty, loading and read-only states):
/// 10px `hair` bars of varied widths.
pub fn skeleton_bars(p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(metrics::SPACE[4]))
        .px(px(metrics::SPACE[5]))
        .children([0.6, 0.8, 0.45].map(|w| {
            div()
                .h(px(metrics::SKELETON_BAR))
                .w(relative(w))
                .rounded(radius())
                .bg(color(p.hair))
        }))
}

/// Empty state: a 16px 700 title, a muted line, actions below; centred.
pub fn empty_state(
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    p: &Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .max_w(px(metrics::EMPTY_MAX))
        .mx_auto()
        .px(px(metrics::SPACE[5]))
        .text_center()
        .text_color(color(p.muted))
        .child(
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::EMPTY_TITLE))
                .text_color(color(p.ink))
                .mb(px(metrics::SPACE[0]))
                .child(title.into()),
        )
        .child(div().child(detail.into()))
}

/// A revision cloud round `b` (`DESIGN.md`, Shapes): half circles of
/// about 4px radius bulging outward, 1.6px, overhanging by 3px across and
/// 4px up and down. Clockwise round the box, `sweep = true` bulges out.
pub fn cloud(b: Bounds<Pixels>) -> Option<Path> {
    let (ox, oy) = (px(metrics::CLOUD_OVERHANG.0), px(metrics::CLOUD_OVERHANG.1));
    let b = Bounds::from_corners(
        point(b.left() - ox, b.top() - oy),
        point(b.right() + ox, b.bottom() + oy),
    );
    let corners = [
        b.origin,
        b.top_right(),
        b.bottom_right(),
        b.bottom_left(),
        b.origin,
    ];
    let mut path = PathBuilder::stroke(px(metrics::CLOUD_STROKE));
    path.move_to(b.origin);
    for edge in corners.windows(2) {
        let (from, to) = (edge[0], edge[1]);
        let len = ((to.x - from.x).as_f32().powi(2) + (to.y - from.y).as_f32().powi(2)).sqrt();
        let n = (len / 8.).round().max(1.) as usize;
        let radius = px(len / n as f32 / 2.);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let at = point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            path.arc_to(point(radius, radius), px(0.), false, true, at);
        }
    }
    path.build().ok()
}

/// A delta (`DESIGN.md`, Shapes): an upward triangle 17 by 15px in `rev`
/// with line `n`'s numeral in `on-rev`.
pub fn delta(n: usize, p: &Palette) -> impl IntoElement {
    let fill_ink = p.rev;
    div()
        .relative()
        .flex_none()
        .w(px(metrics::DELTA.0))
        .h(px(metrics::DELTA.1))
        .flex()
        .justify_center()
        .items_end()
        .pb(px(1.))
        .child(
            canvas(
                |_, _, _| {},
                move |b, _, window, _| {
                    let mut path = PathBuilder::fill();
                    path.move_to(point(b.left() + b.size.width / 2., b.top()));
                    path.line_to(b.bottom_right());
                    path.line_to(b.bottom_left());
                    path.close();
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color(fill_ink));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .relative()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::DELTA))
                .line_height(px(type_scale::DELTA))
                .text_color(color(p.on_rev))
                .child(n.to_string()),
        )
}

/// The drafting grid behind result sets and forms (`DESIGN.md`, Layout):
/// 24px squares in 1px lines. Absolutely positioned; put it first.
pub fn drafting_grid(line: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let step = px(metrics::DRAFTING_GRID);
            let mut x = bounds.origin.x;
            while x < bounds.right() {
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.origin.y), size(px(1.), bounds.size.height)),
                    line,
                ));
                x += step;
            }
            let mut y = bounds.origin.y;
            while y < bounds.bottom() {
                window.paint_quad(fill(
                    Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, px(1.))),
                    line,
                ));
                y += step;
            }
        },
    )
    .absolute()
    .size_full()
}
