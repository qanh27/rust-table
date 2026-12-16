//! Settings: what they are, their
//! defaults and ranges, as `settings.toml` keeps them. A GPUI global; views
//! read it through [`current`] and follow changes with `observe_global`.
//! No GPUI types beyond the global.

use std::sync::LazyLock;
use std::time::Duration;

use rt_core::{EnvTag, SafeMode};
use serde::{Deserialize, Serialize};

/// Theme: following macOS, or held light (drafting film) or dark (print).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

/// The SQL editor's options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub text_size: u8,
    pub tab_size: u8,
    /// The completion list opens as you type; off, only on ⌃Space.
    pub suggest: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        EditorSettings {
            text_size: 13,
            tab_size: 2,
            suggest: true,
        }
    }
}

/// The safe mode a new connection starts in, per environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SafeDefaults {
    pub local: SafeMode,
    pub development: SafeMode,
    pub testing: SafeMode,
    pub staging: SafeMode,
    pub production: SafeMode,
}

impl Default for SafeDefaults {
    fn default() -> Self {
        let d = EnvTag::default_safe_mode;
        SafeDefaults {
            local: d(EnvTag::Local),
            development: d(EnvTag::Development),
            testing: d(EnvTag::Testing),
            staging: d(EnvTag::Staging),
            production: d(EnvTag::Production),
        }
    }
}

impl SafeDefaults {
    pub fn get(&self, env: EnvTag) -> SafeMode {
        *self.slot(env)
    }

    pub fn set(&mut self, env: EnvTag, mode: SafeMode) {
        *self.slot_mut(env) = mode;
    }

    fn slot(&self, env: EnvTag) -> &SafeMode {
        match env {
            EnvTag::Local => &self.local,
            EnvTag::Development => &self.development,
            EnvTag::Testing => &self.testing,
            EnvTag::Staging => &self.staging,
            EnvTag::Production => &self.production,
        }
    }

    fn slot_mut(&mut self, env: EnvTag) -> &mut SafeMode {
        match env {
            EnvTag::Local => &mut self.local,
            EnvTag::Development => &mut self.development,
            EnvTag::Testing => &mut self.testing,
            EnvTag::Staging => &mut self.staging,
            EnvTag::Production => &mut self.production,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    pub page_size: u64,
    pub row_cap: u64,
    pub null_text: String,
    /// Seconds; `None`: no limit.
    pub query_timeout: Option<u64>,
    pub editor: EditorSettings,
    pub safe_mode: SafeDefaults,
    /// The overview opens with names showing (middle zoom) up to this
    /// many tables and views; past it, on groups.
    pub overview_names_up_to: usize,
    /// The audit log keeps entries this many days, and at most this many
    /// megabytes of them; older ones are dropped.
    pub audit_days: u64,
    pub audit_mb: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::System,
            page_size: rt_sql::browse::PAGE_SIZE,
            row_cap: 10_000,
            null_text: "NULL".into(),
            query_timeout: None,
            editor: EditorSettings::default(),
            safe_mode: SafeDefaults::default(),
            overview_names_up_to: 150,
            audit_days: 180,
            audit_mb: 200,
        }
    }
}

impl gpui_kit::Global for Settings {}

pub const TEXT_SIZES: [u8; 5] = [12, 13, 14, 15, 16];
pub const TAB_SIZES: [u8; 3] = [2, 4, 8];

/// A segment or checkbox of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Choice {
    Theme(ThemeChoice),
    TextSize(u8),
    TabSize(u8),
    Suggest(bool),
    SafeMode(EnvTag, SafeMode),
}

impl Choice {
    pub fn apply(self, s: &mut Settings) {
        match self {
            Choice::Theme(t) => s.theme = t,
            Choice::TextSize(n) if TEXT_SIZES.contains(&n) => s.editor.text_size = n,
            Choice::TabSize(n) if TAB_SIZES.contains(&n) => s.editor.tab_size = n,
            Choice::TextSize(_) | Choice::TabSize(_) => {}
            Choice::Suggest(on) => s.editor.suggest = on,
            Choice::SafeMode(env, mode) => s.safe_mode.set(env, mode),
        }
    }
}

/// The theme in use: `system` is macOS's appearance.
pub fn appearance(
    choice: ThemeChoice,
    system: crate::shell::theme::Appearance,
) -> crate::shell::theme::Appearance {
    match choice {
        ThemeChoice::System => system,
        ThemeChoice::Light => crate::shell::theme::Appearance::Film,
        ThemeChoice::Dark => crate::shell::theme::Appearance::Print,
    }
}

/// A field of the window, with its range: what it takes, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    PageSize,
    RowCap,
    NullText,
    QueryTimeout,
    AuditDays,
    AuditMb,
}

impl Field {
    /// The field's text for the value in use.
    pub fn text(self, s: &Settings) -> String {
        match self {
            Field::PageSize => crate::model::text::thousands(s.page_size),
            Field::RowCap => crate::model::text::thousands(s.row_cap),
            Field::NullText => s.null_text.clone(),
            Field::QueryTimeout => s
                .query_timeout
                .map(crate::model::text::thousands)
                .unwrap_or_default(),
            Field::AuditDays => crate::model::text::thousands(s.audit_days),
            Field::AuditMb => crate::model::text::thousands(s.audit_mb),
        }
    }

    /// Applies `typed` to `s`, or says why it can't; `s` is unchanged
    /// then.
    pub fn apply(self, s: &mut Settings, typed: &str) -> Result<(), &'static str> {
        match self {
            Field::PageSize => s.page_size = whole(typed, 50, 5_000, PAGE_SIZE_RANGE)?,
            Field::RowCap => s.row_cap = whole(typed, 100, 1_000_000, ROW_CAP_RANGE)?,
            Field::NullText => {
                let n = typed.chars().count();
                if n == 0 || n > 12 || typed.trim().is_empty() {
                    return Err("1 to 12 characters.");
                }
                s.null_text = typed.to_string();
            }
            Field::QueryTimeout => {
                s.query_timeout = if typed.trim().is_empty() {
                    None
                } else {
                    Some(whole(typed, 1, 86_400, TIMEOUT_RANGE)?)
                }
            }
            Field::AuditDays => s.audit_days = whole(typed, 1, 3_650, AUDIT_DAYS_RANGE)?,
            Field::AuditMb => s.audit_mb = whole(typed, 10, 10_000, AUDIT_MB_RANGE)?,
        }
        Ok(())
    }
}

const PAGE_SIZE_RANGE: &str = "A whole number from 50 to 5,000.";
const ROW_CAP_RANGE: &str = "A whole number from 100 to 1,000,000.";
const AUDIT_DAYS_RANGE: &str = "A whole number of days from 1 to 3,650.";
const AUDIT_MB_RANGE: &str = "A whole number of MB from 10 to 10,000.";
const TIMEOUT_RANGE: &str = "A whole number of seconds from 1 to 86,400, or empty.";

/// A whole number in `low..=high`, thousands separators allowed.
fn whole(typed: &str, low: u64, high: u64, why: &'static str) -> Result<u64, &'static str> {
    let digits: String = typed.trim().chars().filter(|c| *c != ',').collect();
    match digits.parse::<u64>() {
        Ok(n) if (low..=high).contains(&n) => Ok(n),
        _ => Err(why),
    }
}

impl Settings {
    /// Each value out of range replaced by its default (a file edited by
    /// hand still loads).
    pub fn checked(self) -> Settings {
        let d = Settings::default();
        let keep = |field: Field, text: String, s: &mut Settings| {
            if field.apply(s, &text).is_err() {
                let _ = field.apply(s, &field.text(&d));
            }
        };
        let mut s = self.clone();
        keep(Field::PageSize, self.page_size.to_string(), &mut s);
        keep(Field::RowCap, self.row_cap.to_string(), &mut s);
        keep(Field::NullText, self.null_text.clone(), &mut s);
        keep(Field::AuditDays, self.audit_days.to_string(), &mut s);
        keep(Field::AuditMb, self.audit_mb.to_string(), &mut s);
        if let Some(t) = self.query_timeout {
            keep(Field::QueryTimeout, t.to_string(), &mut s);
        }
        if !TEXT_SIZES.contains(&s.editor.text_size) {
            s.editor.text_size = d.editor.text_size;
        }
        if !TAB_SIZES.contains(&s.editor.tab_size) {
            s.editor.tab_size = d.editor.tab_size;
        }
        s
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.query_timeout.map(Duration::from_secs)
    }
}

static DEFAULTS: LazyLock<Settings> = LazyLock::new(Settings::default);

/// The settings in use: the global, or the defaults where none is set
/// (tests, the theme demo).
pub fn current(cx: &gpui_kit::App) -> &Settings {
    cx.try_global::<Settings>().unwrap_or(&DEFAULTS)
}

/// Changes the settings in use; views following the global apply it.
/// Saving is the Settings window's.
pub fn update(cx: &mut gpui_kit::App, change: impl FnOnce(&mut Settings)) {
    let mut s = current(cx).clone();
    change(&mut s);
    cx.set_global(s);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn defaults_are_the_specs() {
        let s = Settings::default();
        assert_eq!(s.page_size, 300);
        assert_eq!(s.row_cap, 10_000);
        assert_eq!(s.null_text, "NULL");
        assert_eq!(s.query_timeout, None);
        assert_eq!(
            s.editor,
            EditorSettings {
                text_size: 13,
                tab_size: 2,
                suggest: true
            }
        );
        assert_eq!(s.safe_mode.get(EnvTag::Production), SafeMode::ConfirmWrites);
        assert_eq!(s.safe_mode.get(EnvTag::Staging), SafeMode::Off);
    }

    #[test]
    fn fields_take_their_range() {
        let mut s = Settings::default();
        assert_eq!(Field::PageSize.apply(&mut s, "1,000"), Ok(()));
        assert_eq!(s.page_size, 1_000);
        assert_eq!(Field::PageSize.apply(&mut s, "49"), Err(PAGE_SIZE_RANGE));
        assert_eq!(Field::PageSize.apply(&mut s, "5001"), Err(PAGE_SIZE_RANGE));
        assert_eq!(Field::PageSize.apply(&mut s, "x"), Err(PAGE_SIZE_RANGE));
        assert_eq!(s.page_size, 1_000, "unchanged by a refusal");
        assert_eq!(Field::RowCap.apply(&mut s, "99"), Err(ROW_CAP_RANGE));
        assert_eq!(Field::RowCap.apply(&mut s, "1,000,000"), Ok(()));
        assert_eq!(
            Field::NullText.apply(&mut s, ""),
            Err("1 to 12 characters.")
        );
        assert_eq!(
            Field::NullText.apply(&mut s, "   "),
            Err("1 to 12 characters.")
        );
        assert_eq!(
            Field::NullText.apply(&mut s, "0123456789abc"),
            Err("1 to 12 characters.")
        );
        assert_eq!(Field::NullText.apply(&mut s, "∅"), Ok(()));
        assert_eq!(Field::QueryTimeout.apply(&mut s, "30"), Ok(()));
        assert_eq!(s.timeout(), Some(Duration::from_secs(30)));
        assert_eq!(Field::QueryTimeout.apply(&mut s, "0"), Err(TIMEOUT_RANGE));
        assert_eq!(Field::QueryTimeout.apply(&mut s, " "), Ok(()));
        assert_eq!(s.query_timeout, None);
        assert_eq!(Field::RowCap.text(&s), "1,000,000");
    }

    #[test]
    fn toml_round_trip_and_partial_files() {
        let mut s = Settings {
            theme: ThemeChoice::Dark,
            query_timeout: Some(5),
            ..Settings::default()
        };
        s.safe_mode.set(EnvTag::Staging, SafeMode::ReadOnly);
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(text.contains("theme = \"dark\""), "{text}");
        assert!(text.contains("staging = \"read_only\""), "{text}");
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
        // Missing keys take their defaults; out-of-range values too.
        let partial: Settings = toml::from_str("page_size = 7\n[editor]\ntab_size = 4\n").unwrap();
        let partial = partial.checked();
        assert_eq!(partial.page_size, 300);
        assert_eq!(partial.editor.tab_size, 4);
        assert_eq!(partial.editor.text_size, 13);
        assert_eq!(partial.row_cap, 10_000);
    }
}
