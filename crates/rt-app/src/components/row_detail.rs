//! The row detail panel: the active row as
//! one field per column, in the right panel. A click on a value edits it
//! when the table is editable (`EditRowValue`), else opens it in the
//! cell viewer; the expand icon always opens the viewer (`ViewRowValue`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::Value;

use crate::components::{frame, panel_header};
use crate::model::grid;
use crate::shell::actions::{EditRowValue, FollowReference, ViewRowValue};
use crate::shell::fonts;
use crate::shell::theme::{Palette, color, metrics, radius, type_scale};

/// A value box shows at most this many lines.
const VALUE_LINES: usize = 4;

/// A value box's width in a panel `panel` wide: the panel's less its inset.
pub fn value_width(panel: f32) -> f32 {
    panel - 2. * metrics::SPACE[4]
}

/// One column of the row.
pub struct Field<'a> {
    pub name: &'a str,
    /// The type as the grid's header gives it.
    pub hint: &'a str,
    pub not_null: bool,
    /// What the field shows: the staged edit, else the value as loaded.
    pub value: &'a Value,
    /// Whether `value` is a staged edit (drawn Clouded).
    pub staged: bool,
    /// Its index in the grid's data, for the viewer.
    pub column: usize,
}

/// No row selected.
pub fn empty(p: &Palette) -> Div {
    frame(p).justify_center().items_center().child(
        div()
            .px(px(metrics::SPACE[4]))
            .text_color(color(p.muted))
            .child("Select a row to see it here"),
    )
}

/// `editable`: the rows are an editable table's. `editor`: the column whose
/// field has the open editor, and that editor. `referenced`: the keys into
/// the row, one line each ("order_lines: 4"), under the fields.
pub fn panel(
    title: String,
    fields: Vec<Field>,
    editable: bool,
    editor: Option<(usize, AnyElement)>,
    null: SharedString,
    referenced: Vec<String>,
    p: &Palette,
) -> Div {
    let n = fields.len();
    let sub = format!(
        "{} · {}",
        crate::model::text::plural(n as u64, "column"),
        if editable { "editable" } else { "read-only" }
    );
    let mut editor = editor;
    frame(p).child(panel_header(title, sub, p)).child(
        div()
            .id("row-detail-fields")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(metrics::SPACE[4]))
            .pb(px(metrics::SPACE[4]))
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[1]))
            .children(fields.into_iter().map(|f| {
                let open = editor.take_if(|(i, _)| *i == f.column).map(|(_, el)| el);
                field(f, open, null.clone(), p)
            }))
            .when(!referenced.is_empty(), |d| {
                d.child(references(referenced, p))
            }),
    )
}

fn field(f: Field, editor: Option<AnyElement>, null: SharedString, p: &Palette) -> Div {
    let column = f.column;
    let value = match grid::shown_lines(f.value, VALUE_LINES) {
        None => div()
            .font(fonts::ui_italic(FontWeight::NORMAL))
            .text_color(color(if f.staged { p.rev } else { p.null }))
            .child(null),
        Some(text) => div().line_clamp(VALUE_LINES).child(text),
    };
    div()
        .flex()
        .flex_col()
        .gap(px(metrics::NUDGE))
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(px(metrics::SPACE[1]))
                .child(
                    div()
                        .flex_none()
                        .font(fonts::ui(FontWeight::BOLD))
                        .child(f.name.to_string()),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font(fonts::mono(FontWeight::NORMAL))
                        .text_size(px(type_scale::META))
                        .text_color(color(p.faint))
                        .child(f.hint.to_string()),
                )
                .when(f.not_null, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .font(fonts::ui(FontWeight::BOLD))
                            .text_size(px(type_scale::BLOCK_LABEL))
                            .text_color(color(p.faint))
                            .child("NOT NULL"),
                    )
                }),
        )
        .child(match editor {
            Some(open) => open,
            None => value_box(f.staged, column, value, p).into_any_element(),
        })
}

/// The value as a box: a click edits it (or views it), the expand icon
/// views it.
fn value_box(staged: bool, column: usize, value: Div, p: &Palette) -> Stateful<Div> {
    div()
        .id(("row-detail-value", column))
        .group("row-detail-value")
        .relative()
        .px(px(metrics::SPACE[2]))
        .py(px(metrics::SPACE[0]))
        .pr(px(metrics::SPACE[5]))
        .bg(color(if staged { p.rev_tint } else { p.panel }))
        .border_1()
        .border_color(color(p.hair))
        .rounded(radius())
        .cursor_pointer()
        .when(staged, |d| {
            d.text_color(color(p.rev)).font(fonts::ui(FontWeight::BOLD))
        })
        .child(value)
        .child(
            div()
                .id(("row-detail-view", column))
                .absolute()
                .top(px(metrics::SPACE[0]))
                .right(px(metrics::SPACE[0]))
                .invisible()
                .group_hover("row-detail-value", |s| s.visible())
                .child(
                    Icon::new(IconName::Maximize)
                        .size_3()
                        .text_color(color(p.muted)),
                )
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    window.dispatch_action(Box::new(ViewRowValue { column }), cx)
                }),
        )
        .on_click(move |_, window, cx| {
            window.dispatch_action(Box::new(EditRowValue { column }), cx)
        })
}

/// "Referenced by": a line per key into the row; a click opens the rows
/// it counts (`FollowReference`).
fn references(lines: Vec<String>, p: &Palette) -> Div {
    div()
        .mt(px(metrics::SPACE[3]))
        .flex()
        .flex_col()
        .gap(px(metrics::NUDGE))
        .child(
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::BLOCK_LABEL))
                .text_color(color(p.faint))
                .child("REFERENCED BY"),
        )
        .children(lines.into_iter().enumerate().map(|(line, text)| {
            div()
                .id(("referenced-by", line))
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[1]))
                .cursor_pointer()
                .text_color(color(p.ink))
                .hover(|d| d.text_color(color(p.focus)))
                .child(Icon::new(IconName::Link).size(px(type_scale::META)))
                .child(div().min_w_0().truncate().child(text))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(FollowReference { line }), cx);
                })
        }))
}
