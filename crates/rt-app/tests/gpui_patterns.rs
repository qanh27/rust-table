//! Headless UI tests with `TestAppContext` (docs/gpui-notes.md, M0-18): a key
//! binding reaches its action, and channel events awaited with `cx.spawn`
//! reach the view.

use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _,
    Render, TestAppContext, Window, actions, div,
};

actions!(sheet_test, [IssueRevision]);

struct Sheet {
    focus: FocusHandle,
    issued: usize,
    events: Vec<String>,
}

impl Sheet {
    fn new(
        rx: async_channel::Receiver<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update(cx, |s, cx| {
                        s.events.push(event);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            focus,
            issued: 0,
            events: Vec::new(),
        }
    }
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("Sheet")
            .track_focus(&self.focus)
            .on_action(cx.listener(|s, _: &IssueRevision, _, cx| {
                s.issued += 1;
                cx.notify();
            }))
            .child(format!("issued {}", self.issued))
    }
}

#[gpui_kit::test]
fn key_binding_dispatches_action(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys([KeyBinding::new("cmd-s", IssueRevision, Some("Sheet"))]));
    let (_tx, rx) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| Sheet::new(rx, window, cx));
    cx.simulate_keystrokes("cmd-s cmd-s");
    assert_eq!(view.read_with(cx, |s, _| s.issued), 2);
}

#[gpui_kit::test]
fn channel_events_reach_the_view(cx: &mut TestAppContext) {
    let (tx, rx) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| Sheet::new(rx, window, cx));
    for i in 0..3 {
        tx.send_blocking(format!("event {i}")).unwrap();
    }
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.events.clone()),
        ["event 0", "event 1", "event 2"]
    );
}
