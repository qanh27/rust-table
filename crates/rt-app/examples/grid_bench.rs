//! The app's `DataGrid` on a 300-column fixture (10,000 rows of
//! mixed types, NULLs, long and multi-line text).
//!
//! Interactive: `cargo run -p rt-app --example grid_bench --release`
//! Benchmark:   `RT_SCROLL_BENCH=1 cargo run -p rt-app --example grid_bench --release`
//!   flings vertically, horizontally, then both (as Spike A), prints frame
//!   times and RSS, and quits. Done when every phase holds 60 fps or more.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::table::TableState;
use gpui_kit::*;
use rt_app::components::data_grid::{DataGrid, GridData, table};
use rt_app::model::grid::GridColumn;
use rt_app::shell::theme::{self, Appearance};
use rt_core::{ColumnMeta, ColumnType, TypeCategory, Value};

const ROWS: usize = 10_000;
const COLS: usize = 300;

fn fixture() -> GridData {
    let kinds = [
        ("int8", TypeCategory::Numeric),
        ("text", TypeCategory::Text),
        ("timestamptz", TypeCategory::DateTime),
        ("numeric(12,2)", TypeCategory::Numeric),
        ("bool", TypeCategory::Bool),
        ("jsonb", TypeCategory::Json),
    ];
    let columns = (0..COLS)
        .map(|i| {
            let (ty, category) = kinds[i % kinds.len()];
            let meta = ColumnMeta {
                name: format!("column_{i}"),
                ty: ColumnType {
                    engine_name: ty.into(),
                    category,
                },
                origin: None,
                nullable: None,
            };
            GridColumn::from_meta(&meta, i == 0)
        })
        .collect();
    // Values come from a shared pool, like a page already in memory.
    let pool: Vec<Value> = (0..4096)
        .map(|i| match i % 9 {
            0 => Value::Null,
            1 => Value::text(&format!("{}", i * 7919)),
            2 => Value::text("Harbour Freight Co"),
            3 => Value::text("2026-12-06 09:41:00+13"),
            4 => Value::text(&format!("{}.50", i * 13)),
            5 => Value::text("line one\nline two\tand a tab"),
            6 => Value::text(&"a long value ".repeat(40)),
            7 => Value::Bytes(Arc::from(&[0xDE, 0xAD, 0xBE, 0xEF][..])),
            _ => Value::text("{\"k\": 1, \"tags\": [\"x\", \"y\"]}"),
        })
        .collect();
    let rows = (0..ROWS)
        .map(|r| {
            (0..COLS)
                .map(|c| pool[(r * 31 + c) % pool.len()].clone())
                .collect()
        })
        .collect();
    GridData { columns, rows }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Vertical,
    Horizontal,
    Diagonal,
}

struct Bench {
    started: Instant,
    last: Instant,
    frames: Vec<(Phase, Duration)>,
}

struct Root {
    table: Entity<TableState<DataGrid>>,
    bench: Option<Bench>,
    y: f32,
    x: f32,
}

impl Root {
    fn phase(&self) -> Option<Phase> {
        let t = self.bench.as_ref()?.started.elapsed().as_secs_f32();
        match t {
            t if t < 5.0 => Some(Phase::Vertical),
            t if t < 9.0 => Some(Phase::Horizontal),
            t if t < 13.0 => Some(Phase::Diagonal),
            _ => None,
        }
    }

    fn report(&self, cx: &mut App) {
        let Some(bench) = &self.bench else { return };
        let rss_kb = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0);
        for phase in [Phase::Vertical, Phase::Horizontal, Phase::Diagonal] {
            // The first second (first layout, font cache) was never recorded.
            let mut ms: Vec<f64> = bench
                .frames
                .iter()
                .filter(|(p, _)| *p == phase)
                .map(|(_, d)| d.as_secs_f64() * 1000.0)
                .collect();
            if ms.is_empty() {
                continue;
            }
            let total: f64 = ms.iter().sum();
            ms.sort_by(f64::total_cmp);
            let pct = |p: f64| ms[((ms.len() as f64 - 1.0) * p) as usize];
            let over = ms.iter().filter(|m| **m > 16.7).count();
            println!(
                "{phase:?}: {} frames, {:.0} fps avg, p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms, max {:.1} ms, {over} frames > 16.7 ms",
                ms.len(),
                ms.len() as f64 / (total / 1000.0),
                pct(0.5),
                pct(0.95),
                pct(0.99),
                ms[ms.len() - 1]
            );
        }
        println!(
            "RSS: {} MB; scrolled to row ~{}",
            rss_kb / 1024,
            (self.y / 26.0) as u64
        );
        cx.quit();
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(phase) = self.phase() {
            let now = Instant::now();
            let bench = self.bench.as_mut().unwrap();
            let warm = bench.started.elapsed() < Duration::from_secs(1);
            if !warm {
                bench.frames.push((phase, now - bench.last));
            }
            bench.last = now;
            if matches!(phase, Phase::Vertical | Phase::Diagonal) {
                self.y += 40.0;
            }
            if matches!(phase, Phase::Horizontal | Phase::Diagonal) {
                self.x += 30.0;
            }
            let state = self.table.read(cx);
            state
                .vertical_scroll_handle
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.), px(-self.y)));
            state
                .horizontal_scroll_handle
                .set_offset(point(px(-(self.x % 40_000.0)), px(0.)));
            window.request_animation_frame();
        } else if self.bench.is_some() {
            self.report(cx);
        }
        div().size_full().child(table(&self.table))
    }
}

fn main() {
    application()
        .with_assets(rt_app::shell::assets::AppAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            theme::install(Appearance::Film, cx);
            rt_app::shell::fonts::load(cx).unwrap();
            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            let bench = std::env::var_os("RT_SCROLL_BENCH").is_some();
            let data = fixture();
            open_window(options, cx, |window, cx| {
                let table = DataGrid::state(data, Default::default(), None, window, cx);
                cx.new(|_| Root {
                    table,
                    bench: bench.then(|| Bench {
                        started: Instant::now(),
                        last: Instant::now(),
                        frames: Vec::new(),
                    }),
                    y: 0.0,
                    x: 0.0,
                })
            })
            .unwrap();
            cx.activate(true);
        });
}
