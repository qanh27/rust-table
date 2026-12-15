//! A sheet on the scrim (`DESIGN.md`, Connections window → Delete
//! confirmation, New SSH host, Password prompt): title, a muted line, body,
//! then Cancel and the choice. A destructive choice needs a click or ⌘⌫ and
//! ↵ cancels (`CONFIRM`); a safe one is primary and ↵ chooses it (`SHEET`).
//! Esc cancels. The owner handles `actions::{Confirm, Cancel}` and gives the
//! sheet focus while it is open.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{CONFIRM, Cancel, Confirm, SHEET};
use crate::components::{ButtonKind, button, button_off};
use crate::fonts;
use crate::theme::{Palette, color, elevation, metrics, radius, shadow, type_scale, with_alpha};

/// The confirm button's state.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    On,
    /// Shown, but it does nothing yet (a name to type first, M3-17).
    Off,
    /// None: a notice, closed with the first button (M3-17).
    Hidden,
}

pub struct ConfirmDialog {
    pub title: SharedString,
    pub subtitle: SharedString,
    pub body: AnyElement,
    pub confirm_label: SharedString,
    pub choice: Choice,
    pub destructive: bool,
    /// 420 px, or 520 px for a fingerprint.
    pub width: f32,
    /// The footer's first button; Cancel when `None`.
    pub other: Option<(SharedString, Box<dyn Action>)>,
    /// A button between that and the choice (Roll back).
    pub extra: Option<(SharedString, Box<dyn Action>)>,
    /// The choice is Issue on production (`rev`, needs ⌘↵ or a click).
    pub production: bool,
    /// At the footer's left (the review sheet's checkbox).
    pub aside: Option<AnyElement>,
}

impl ConfirmDialog {
    /// A sheet with Cancel and a safe, enabled choice, 420 px wide; a site
    /// sets what differs (`..ConfirmDialog::new(…)`).
    pub fn new(
        title: SharedString,
        subtitle: SharedString,
        body: AnyElement,
        confirm_label: SharedString,
    ) -> Self {
        ConfirmDialog {
            title,
            subtitle,
            body,
            confirm_label,
            choice: Choice::On,
            destructive: false,
            width: 420.,
            other: None,
            extra: None,
            production: false,
            aside: None,
        }
    }

    pub fn render(self, focus: &FocusHandle, p: &Palette) -> impl IntoElement {
        let (scrim, alpha) = elevation::SCRIM;
        div()
            .id("confirm-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(with_alpha(scrim, alpha))
            .flex()
            .justify_center()
            .pt(px(elevation::SHEET_TOP))
            .child(
                super::trap(div(), focus)
                    .track_focus(focus)
                    .key_context(if self.destructive || self.production {
                        CONFIRM
                    } else {
                        SHEET
                    })
                    .w(px(self.width))
                    .h_auto()
                    .flex()
                    .flex_col()
                    .self_start()
                    .bg(color(p.panel))
                    .border_1()
                    .border_color(color(p.line))
                    .rounded(radius())
                    .shadow(shadow(elevation::SHEET))
                    .child(
                        div()
                            .px(px(metrics::SPACE[6]))
                            .pt(px(metrics::SHEET_TOP))
                            .pb(px(metrics::SPACE[4]))
                            .border_b_1()
                            .border_color(color(p.rule))
                            .child(
                                div()
                                    .font(fonts::ui(FontWeight::BOLD))
                                    .text_size(px(type_scale::SHEET_TITLE))
                                    .child(self.title),
                            )
                            .child(
                                div()
                                    .mt(px(metrics::NUDGE))
                                    .text_color(color(p.muted))
                                    .child(self.subtitle),
                            ),
                    )
                    .child(
                        div()
                            .px(px(metrics::SPACE[6]))
                            .py(px(metrics::SPACE[5]))
                            .child(self.body),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(metrics::SPACE[2]))
                            .px(px(metrics::SPACE[6]))
                            .py(px(metrics::SPACE[5]))
                            .bg(color(p.ground))
                            .children(self.aside.map(|a| div().flex_1().child(a)))
                            .child({
                                let (label, action) = self
                                    .other
                                    .unwrap_or_else(|| ("Cancel".into(), Box::new(Cancel)));
                                button("cancel", label, None, ButtonKind::Normal, action, p)
                            })
                            .children(self.extra.map(|(label, action)| {
                                button("extra", label, None, ButtonKind::Normal, action, p)
                            }))
                            .map(|d| {
                                let icon = self.production.then_some(IconName::Stamp);
                                let kind = if self.production {
                                    ButtonKind::Production
                                } else if self.destructive {
                                    ButtonKind::Destructive
                                } else {
                                    ButtonKind::Primary
                                };
                                let label = self.confirm_label;
                                match self.choice {
                                    Choice::On => d.child(button(
                                        "confirm",
                                        label,
                                        icon,
                                        kind,
                                        Box::new(Confirm),
                                        p,
                                    )),
                                    Choice::Off => {
                                        d.child(button_off("confirm", label, icon, kind, p))
                                    }
                                    Choice::Hidden => d,
                                }
                            }),
                    ),
            )
    }
}
