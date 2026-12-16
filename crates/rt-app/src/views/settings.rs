//! The Settings window. Each change
//! applies at once (the settings global; views follow it) and is saved to
//! `settings.toml`.

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::{EnvTag, SafeMode};

use crate::components::form;
use crate::components::{
    ButtonKind, Segment, button, env_plate, error_banner, segmented, window_title,
};
use crate::shell::actions::{
    CloseSettings, RestoreDefaults, RevealSettingsFile, SETTINGS, SettingChoice,
};
use crate::shell::theme::{Palette, Theme, color, metrics, type_scale};
use crate::storage::settings::{
    Choice, Field, Settings, TAB_SIZES, TEXT_SIZES, ThemeChoice, current,
};
use crate::storage::store::Store;
use crate::{shell::fonts, storage::settings};

const WIDTH: f32 = 720.;
const LABEL: f32 = 160.;

/// What loading `settings.toml` found: the file moved aside, if it was
/// unreadable. A global, read when the window opens.
#[derive(Default)]
pub struct Loaded {
    pub broken: Option<PathBuf>,
}

impl Global for Loaded {}

/// A field and what it shows.
struct FieldState {
    field: Field,
    input: Entity<InputState>,
    /// Why the text typed isn't in use.
    error: Option<&'static str>,
}

pub struct SettingsWindow {
    focus: FocusHandle,
    fields: Vec<FieldState>,
    broken: Option<PathBuf>,
    /// The last save's failure.
    save_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut subscriptions = Vec::new();
        let mut fields = Vec::new();
        for field in [
            Field::PageSize,
            Field::RowCap,
            Field::NullText,
            Field::QueryTimeout,
            Field::AuditDays,
            Field::AuditMb,
        ] {
            let text = field.text(current(cx));
            let input = cx.new(|cx| {
                let s = InputState::new(window, cx).default_value(text);
                match field {
                    Field::QueryTimeout => s.placeholder("No limit"),
                    _ => s,
                }
            });
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                move |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.apply_field(field, cx);
                    }
                },
            ));
            fields.push(FieldState {
                field,
                input,
                error: None,
            });
        }
        // Restore defaults (or another window's change): the fields show
        // the values in use.
        subscriptions.push(
            cx.observe_global_in::<Settings>(window, |this, window, cx| {
                let s = current(cx).clone();
                for f in &mut this.fields {
                    let text = f.field.text(&s);
                    if f.input.read(cx).value() != text.as_str() {
                        f.input.update(cx, |i, cx| i.set_value(text, window, cx));
                    }
                    f.error = None;
                }
                cx.notify();
            }),
        );
        let broken = cx.try_global::<Loaded>().and_then(|l| l.broken.clone());
        SettingsWindow {
            focus,
            fields,
            broken,
            save_error: None,
            _subscriptions: subscriptions,
        }
    }

    /// A field's text, applied when in range.
    pub fn apply_field(&mut self, field: Field, cx: &mut Context<Self>) {
        let Some(i) = self.fields.iter().position(|f| f.field == field) else {
            return;
        };
        let typed = self.fields[i].input.read(cx).value().to_string();
        let mut next = current(cx).clone();
        match field.apply(&mut next, &typed) {
            Ok(()) => {
                self.fields[i].error = None;
                if &next != current(cx) {
                    self.commit(next, cx);
                }
            }
            Err(why) => self.fields[i].error = Some(why),
        }
        cx.notify();
    }

    /// Applies every field whose text isn't the value in use.
    fn apply_typed(&mut self, cx: &mut Context<Self>) {
        let typed: Vec<Field> = self
            .fields
            .iter()
            .filter(|f| f.input.read(cx).value() != f.field.text(current(cx)).as_str())
            .map(|f| f.field)
            .collect();
        for field in typed {
            self.apply_field(field, cx);
        }
    }

    /// Puts `next` in use and saves it.
    fn commit(&mut self, next: Settings, cx: &mut Context<Self>) {
        self.save_error = cx
            .try_global::<Store>()
            .and_then(|store| store.save_settings(&next).err())
            .map(|e| format!("{e:#}"));
        settings::update(cx, |s| *s = next);
    }

    fn choose(&mut self, a: &SettingChoice, _: &mut Window, cx: &mut Context<Self>) {
        // A click on a control doesn't blur the field being typed in: what
        // it holds is applied first, or the change below would put the old
        // value back in it.
        self.apply_typed(cx);
        let mut next = current(cx).clone();
        a.0.apply(&mut next);
        self.commit(next, cx);
    }

    fn restore(&mut self, _: &RestoreDefaults, _: &mut Window, cx: &mut Context<Self>) {
        self.commit(Settings::default(), cx);
    }

    fn reveal(&mut self, _: &RevealSettingsFile, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = &self.broken {
            cx.reveal_path(path);
        }
    }

    fn close(&mut self, _: &CloseSettings, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    /// Each field's text and its error (tests).
    pub fn fields(&self, cx: &App) -> Vec<(Field, String, Option<&'static str>)> {
        self.fields
            .iter()
            .map(|f| (f.field, f.input.read(cx).value().to_string(), f.error))
            .collect()
    }

    /// Types `text` into a field and applies it, as ↵ does (tests).
    pub fn type_field(
        &mut self,
        field: Field,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(f) = self.fields.iter().find(|f| f.field == field) {
            f.input
                .update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
        }
        self.apply_field(field, cx);
    }

    /// The banners shown (tests): each one's lead line.
    pub fn banners(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.broken.is_some() {
            out.push("Your settings couldn't be read.");
        }
        if self.save_error.is_some() {
            out.push("Your change wasn't saved.");
        }
        out
    }

    fn field_row(
        &self,
        label: &'static str,
        field: Field,
        width: f32,
        suffix: Option<&'static str>,
        p: &Palette,
    ) -> Div {
        let Some(f) = self.fields.iter().find(|f| f.field == field) else {
            return div();
        };
        let mut boxed = form::field(p)
            .w(px(width))
            .child(Input::new(&f.input).appearance(false));
        if f.error.is_some() {
            boxed = boxed.border_color(color(p.err));
        }
        let content = div()
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[1]))
            .child(boxed)
            .when_some(suffix, |d, s| {
                d.child(div().text_color(color(p.muted)).child(s))
            });
        div()
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[0]))
            .child(form::row(label, LABEL, content.into_any_element(), p))
            .when_some(f.error, |d, why| {
                d.child(
                    div()
                        .pl(px(LABEL + metrics::SPACE[3]))
                        .text_size(px(type_scale::META))
                        .text_color(color(p.err))
                        .child(why),
                )
            })
    }
}

fn block_label(text: &'static str, p: &Palette) -> Div {
    div()
        .pt(px(metrics::SPACE[4]))
        .text_size(px(type_scale::BLOCK_LABEL))
        .font(fonts::ui(FontWeight::BOLD))
        .text_color(color(p.muted))
        .child(text)
}

fn choice(label: &'static str, on: bool, c: Choice) -> Segment {
    (
        label,
        on,
        Some(Box::new(SettingChoice(c)) as Box<dyn Action>),
    )
}

const SIZE_LABELS: [&str; 5] = ["12", "13", "14", "15", "16"];
const TAB_LABELS: [&str; 3] = ["2", "4", "8"];

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Theme::get(cx).palette();
        let s = current(cx).clone();
        let row = |label, content: AnyElement| form::row(label, LABEL, content, p);
        let theme = segmented(
            "settings-theme",
            vec![
                choice(
                    "Match system",
                    s.theme == ThemeChoice::System,
                    Choice::Theme(ThemeChoice::System),
                ),
                choice(
                    "Light",
                    s.theme == ThemeChoice::Light,
                    Choice::Theme(ThemeChoice::Light),
                ),
                choice(
                    "Dark",
                    s.theme == ThemeChoice::Dark,
                    Choice::Theme(ThemeChoice::Dark),
                ),
            ],
            p,
        );
        let sizes = segmented(
            "settings-text-size",
            TEXT_SIZES
                .iter()
                .zip(SIZE_LABELS)
                .map(|(&n, l)| choice(l, s.editor.text_size == n, Choice::TextSize(n)))
                .collect(),
            p,
        );
        let tabs = segmented(
            "settings-tab-size",
            TAB_SIZES
                .iter()
                .zip(TAB_LABELS)
                .map(|(&n, l)| choice(l, s.editor.tab_size == n, Choice::TabSize(n)))
                .collect(),
            p,
        );
        let suggest = s.editor.suggest;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[2]))
            .p(px(metrics::SPACE[6]))
            .child(block_label("APPEARANCE", p))
            .child(row("Theme", theme.into_any_element()))
            .child(block_label("DATA", p))
            .child(self.field_row("Rows per page", Field::PageSize, 96., None, p))
            .child(self.field_row("Row cap", Field::RowCap, 120., None, p))
            .child(self.field_row("NULL shown as", Field::NullText, 120., None, p))
            .child(self.field_row("Query timeout", Field::QueryTimeout, 96., Some("s"), p))
            .child(block_label("AUDIT LOG", p))
            .child(self.field_row("Keep entries", Field::AuditDays, 96., Some("days"), p))
            .child(self.field_row("Up to", Field::AuditMb, 96., Some("MB"), p))
            .child(block_label("EDITOR", p))
            .child(row("Text size", sizes.into_any_element()))
            .child(row("Tab size", tabs.into_any_element()))
            .child(row(
                "",
                form::checkbox("settings-suggest", suggest, "Suggest names as you type", p)
                    .on_click(move |_, window, cx| {
                        window
                            .dispatch_action(Box::new(SettingChoice(Choice::Suggest(!suggest))), cx)
                    })
                    .into_any_element(),
            ))
            .child(block_label("SAFE MODE", p))
            .child(
                div()
                    .text_color(color(p.muted))
                    .child("New connections start in:"),
            );
        for env in EnvTag::ALL {
            let mode = s.safe_mode.get(env);
            let id: &'static str = match env {
                EnvTag::Local => "settings-safe-local",
                EnvTag::Development => "settings-safe-development",
                EnvTag::Testing => "settings-safe-testing",
                EnvTag::Staging => "settings-safe-staging",
                EnvTag::Production => "settings-safe-production",
            };
            let control = segmented(
                id,
                [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly]
                    .into_iter()
                    .map(|m| {
                        let label = crate::model::connections::connection_list::safe_mode_label(m);
                        choice(label, mode == m, Choice::SafeMode(env, m))
                    })
                    .collect(),
                p,
            );
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(metrics::SPACE[3]))
                    .child(
                        div()
                            .w(px(LABEL))
                            .flex()
                            .justify_end()
                            .child(env_plate(env, p)),
                    )
                    .child(control),
            );
        }
        let mut banners = Vec::new();
        if let Some(path) = &self.broken {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            banners.push(
                error_banner(
                    "Your settings couldn't be read.",
                    format!("The file was kept as {name}; the defaults are in use."),
                    p,
                )
                .child(button(
                    "settings-reveal",
                    "Show in Finder",
                    None,
                    ButtonKind::Normal,
                    Box::new(RevealSettingsFile),
                    p,
                )),
            );
        }
        if let Some(err) = &self.save_error {
            banners.push(error_banner("Your change wasn't saved.", err.clone(), p));
        }
        div()
            .key_context(SETTINGS)
            .track_focus(&self.focus)
            .on_any_mouse_down(super::blank_click_keeps_focus(&self.focus))
            .on_action(cx.listener(Self::choose))
            .on_action(cx.listener(Self::restore))
            .on_action(cx.listener(Self::reveal))
            .on_action(cx.listener(Self::close))
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .text_color(color(p.ink))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .child(window_title("Settings", p))
            .children(banners)
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(px(metrics::SPACE[6]))
                    .py(px(metrics::SPACE[4]))
                    .border_t_1()
                    .border_color(color(p.rule))
                    .bg(color(p.ground))
                    .child(button(
                        "settings-restore",
                        "Restore defaults",
                        None,
                        ButtonKind::Normal,
                        Box::new(RestoreDefaults),
                        p,
                    )),
            )
    }
}

/// The window's size.
pub fn window_size() -> Size<Pixels> {
    size(px(WIDTH), px(metrics::SETTINGS_HEIGHT))
}
