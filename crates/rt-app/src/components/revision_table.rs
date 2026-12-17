//! The revision table: the pending
//! revision's numbered lines in the right panel, in the order it runs them.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::components::{frame, panel_header};
use crate::model::grid::revision::Line;
use crate::shell::actions::ShowRevisionLine;
use crate::shell::fonts;
use crate::shell::theme::{Palette, color, metrics, type_scale};

/// The pending revision as the panel shows it.
pub struct Pending {
    pub revision: u32,
    pub table: String,
    pub key: Vec<String>,
    pub lines: std::rc::Rc<Vec<Line>>,
    pub line_being_edited: Option<usize>,
    /// The failed statement's line numbers and its note.
    pub failed: Option<(Vec<usize>, String)>,
    /// A collection's documents: one transaction only where the server
    /// has them.
    pub documents: bool,
}

/// The delta column's width.
const NUMBER: f32 = 30.;

/// `revision`: its number. `line_being_edited`: the line whose cell has an
/// editor open (drawn faint until staged).
pub fn panel(pending: Pending, list_state: &ListState, p: &Palette) -> Div {
    let Pending {
        revision,
        table,
        key,
        lines,
        line_being_edited,
        failed,
        documents,
    } = pending;
    let head = |text: &'static str| {
        div()
            .font(fonts::ui(FontWeight::BOLD))
            .text_color(color(p.on_line))
            .child(text)
    };
    // Only the lines in view are laid out (a revision of
    // thousands of lines was drawn whole every frame).
    let palette = *p;
    let rows = list(list_state.clone(), move |i, _, _| {
        let Some(l) = lines.get(i) else {
            return div().into_any_element();
        };
        line_row(i, l.clone(), line_being_edited, failed.as_ref(), &palette).into_any_element()
    })
    .flex_1();
    let by = if key.is_empty() {
        String::new()
    } else {
        format!(" by {}", key.join(", "))
    };
    frame(p)
        .child(panel_header(
            format!("Revision {revision}, pending"),
            format!(
                "{table}{by} · {}",
                if documents {
                    "one transaction on a replica set"
                } else {
                    "runs as one transaction"
                }
            ),
            p,
        ))
        .child(
            div()
                .id("revision-lines")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .px(px(metrics::SPACE[4]))
                .pb(px(metrics::SPACE[4]))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .border(px(metrics::FRAME))
                        .border_color(color(p.frame))
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .bg(color(p.line))
                                .py(px(metrics::SPACE[0]))
                                .child(div().w(px(NUMBER)).flex().justify_center().child(head("#")))
                                .child(div().px(px(metrics::SPACE[2])).child(head("Change"))),
                        )
                        .child(rows),
                ),
        )
}

/// Line `i` (numbered `i + 1`) of the panel.
fn line_row(
    i: usize,
    l: Line,
    line_being_edited: Option<usize>,
    failed: Option<&(Vec<usize>, String)>,
    p: &Palette,
) -> Stateful<Div> {
    let n = i + 1;
    let editing = line_being_edited == Some(n);
    // A failed statement's lines: `err-tint`, the note under
    // the first.
    let (bad, note) = match failed {
        Some((lines, note)) if lines.contains(&n) => {
            (true, (lines.first() == Some(&n)).then(|| note.clone()))
        }
        _ => (false, None),
    };
    div()
        .id(("revision-line", n))
        .flex()
        .border_t_1()
        .border_color(color(p.rule))
        .cursor_pointer()
        .when(bad, |d| d.bg(color(p.err_tint)))
        .when(!bad, |d| d.hover(|d| d.bg(color(p.raised))))
        .on_click(move |_, window, cx| {
            window.dispatch_action(Box::new(ShowRevisionLine { line: n }), cx)
        })
        .child(
            div()
                .flex_none()
                .w(px(NUMBER))
                .py(px(metrics::SPACE[1]))
                .flex()
                .justify_center()
                .border_r_1()
                .border_color(color(p.rule))
                .map(|d| {
                    if editing {
                        d.text_size(px(type_scale::META))
                            .text_color(color(p.faint))
                            .child(n.to_string())
                    } else {
                        d.child(crate::components::delta(n, p))
                    }
                }),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .px(px(metrics::SPACE[2]))
                .py(px(metrics::SPACE[1]))
                .when(editing, |d| d.text_color(color(p.muted)))
                .child(div().truncate().child(l.title))
                .child(
                    div()
                        .truncate()
                        .text_size(px(type_scale::META))
                        .text_color(color(p.faint))
                        .child(l.detail),
                )
                .children(note.map(|n| {
                    div()
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_color(color(p.err))
                        .child(n)
                })),
        )
}
