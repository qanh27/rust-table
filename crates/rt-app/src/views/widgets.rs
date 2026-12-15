//! M1-44 check: gpui-component's grid, single-line input and SQL editor in
//! our theme, side by side (`RT_VIEW=widgets`). Compared with `DESIGN.md`
//! by snapshot in both themes; replaced by the real views as they land.

use gpui_kit::component::input::{Editor, EditorState, Input, InputState};
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::*;

use crate::fonts;
use crate::theme::{Theme, color, metrics, type_scale};

const ROWS: [[Option<&str>; 4]; 5] = [
    [
        Some("1"),
        Some("Ada Lovelace"),
        Some("1,284.50"),
        Some("2026-12-01"),
    ],
    [Some("2"), Some("Grace Hopper"), None, Some("2026-12-02")],
    [Some("3"), Some(""), Some("18,400.00"), None],
    [
        Some("4"),
        Some("Edsger Dijkstra"),
        Some("77.10"),
        Some("2026-12-04"),
    ],
    [
        Some("5"),
        Some("Barbara Liskov"),
        Some("2,940.00"),
        Some("2026-12-05"),
    ],
];

struct Rows;

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        4
    }

    fn rows_count(&self, _: &App) -> usize {
        ROWS.len()
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        let name = ["id", "name", "total", "created"][ix];
        Column::new(name, name).width(px(140.))
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        match ROWS[row][col] {
            Some(text) => div().child(text.to_string()),
            None => div().text_color(color(p.null)).italic().child("NULL"),
        }
    }
}

pub struct Widgets {
    table: Entity<TableState<Rows>>,
    input: Entity<InputState>,
    editor: Entity<EditorState>,
}

impl Widgets {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| TableState::new(Rows, window, cx));
        let input = cx.new(|cx| InputState::new(window, cx).default_value("Grace Hopper"));
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .default_value(
                    "-- open orders\nSELECT id, name, total\nFROM orders\nWHERE total > 100.5 AND name <> 'x'\nORDER BY created DESC;\n",
                )
        });
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        Widgets {
            table,
            input,
            editor,
        }
    }
}

impl Render for Widgets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[4]))
            .p(px(metrics::SPACE[6]))
            .pt(px(metrics::TITLE_BAR))
            .bg(color(p.ground))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .text_color(color(p.ink))
            .child(
                div().h(px(190.)).child(
                    DataTable::new(&self.table)
                        .with_size(Size::XSmall)
                        .bordered(true),
                ),
            )
            .child(
                // The cell editor as the grid will host it (DESIGN.md, Grid →
                // Editing): panel ground, 2px inset focus ring, value 600.
                div()
                    .w(px(180.))
                    .h(px(metrics::ROW))
                    .px(px(metrics::SPACE[0]))
                    .flex()
                    .items_center()
                    .bg(color(p.panel))
                    .border_2()
                    .border_color(color(p.focus))
                    .font(fonts::ui(FontWeight::SEMIBOLD))
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            .with_size(Size::XSmall),
                    ),
            )
            .child(div().h(px(150.)).child(Editor::new(&self.editor).h_full()))
    }
}
