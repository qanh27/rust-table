//! The About window: name, version and
//! licence, where the log is, and the bundle's licence notices.

use std::path::{Path, PathBuf};

use gpui_kit::*;

use crate::components::{ButtonKind, button, button_off, form, window_title};
use crate::shell::actions::{ABOUT, CloseAbout, OpenLicences, RevealLog};
use crate::shell::fonts;
use crate::shell::theme::{Theme, color, metrics, type_scale};

const LABEL: f32 = 90.;

pub fn window_size() -> Size<Pixels> {
    size(px(metrics::ABOUT.0), px(metrics::ABOUT.1))
}

pub struct AboutWindow {
    focus: FocusHandle,
    log: Option<PathBuf>,
    licences: Option<PathBuf>,
}

impl AboutWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let exe = std::env::current_exe().ok();
        AboutWindow {
            focus,
            log: crate::storage::store::log_file(),
            licences: exe
                .as_deref()
                .and_then(crate::storage::store::licences_file),
        }
    }

    fn reveal_log(&mut self, _: &RevealLog, _: &mut Window, cx: &mut Context<Self>) {
        let Some(log) = &self.log else { return };
        // Before anything is written, its folder.
        match (log.exists(), log.parent()) {
            (true, _) => cx.reveal_path(log),
            (false, Some(dir)) if dir.exists() => cx.open_with_system(dir),
            _ => {}
        }
    }

    fn open_licences(&mut self, _: &OpenLicences, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = &self.licences {
            cx.open_with_system(file);
        }
    }

    fn close(&mut self, _: &CloseAbout, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }
}

/// `path` with the home folder as ~.
fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

impl Render for AboutWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let row = |label, content: AnyElement| form::row(label, LABEL, content, p);
        let log = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font(fonts::mono(FontWeight::NORMAL))
                    .text_size(px(type_scale::META))
                    .text_color(color(p.muted))
                    .child(
                        self.log
                            .as_deref()
                            .map_or_else(String::new, |l| tilde(l, home.as_deref())),
                    ),
            )
            .child(button(
                "about-reveal-log",
                "Show in Finder",
                None,
                ButtonKind::Normal,
                Box::new(RevealLog),
                p,
            ));
        let (line, open) = match self.licences {
            Some(_) => (
                "Notices for the open-source code inside rust-table.",
                button(
                    "about-licences",
                    "Open",
                    None,
                    ButtonKind::Normal,
                    Box::new(OpenLicences),
                    p,
                )
                .into_any_element(),
            ),
            None => (
                "The notices come with the app bundle (make app).",
                button_off("about-licences", "Open", None, ButtonKind::Normal, p)
                    .into_any_element(),
            ),
        };
        let licences = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .child(div().flex_1().text_color(color(p.muted)).child(line))
            .child(open);
        div()
            .key_context(ABOUT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::reveal_log))
            .on_action(cx.listener(Self::open_licences))
            .on_action(cx.listener(Self::close))
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .text_color(color(p.ink))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .child(window_title("About rust-table", p))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(metrics::SPACE[1]))
                    .p(px(metrics::SPACE[6]))
                    .child(img(crate::shell::assets::APP_ICON).size(px(metrics::ABOUT_ICON)))
                    .child(
                        div()
                            .mt(px(metrics::SPACE[2]))
                            .font(fonts::ui(FontWeight::BOLD))
                            .text_size(px(type_scale::SHEET_TITLE))
                            .child("rust-table"),
                    )
                    .child(
                        div()
                            .text_color(color(p.muted))
                            .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(
                        div()
                            .text_color(color(p.faint))
                            .child("Dual-licensed MIT or Apache-2.0."),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(metrics::SPACE[3]))
                    .px(px(metrics::SPACE[6]))
                    .py(px(metrics::SPACE[5]))
                    .border_t_1()
                    .border_color(color(p.rule))
                    .child(row("Log", log.into_any_element()))
                    .child(row("Licences", licences.into_any_element())),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::tilde;

    #[test]
    fn the_home_folder_reads_as_a_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(
            tilde(
                Path::new("/Users/me/Library/Logs/rust-table/rust-table.log"),
                Some(home)
            ),
            "~/Library/Logs/rust-table/rust-table.log"
        );
        assert_eq!(tilde(Path::new("/var/log/x"), Some(home)), "/var/log/x");
        assert_eq!(tilde(Path::new("/Users/me2/x"), Some(home)), "/Users/me2/x");
    }
}
