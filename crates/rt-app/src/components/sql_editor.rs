//! The SQL editor: gpui-component's code editor
//! with SQL highlighting and line numbers.
//! Its font, colours and syntax theme come from `theme.rs` through the
//! component theme. Find (⌘F), undo and redo are the editor's own; so is the
//! completion list, fed by `provider`.

use std::rc::Rc;

use gpui_kit::component::input::{CompletionProvider, Editor, EditorState, Enter, TabSize};
use gpui_kit::*;

use crate::shell::actions::AcceptCompletion;

/// The completion list's widest.
const COMPLETION_WIDTH: f32 = 290.0;

pub fn state(
    text: &str,
    provider: Option<Rc<dyn CompletionProvider>>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<EditorState> {
    let text = text.to_string();
    cx.new(|cx| {
        let mut s = EditorState::new(window, cx)
            .language("sql")
            .line_number(true)
            .searchable(true)
            .tab_size(tab_size(cx))
            .default_value(text);
        let lsp = s.lsp_mut();
        lsp.completion_provider = provider;
        lsp.completion_menu.max_width = px(COMPLETION_WIDTH);
        // Names in `ink` only: no matched part painted in another colour.
        lsp.set_completion_highlighter(Rc::new(|_, _| Vec::new()));
        s
    })
}

/// Settings → Tab size, in spaces.
pub fn tab_size(cx: &App) -> TabSize {
    TabSize {
        tab_size: crate::storage::settings::current(cx).editor.tab_size.into(),
        hard_tabs: false,
    }
}

/// `size`: Settings → Text size; lines are 8px taller. As tall as the box
/// it is put in (the dragged editor height).
pub fn view(state: &Entity<EditorState>, size: u8) -> impl IntoElement {
    let editor = state.clone();
    div()
        .key_context(crate::shell::actions::SQL_EDITOR)
        .on_action(move |_: &AcceptCompletion, window, cx| {
            // ⇥ or ↵: the highlighted completion; with the list closed,
            // the editor's own ⇥ or ↵ (the next binding) runs.
            let primary = Box::new(Enter {
                secondary: false,
                shift: false,
            });
            if editor.update(cx, |e, cx| e.route_overlay_action(primary, window, cx)) {
                // The list propagates what it handles; the key ends here.
                cx.stop_propagation();
            } else {
                cx.propagate();
            }
        })
        .size_full()
        .text_size(px(f32::from(size)))
        .line_height(px(f32::from(size) + 8.))
        .child(Editor::new(state).h_full().bordered(false))
}

/// SQL to read, highlighted (a definition): full contrast, so it can be
/// selected and copied; what is typed into it is not kept anywhere.
pub fn read_only(state: &Entity<EditorState>, size: u8) -> impl IntoElement {
    div()
        .size_full()
        .text_size(px(f32::from(size)))
        .line_height(px(f32::from(size) + 8.))
        .child(Editor::new(state).h_full().bordered(false))
}
