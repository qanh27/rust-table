//! Form layout (`DESIGN.md`, Connections window → form): 150px right-aligned
//! labels, 28px field boxes, two pairs to a row, sections opened by a rule
//! and a bold icon heading, checkboxes, field errors.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fonts;
use crate::theme::{Palette, color, metrics, radius, type_scale};

pub const LABEL: f32 = 150.0;

/// A sheet's or window's row: the label right-aligned in `muted` in a
/// `label_width` column, then the content.
pub fn row(label: &'static str, label_width: f32, content: AnyElement, p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[3]))
        .child(self::label(label.into(), label_width, p))
        .child(content)
}

/// A field box: 28px, `panel`, 1px `rule` (or `err`), 2px corners.
pub fn field(p: &Palette) -> Div {
    div()
        .h(px(metrics::CONTROL))
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[1]))
        .px(px(metrics::SPACE[2]))
        .bg(color(p.panel))
        .border_1()
        .border_color(color(p.rule))
        .rounded(radius())
        .min_w_0()
        .overflow_hidden()
}

/// One cell of a row: label and what goes in the field column.
pub struct Cell {
    pub label: SharedString,
    pub content: AnyElement,
    pub error: Option<SharedString>,
}

impl Cell {
    pub fn new(label: impl Into<SharedString>, content: impl IntoElement) -> Self {
        Cell {
            label: label.into(),
            content: content.into_any_element(),
            error: None,
        }
    }

    pub fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
        self.error = error.map(Into::into);
        self
    }
}

/// Cells two to a row; a row's errors go under it.
pub fn grid(cells: Vec<Cell>, p: &Palette) -> Div {
    let mut out = div()
        .flex()
        .flex_col()
        .gap(px(metrics::SPACE[3]))
        .mb(px(metrics::FORM_SECTION));
    let mut cells = cells.into_iter().peekable();
    while cells.peek().is_some() {
        let pair: Vec<Cell> = cells.by_ref().take(2).collect();
        let errors: Vec<(usize, SharedString)> = pair
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.error.clone().map(|e| (i, e)))
            .collect();
        let mut row = div().flex().items_center().gap(px(metrics::SPACE[5]));
        let filled = pair.len();
        for cell in pair {
            row = row
                .child(label(cell.label, LABEL, p))
                .child(div().flex_1().min_w_0().child(cell.content));
        }
        if filled == 1 {
            row = row
                .child(div().w(px(LABEL)).flex_none())
                .child(div().flex_1());
        }
        out = out.child(row);
        if !errors.is_empty() {
            let mut line = div()
                .flex()
                .gap(px(metrics::SPACE[5]))
                .mt(px(-metrics::SPACE[1]));
            for i in 0..2 {
                let message = errors.iter().find(|(j, _)| *j == i).map(|(_, e)| e.clone());
                line = line.child(div().w(px(LABEL)).flex_none()).child(
                    div()
                        .flex_1()
                        .text_size(px(type_scale::META))
                        .text_color(color(p.err))
                        .when_some(message, |d, m| d.child(m)),
                );
            }
            out = out.child(line);
        }
    }
    out
}

/// A label, right-aligned in `muted` in a column `width` wide.
fn label(text: SharedString, width: f32, p: &Palette) -> Div {
    div()
        .w(px(width))
        .flex_none()
        .text_right()
        .text_color(color(p.muted))
        .child(text)
}

/// A section heading: 1px `rule` above, bold, with an icon.
pub fn section(title: &str, icon: IconName, p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[3]))
        .border_t_1()
        .border_color(color(p.rule))
        .pt(px(metrics::SPACE[4]))
        .mb(px(metrics::SPACE[4]))
        .font(fonts::ui(FontWeight::BOLD))
        .child(Icon::new(icon).size_3p5())
        .child(title.to_string())
}

/// A checkbox and its label; the caller adds `on_click`.
pub fn checkbox(id: impl Into<ElementId>, checked: bool, text: &str, p: &Palette) -> Stateful<Div> {
    super::tab_stop(div().id(id), p)
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[2]))
        .cursor_pointer()
        .child(
            div()
                .size(px(metrics::CHECKBOX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius())
                .border_1()
                .map(|b| {
                    if checked {
                        b.bg(color(p.line)).border_color(color(p.line)).child(
                            Icon::new(IconName::Check)
                                .size_2p5()
                                .text_color(color(p.on_line)),
                        )
                    } else {
                        b.bg(color(p.panel)).border_color(color(p.rule))
                    }
                }),
        )
        .child(text.to_string())
}
