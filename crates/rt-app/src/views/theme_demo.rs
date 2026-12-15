//! M0-11/M0-12 demo: every token swatch in both themes, each type role, and a
//! column of numbers to check tabular figures. Replaced by the workspace in M1.

use gpui_kit::*;

use crate::fonts;
use crate::theme::{FILM, PRINT, Palette, color, metrics, radius, type_scale};

pub struct ThemeDemo;

impl Render for ThemeDemo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(sheet("Drafting film", &FILM))
            .child(sheet("Blueprint", &PRINT))
    }
}

fn sheet(title: &'static str, p: &'static Palette) -> impl IntoElement {
    let entries = p.entries();
    let (left, right) = entries.split_at(entries.len().div_ceil(2));
    let column = |items: &[(&'static str, u32)]| {
        div()
            .flex()
            .flex_col()
            .children(items.iter().map(|&(name, value)| swatch(p, name, value)))
    };
    let swatches = div()
        .flex()
        .flex_row()
        .gap(px(metrics::SPACE[6]))
        .child(column(left))
        .child(column(right));
    let numbers = ["1,284.50", "312.00", "18,400.00", "77.10", "2,940.00"].map(|n| {
        div()
            .h(px(metrics::ROW))
            .flex()
            .justify_end()
            .items_center()
            .text_color(color(p.ink))
            .child(n)
    });
    let roles: [(&str, f32, FontWeight); 6] = [
        ("Sheet title 19", type_scale::SHEET_TITLE, FontWeight::BOLD),
        ("Panel title 15", type_scale::PANEL_TITLE, FontWeight::BOLD),
        (
            "Body 13: Revision 4, 3 pending lines",
            type_scale::BODY,
            FontWeight::NORMAL,
        ),
        (
            "Grid header 12.5",
            type_scale::GRID_HEADER,
            FontWeight::BOLD,
        ),
        (
            "Meta 12: Rows 1 to 300 of about 48,210",
            type_scale::META,
            FontWeight::NORMAL,
        ),
        (
            "BLOCK LABEL 10.5",
            type_scale::BLOCK_LABEL,
            FontWeight::BOLD,
        ),
    ];
    div()
        .flex_1()
        .h_full()
        .flex()
        .flex_col()
        .bg(color(p.ground))
        .font(fonts::ui(FontWeight::NORMAL))
        .text_size(px(type_scale::BODY))
        .child(
            div()
                .h(px(metrics::TITLE_BAR))
                .flex_none()
                .pl(px(84.))
                .flex()
                .items_center()
                .bg(color(p.chrome))
                .border_b_1()
                .border_color(color(p.rule))
                .text_color(color(p.ink))
                .font(fonts::ui(FontWeight::BOLD))
                .child(title),
        )
        .child(
            div()
                .flex_1()
                .flex()
                .flex_row()
                .gap(px(metrics::SPACE[6]))
                .p(px(metrics::SPACE[5]))
                .child(swatches)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(metrics::SPACE[3]))
                        .children(roles.map(|(text, size, weight)| {
                            div()
                                .font(fonts::ui(weight))
                                .text_size(px(size))
                                .text_color(color(p.ink))
                                .child(text)
                        }))
                        .child(
                            div()
                                .font(fonts::mono(FontWeight::NORMAL))
                                .text_size(px(type_scale::CODE_EDITOR))
                                .text_color(color(p.syn_keyword))
                                .child("SELECT * FROM orders;"),
                        )
                        .child(
                            div()
                                .w(px(120.))
                                .p(px(metrics::SPACE[2]))
                                .bg(color(p.panel))
                                .border_1()
                                .border_color(color(p.rule))
                                .children(numbers),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(metrics::SPACE[2]))
                                .child(plate("PRODUCTION", p.env_prod, p.on_env_prod))
                                .child(plate("3", p.rev, p.on_rev))
                                .child(plate("Issue revision", p.line, p.on_line)),
                        ),
                ),
        )
}

fn plate(label: &'static str, bg: u32, fg: u32) -> impl IntoElement {
    div()
        .px(px(metrics::SPACE[1]))
        .py(px(3.))
        .rounded(radius())
        .bg(color(bg))
        .text_color(color(fg))
        .font(fonts::ui(FontWeight::BOLD))
        .text_size(px(type_scale::BLOCK_LABEL))
        .child(label)
}

fn swatch(p: &'static Palette, name: &'static str, value: u32) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(metrics::SPACE[2]))
        .h(px(metrics::ROW))
        .child(
            div()
                .w(px(36.))
                .h(px(18.))
                .rounded(radius())
                .border_1()
                .border_color(color(p.rule))
                .bg(color(value)),
        )
        .child(
            div()
                .font(fonts::ui(FontWeight::MEDIUM))
                .text_color(color(p.ink))
                .child(name),
        )
        .child(
            div()
                .font(fonts::mono(FontWeight::NORMAL))
                .text_size(px(type_scale::CODE))
                .text_color(color(p.muted))
                .child(format!("#{value:06X}")),
        )
}
