//! GPUI patterns for docs/gpui-notes.md (M0-18), each one run here:
//! - an action bound to a key in a key context (⌘S issues the revision),
//! - a revision cloud drawn with `canvas` + `PathBuilder` (DESIGN.md geometry),
//! - events from a non-GPUI thread over `async-channel`, awaited with `cx.spawn`,
//! - an offscreen snapshot: `RT_SNAPSHOT=<png>` saves the window once the
//!   events have arrived, then quits (`Window::render_to_image`, test-support).
//!
//! `cargo run -p rt-app --example spike_patterns`
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use gpui_kit::*;

actions!(sheet, [IssueRevision]);

const EVENTS: usize = 5;
const REV: u32 = 0xB8261B;
const REV_TINT: u32 = 0xFCEDEB;

/// A revision cloud around `cell`: half-circle scallops of radius `r`, the
/// outline overhanging the cell by 3 px left/right and 4 px top/bottom.
fn cloud(cell: Bounds<Pixels>, r: f32) -> Option<Path> {
    let b = Bounds::from_corners(
        point(cell.left() - px(3.), cell.top() - px(4.)),
        point(cell.right() + px(3.), cell.bottom() + px(4.)),
    );
    let corners = [
        b.origin,
        b.top_right(),
        b.bottom_right(),
        b.bottom_left(),
        b.origin,
    ];
    let mut path = PathBuilder::stroke(px(1.6));
    path.move_to(b.origin);
    // Clockwise round the box; on screen (y down) `sweep = true` bulges outward.
    for edge in corners.windows(2) {
        let (from, to) = (edge[0], edge[1]);
        let len = ((to.x - from.x).as_f32().powi(2) + (to.y - from.y).as_f32().powi(2)).sqrt();
        let n = (len / (2.0 * r)).round().max(1.0) as usize;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let p = point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            let radius = len / n as f32 / 2.0;
            path.arc_to(point(px(radius), px(radius)), px(0.), false, true, p);
        }
    }
    path.build().ok()
}

struct Sheet {
    focus: FocusHandle,
    issued: usize,
    events: Vec<String>,
    snapshot: Option<String>,
}

impl Sheet {
    fn new(
        rx: async_channel::Receiver<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // The service's events arrive on a plain channel; await it on GPUI's executor.
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = this.update(cx, |sheet, cx| {
                    sheet.events.push(event);
                    cx.notify();
                });
                if alive.is_err() {
                    break; // the view is gone
                }
            }
        })
        .detach();
        Self {
            focus,
            issued: 0,
            events: Vec::new(),
            snapshot: std::env::var("RT_SNAPSHOT").ok(),
        }
    }
}

impl Render for Sheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.events.len() == EVENTS
            && let Some(path) = self.snapshot.take()
        {
            // The previous frame is complete; it already shows every event but the last
            // when this render was caused by the last one, so take it on the next frame.
            cx.on_next_frame(window, move |_, window, cx| {
                let image = window.render_to_image().expect("render_to_image");
                image.save(&path).expect("save png");
                println!("snapshot: {path} ({}x{})", image.width(), image.height());
                cx.quit();
            });
        }
        let cell = div()
            .relative()
            .w(px(180.))
            .h(px(26.))
            .px(px(4.))
            .flex()
            .items_center()
            .bg(rgb(REV_TINT))
            .text_color(rgb(REV))
            .font_weight(FontWeight::BOLD)
            .child("delivered")
            .child(
                canvas(
                    |_, _, _| (),
                    |bounds, _, window, _| {
                        if let Some(path) = cloud(bounds, 4.0) {
                            window.paint_path(path, rgb(REV));
                        }
                    },
                )
                .absolute()
                .size_full(),
            );
        div()
            .key_context("Sheet")
            .track_focus(&self.focus)
            .on_action(cx.listener(|sheet, _: &IssueRevision, _, cx| {
                sheet.issued += 1;
                cx.notify();
            }))
            .size_full()
            .p(px(24.))
            .gap(px(16.))
            .flex()
            .flex_col()
            .bg(rgb(0xFFFFFF))
            .text_color(rgb(0x0D2747))
            .child(format!("Issued: {} (press ⌘S)", self.issued))
            .child(div().p(px(8.)).child(cell))
            .children(self.events.iter().map(|e| div().child(e.clone())))
    }
}

fn main() {
    application().run(|cx| {
        cx.bind_keys([KeyBinding::new("cmd-s", IssueRevision, Some("Sheet"))]);
        let (tx, rx) = async_channel::bounded::<String>(16);
        // Stands in for rt-service: a thread with no GPUI types.
        std::thread::spawn(move || {
            for i in 1..=EVENTS {
                std::thread::sleep(Duration::from_millis(150));
                if tx
                    .send_blocking(format!("event {i} from the service thread"))
                    .is_err()
                {
                    return;
                }
            }
        });
        let bounds = Bounds::centered(None, size(px(520.), px(320.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        open_window(options, cx, |window, cx| {
            cx.new(|cx| Sheet::new(rx, window, cx))
        })
        .unwrap();
        cx.activate(true);
    });
}
