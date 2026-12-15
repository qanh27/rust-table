//! Spike A (M0-13): gpui-component's DataTable with 1M rows × 200 columns.
//!
//! Interactive: `cargo run -p rt-app --example spike_grid --release`
//! Benchmark:   `RT_SCROLL_BENCH=1 cargo run -p rt-app --example spike_grid --release`
//!   scrolls vertically (fling speed) for 4 s, then horizontally for 4 s, then
//!   diagonally for 4 s, prints frame-time stats and RSS, and quits.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use gpui_kit::component::Sizable as _;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::*;

const ROWS: usize = 1_000_000;
const COLS: usize = 200;
const POOL: usize = 4096;

/// Cell values come from a pool of pre-built strings, like values already in memory.
struct Grid {
    pool: Vec<SharedString>,
}

impl Grid {
    fn new() -> Self {
        let words = [
            "Harbour Freight Co",
            "Ngata Logistics",
            "paid",
            "2026-12-06 09:41:00+13",
            "1,284.50",
            "NULL",
            "MEL-2",
            "{\"k\": 1}",
        ];
        let pool = (0..POOL)
            .map(|i| {
                SharedString::from(format!("{} {}", words[i % words.len()], i * 7919 % 100_000))
            })
            .collect();
        Self { pool }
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
        let c = Column::new(format!("c{col_ix}"), format!("column_{col_ix}"))
            .width(px(140.))
            .resizable(true);
        if col_ix == 0 { c.fixed_left() } else { c }
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if col_ix == 0 {
            return SharedString::from(row_ix.to_string());
        }
        self.pool[(row_ix.wrapping_mul(31) + col_ix) % POOL].clone()
    }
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
    table: Entity<TableState<Grid>>,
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
            // About 4,800 px/s vertically at 120 Hz: a hard trackpad fling.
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
                .set_offset(point(px(-(self.x % 20_000.0)), px(0.)));
            window.request_animation_frame();
        } else if self.bench.is_some() {
            self.report(cx);
        }
        div().size_full().child(
            DataTable::new(&self.table)
                .with_size(gpui_kit::component::Size::XSmall)
                .bordered(true),
        )
    }
}

fn main() {
    application().run(|cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        let bench = std::env::var_os("RT_SCROLL_BENCH").is_some();
        open_window(options, cx, |window, cx| {
            let table = cx.new(|cx| TableState::new(Grid::new(), window, cx).col_resizable(true));
            cx.new(|_| Root {
                table,
                bench: bench.then(|| Bench {
                    started: Instant::now(),
                    last: Instant::now(),
                    frames: Vec::new(),
                }),
                // RT_SCROLL_START=<row> starts the benchmark deep in the table.
                y: std::env::var("RT_SCROLL_START")
                    .ok()
                    .and_then(|v| v.parse::<f32>().ok())
                    .unwrap_or(0.0)
                    * 26.0,
                x: 0.0,
            })
        })
        .unwrap();
        cx.activate(true);
    });
}
