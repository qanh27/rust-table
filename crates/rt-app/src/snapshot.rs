//! `RT_SNAPSHOT=<png>` (feature `snapshot`): saves the window offscreen once
//! it has settled, then quits. With `RT_VIEW` and `RT_APPEARANCE` it renders
//! any view in either theme for comparison with `DESIGN.md`.

use gpui_kit::*;

/// Frames to wait: the first lays out, later ones pick up async work (the
/// editor's highlighting, focus).
const SETTLE_FRAMES: usize = 5;

pub fn save_and_quit(window: &Window, path: String) {
    wait(window, SETTLE_FRAMES, path);
}

fn wait(window: &Window, frames: usize, path: String) {
    window.on_next_frame(move |window, cx| {
        if frames > 0 {
            window.refresh();
            wait(window, frames - 1, path);
            return;
        }
        match window.render_to_image() {
            Ok(image) => match image.save(&path) {
                Ok(()) => println!("snapshot: {path} ({}x{})", image.width(), image.height()),
                Err(e) => eprintln!("snapshot: can't save {path}: {e}"),
            },
            Err(e) => eprintln!("snapshot: {e:#}"),
        }
        cx.quit();
    });
}
