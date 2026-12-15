//! Popup fields (`DESIGN.md` field-popup): a `raised` field with a chevron
//! that opens a menu of choices below it. The view keeps which popup is
//! open; these draw the trigger and the menu.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::components::form::field;
use crate::fonts;
use crate::theme::{Palette, color, elevation, metrics, radius, shadow, type_scale};

/// What choosing an entry does to the view.
pub type Pick<V> = std::rc::Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>;

/// One entry: its label, whether it is the current one, and its action.
pub struct Choice<V> {
    pub label: AnyElement,
    pub chosen: bool,
    pub pick: Pick<V>,
    /// A 1px `rule` separates it from the entries above (the cell
    /// editor's Set NULL).
    pub rule_above: bool,
    /// A line that tells, not a choice: no hover, no click (a binary
    /// cell's size).
    pub info: bool,
}

impl<V> Choice<V> {
    /// A plain choice: no rule above it, pickable.
    pub fn new(label: AnyElement, chosen: bool, pick: Pick<V>) -> Self {
        Choice {
            label,
            chosen,
            pick,
            rule_above: false,
            info: false,
        }
    }
}

/// The trigger: the current choice and a chevron. The caller adds
/// `on_click` (to open its menu) and the menu as a child.
pub fn trigger(id: impl Into<ElementId>, current: AnyElement, p: &Palette) -> Stateful<Div> {
    super::tab_stop(field(p).id(id), p)
        .relative()
        .bg(color(p.raised))
        .cursor_pointer()
        .child(div().flex_1().min_w_0().child(current))
        .child(
            Icon::new(IconName::ChevronsUpDown)
                .size_3p5()
                .text_color(color(p.muted)),
        )
}

/// ↑ / ↓ on a focused trigger (`DESIGN.md`, Keyboard): the previous /
/// next choice, menu open or not. Add with `on_key_down`.
pub fn steps<V: 'static>(
    choices: &[Choice<V>],
    cx: &mut Context<V>,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    let picks: Vec<(bool, Pick<V>)> = choices
        .iter()
        .filter(|c| !c.info)
        .map(|c| (c.chosen, c.pick.clone()))
        .collect();
    let view = cx.weak_entity();
    move |ev, window, cx| {
        let k = &ev.keystroke;
        if k.modifiers.modified() || (k.key != "up" && k.key != "down") {
            return;
        }
        cx.stop_propagation();
        let at = picks.iter().position(|(chosen, _)| *chosen);
        let to = match (at, k.key == "down") {
            (None, _) => 0,
            (Some(i), true) => (i + 1).min(picks.len().saturating_sub(1)),
            (Some(i), false) => i.saturating_sub(1),
        };
        if at == Some(to) {
            return;
        }
        if let Some((_, pick)) = picks.get(to) {
            let pick = pick.clone();
            let _ = view.update(cx, |v, cx| {
                pick(v, window, cx);
                cx.notify();
            });
        }
    }
}

/// The open menu, below its trigger (`DESIGN.md`: `panel`, 1px `rule`,
/// menu shadow, 26px rows, the current one `sel` 700). A choice runs its
/// pick, then `close`; a click outside runs `close`.
pub fn menu<V: 'static>(
    choices: Vec<Choice<V>>,
    close: fn(&mut V),
    p: &Palette,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    menu_at(choices, metrics::CONTROL, close, p, cx)
}

/// [`menu`], `top` px below the top of what it opens from (a 26px grid
/// cell's editor menu, M3-06).
pub fn menu_at<V: 'static>(
    choices: Vec<Choice<V>>,
    top: f32,
    close: fn(&mut V),
    p: &Palette,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let sel = p.sel;
    let rule = p.rule;
    let mut menu = div()
        .absolute()
        .top(px(top))
        .left_0()
        .min_w(px(metrics::MENU_MIN))
        .py(px(metrics::SPACE[0]))
        .bg(color(p.panel))
        .border_1()
        .border_color(color(p.rule))
        .rounded(radius())
        .shadow(shadow(elevation::MENU))
        .text_color(color(p.ink))
        .text_size(px(type_scale::BODY));
    for (i, c) in choices.into_iter().enumerate() {
        let pick = c.pick;
        if c.rule_above {
            menu = menu.child(
                div()
                    .my(px(metrics::SPACE[0]))
                    .h(px(metrics::RULE))
                    .bg(color(rule)),
            );
        }
        let line = div()
            .id(i)
            .h(px(metrics::ROW))
            .px(px(metrics::SPACE[3]))
            .flex()
            .items_center()
            .child(c.label);
        menu = menu.child(if c.info {
            line
        } else {
            line.when(c.chosen, |d| {
                d.bg(color(sel)).font(fonts::ui(FontWeight::BOLD))
            })
            .hover(move |s| s.bg(color(sel)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                close(this);
                pick(this, window, cx);
                cx.notify();
            }))
        });
    }
    deferred(
        menu.occlude()
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                close(this);
                cx.notify();
            })),
    )
}
