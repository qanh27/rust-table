//! Spike B (M0-14): inline cell editing in gpui-component's DataTable.
//!
//! `cargo run -p rt-app --example spike_edit --release`
//! Double-click a cell to edit. Enter commits and moves down, Tab / Shift-Tab
//! commit and move right / left, Esc cancels, clicking elsewhere commits.
//! ⌘Z undoes inside the editor. Every commit is printed to stdout.
//! `RT_EDIT_NO_SELECT=1` opens the editor with the caret at the end instead of
//! selecting all (used to diff the cell before and after, for layout jump).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gpui_kit::component::input::{
    Escape, IndentInline, Input, InputEvent, InputState, OutdentInline,
};
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::*;

const ROWS: usize = 200;
const COLS: usize = 8;
const PAD_X: f32 = 4.0;

struct Editor {
    row: usize,
    col: usize,
    input: Entity<InputState>,
    _subscription: Subscription,
}

struct Grid {
    values: Vec<Vec<SharedString>>,
    editor: Option<Editor>,
}

impl Grid {
    fn new() -> Self {
        let words = [
            "Harbour Freight Co",
            "Ngata Logistics",
            "paid",
            "2026-12-06 09:41:00+13",
            "1284.50",
            "Tōkyō 東京",
            "Việt Nam",
            "{\"k\": 1}",
        ];
        let values = (0..ROWS)
            .map(|r| {
                (0..COLS)
                    .map(|c| SharedString::from(format!("{} {r}", words[(r + c) % words.len()])))
                    .collect()
            })
            .collect();
        Self {
            values,
            editor: None,
        }
    }
}

/// Open the editor on a cell, committing any open one first.
fn open(
    state: &mut TableState<Grid>,
    row: usize,
    col: usize,
    window: &mut Window,
    cx: &mut Context<TableState<Grid>>,
) {
    commit(state, cx);
    if row >= ROWS || col >= COLS {
        return;
    }
    let value = state.delegate().values[row][col].clone();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
    let select_all = std::env::var_os("RT_EDIT_NO_SELECT").is_none();
    input.update(cx, |s, cx| {
        s.focus(window, cx);
        if select_all {
            s.select_all(window, cx);
        }
    });
    let subscription = cx.subscribe_in(
        &input,
        window,
        move |state: &mut TableState<Grid>, input, event: &InputEvent, window, cx| {
            let current = state
                .delegate()
                .editor
                .as_ref()
                .is_some_and(|e| e.input == *input);
            match event {
                InputEvent::PressEnter { shift, .. } if current => {
                    let next = if *shift {
                        row.saturating_sub(1)
                    } else {
                        row + 1
                    };
                    open(state, next, col, window, cx);
                }
                InputEvent::Blur if current => commit(state, cx),
                _ => {}
            }
        },
    );
    state.delegate_mut().editor = Some(Editor {
        row,
        col,
        input,
        _subscription: subscription,
    });
    state.set_selected_cell(row, col, cx);
    cx.notify();
}

fn commit(state: &mut TableState<Grid>, cx: &mut Context<TableState<Grid>>) {
    if let Some(e) = state.delegate_mut().editor.take() {
        let value = e.input.read(cx).value();
        let old = std::mem::replace(
            &mut state.delegate_mut().values[e.row][e.col],
            value.clone(),
        );
        if old != value {
            println!("commit ({}, {}): {old:?} -> {value:?}", e.row, e.col);
        }
        cx.notify();
    }
}

fn cancel(state: &mut TableState<Grid>, cx: &mut Context<TableState<Grid>>) {
    if let Some(e) = state.delegate_mut().editor.take() {
        println!("cancel ({}, {})", e.row, e.col);
        cx.notify();
    }
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        COLS
    }

    fn rows_count(&self, _: &App) -> usize {
        ROWS
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        // We draw the cell padding ourselves, so the editor and the text share it.
        Column::new(format!("c{col_ix}"), format!("column_{col_ix}"))
            .width(px(180.))
            .p_0()
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let cell = div().size_full().flex().items_center().text_xs();
        match &self.editor {
            Some(e) if e.row == row && e.col == col => cell
                .on_action(cx.listener(|state, _: &Escape, _, cx| cancel(state, cx)))
                .on_action(cx.listener(move |state, _: &IndentInline, window, cx| {
                    open(state, row, col + 1, window, cx)
                }))
                .on_action(cx.listener(move |state, _: &OutdentInline, window, cx| {
                    if col > 0 {
                        open(state, row, col - 1, window, cx);
                    }
                }))
                // XSmall input: 4 px horizontal padding, 0 vertical, the same as the text cell.
                .child(
                    Input::new(&e.input)
                        .appearance(false)
                        .with_size(Size::XSmall),
                )
                .into_any_element(),
            _ => cell
                .px(px(PAD_X))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(self.values[row][col].clone())
                .into_any_element(),
        }
    }
}

struct Root {
    table: Entity<TableState<Grid>>,
    _subscription: Subscription,
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            DataTable::new(&self.table)
                .with_size(Size::XSmall)
                .bordered(true),
        )
    }
}

fn main() {
    application().run(|cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(1200.), px(700.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        open_window(options, cx, |window, cx| {
            let table = cx.new(|cx| TableState::new(Grid::new(), window, cx).cell_selectable(true));
            cx.new(|cx| {
                let subscription = cx.subscribe_in(
                    &table,
                    window,
                    |_: &mut Root, table, event: &TableEvent, window, cx| {
                        if let TableEvent::DoubleClickedCell(row, col) = *event {
                            table.update(cx, |state, cx| open(state, row, col, window, cx));
                        }
                    },
                );
                Root {
                    table,
                    _subscription: subscription,
                }
            })
        })
        .unwrap();
        cx.activate(true);
    });
}
