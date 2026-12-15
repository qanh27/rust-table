//! Spike C: gpui-component's code editor on a 10k-line SQL file with
//! tree-sitter SQL highlighting and a completion provider over 50k identifiers.
//!
//! `cargo run -p rt-app --example spike_sql_editor --release` (`RT_LINES=n`
//! for another size).
//! Prints, per completion request, the query and the filter time. With
//! `RT_FRAME_LOG=<seconds>` it also redraws every frame and, after that many
//! seconds, prints the frame-time distribution and quits, so typing jank shows
//! as long frames.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{CompletionProvider, Editor, EditorState, Rope};
use gpui_kit::*;
use lsp_types::{CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse};

/// The document's lines: 10,000, or `RT_LINES`.
fn lines() -> usize {
    std::env::var("RT_LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000)
}
const IDENTIFIERS: usize = 50_000;
const MAX_ITEMS: usize = 200;
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn sql_document() -> String {
    let lines = lines();
    let mut s = String::with_capacity(lines * 48);
    let mut n = 0;
    while s.lines().count() < lines {
        s.push_str(&format!(
            "-- report {n}: open orders per customer\n\
             SELECT c.customer_id, c.name, count(o.order_id) AS open_orders, sum(o.total)::numeric(12, 2)\n\
             FROM customers_{a} AS c\n\
             JOIN orders_{a} o ON o.customer_id = c.customer_id AND o.status IN ('paid', 'packed')\n\
             WHERE c.created_at >= now() - interval '30 days' AND c.region = 'MEL-2'\n\
             GROUP BY 1, 2 HAVING count(*) > {n} ORDER BY open_orders DESC LIMIT 50;\n\
             INSERT INTO audit_log (event, payload) VALUES ('report', '{{\"n\": {n}}}'::jsonb);\n\
             UPDATE orders_{a} SET shipped_at = now() WHERE order_id = {n};\n\n",
            a = n % 97
        ));
        n += 1;
    }
    s.lines().take(lines).collect::<Vec<_>>().join("\n")
}

fn identifiers() -> Arc<Vec<String>> {
    let stems = [
        "customer",
        "order",
        "invoice",
        "shipment",
        "product",
        "warehouse",
        "payment",
        "refund",
        "address",
        "carrier",
    ];
    let tails = [
        "id",
        "name",
        "total",
        "status",
        "created_at",
        "updated_at",
        "region",
        "code",
        "notes",
        "amount",
    ];
    Arc::new(
        (0..IDENTIFIERS)
            .map(|i| {
                format!(
                    "{}_{}_{}",
                    stems[i % stems.len()],
                    tails[(i / stems.len()) % tails.len()],
                    i / 100
                )
            })
            .collect(),
    )
}

struct Identifiers {
    names: Arc<Vec<String>>,
}

impl CompletionProvider for Identifiers {
    fn completions(
        &self,
        _text: &Rope,
        _offset: usize,
        trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let query = trigger.trigger_character.unwrap_or_default().to_lowercase();
        let names = self.names.clone();
        // Filter off the UI thread: the editor awaits the task.
        cx.background_spawn(async move {
            let t = Instant::now();
            let mut items = Vec::new();
            let mut matched = 0usize;
            for name in names.iter() {
                if name.starts_with(&query) || (query.len() > 2 && name.contains(&query)) {
                    matched += 1;
                    if items.len() < MAX_ITEMS {
                        items.push(CompletionItem {
                            label: name.clone(),
                            kind: Some(CompletionItemKind::FIELD),
                            ..Default::default()
                        });
                    }
                }
            }
            println!(
                "completion at {:.2} s {query:?}: {matched} matches, filtered in {:.2} ms",
                START.get().map_or(0.0, |s| s.elapsed().as_secs_f64()),
                t.elapsed().as_secs_f64() * 1000.0
            );
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text.chars().all(|c| c.is_alphanumeric() || c == '_')
    }
}

struct Root {
    editor: Entity<EditorState>,
    frames: Vec<Duration>,
    started: Instant,
    last: Instant,
    log_for: Option<Duration>,
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(limit) = self.log_for {
            let now = Instant::now();
            let frame = now - self.last;
            if frame > Duration::from_micros(16_700) && self.frames.len() > 120 {
                println!(
                    "  long frame {:.1} ms at {:.2} s",
                    frame.as_secs_f64() * 1000.0,
                    (now - self.started).as_secs_f64()
                );
            }
            self.frames.push(frame);
            self.last = now;
            if now - self.started > limit {
                self.report();
                cx.quit();
            } else {
                window.request_animation_frame();
            }
        }
        div().size_full().child(Editor::new(&self.editor).h_full())
    }
}

impl Root {
    fn report(&self) {
        // Skip the first second: first layout and the initial parse.
        let mut ms: Vec<f64> = self
            .frames
            .iter()
            .skip(120)
            .map(|d| d.as_secs_f64() * 1000.0)
            .collect();
        if ms.is_empty() {
            return;
        }
        ms.sort_by(f64::total_cmp);
        let pct = |p: f64| ms[((ms.len() as f64 - 1.0) * p) as usize];
        println!(
            "frames: {}, p50 {:.1} ms, p99 {:.1} ms, max {:.1} ms, {} over 16.7 ms",
            ms.len(),
            pct(0.5),
            pct(0.99),
            ms[ms.len() - 1],
            ms.iter().filter(|m| **m > 16.7).count()
        );
    }
}

fn main() {
    let doc = sql_document();
    let names = identifiers();
    println!(
        "document: {} lines, {} KB; {} identifiers",
        doc.lines().count(),
        doc.len() / 1024,
        names.len()
    );
    application().run(move |cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        open_window(options, cx, move |window, cx| {
            let editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language("sql")
                    .line_number(true)
                    .default_value(doc);
                state.lsp_mut().completion_provider = Some(Rc::new(Identifiers { names }));
                state
            });
            editor.update(cx, |s, cx| s.focus(window, cx));
            let _ = START.set(Instant::now());
            let log_for = std::env::var("RT_FRAME_LOG")
                .ok()
                .and_then(|v| v.parse().ok())
                .map(Duration::from_secs);
            cx.new(|_| Root {
                editor,
                frames: Vec::new(),
                started: Instant::now(),
                last: Instant::now(),
                log_for,
            })
        })
        .unwrap();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
        // RT_WARM=1: the app's launch warm-up (`rt_app::shell::warm`), to compare
        // the first keystroke's frame with and without it.
        if std::env::var_os("RT_WARM").is_some() {
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                cx.update(|_| rt_app::shell::warm::first_key());
            })
            .detach();
        }
    });
}
