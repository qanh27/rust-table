//! Design tokens (direction "Revision Block"). The only place
//! in the app that holds colour values; views read everything from [`Theme`].
//!
//! Two themes: `Film` (light, drafting film) and `Print` (dark, blueprint).
//! Tests check the tokens are well formed, the dark theme is darker, the
//! shadows are ordered, and WCAG AA contrast for every text/background pair.

use std::sync::Arc;

use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{Theme as WidgetTheme, ThemeColor, ThemeMode};
use gpui_kit::{App, BoxShadow, Global, Hsla, Pixels, Rgba, WindowAppearance, point, px, rgb};

use crate::shell::fonts;

/// Declares the palette once: the struct, its field list (for the swatch demo
/// and the tests) and the token name of each field.
macro_rules! palette {
    ($($field:ident = $token:literal),* $(,)?) => {
        /// One theme's colours, as `0xRRGGBB`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct Palette { $(pub $field: u32),* }

        impl Palette {
            /// Every token as (name without the theme prefix, value).
            pub fn entries(&self) -> Vec<(&'static str, u32)> {
                vec![$(($token, self.$field)),*]
            }
        }
    };
}

palette! {
    ground = "ground", chrome = "chrome", side = "side", panel = "panel", raised = "raised",
    rule = "rule", hair = "hair", frame = "frame",
    ink = "ink", muted = "muted", faint = "faint",
    line = "line", on_line = "on-line", sel = "sel", focus = "focus",
    rev = "rev", rev_tint = "rev-tint", on_rev = "on-rev",
    env_prod = "env-prod", on_env_prod = "on-env-prod",
    err = "err", err_tint = "err-tint", ok = "ok", warn = "warn", teal = "teal", null = "null",
    syn_keyword = "syn-keyword", syn_string = "syn-string", syn_number = "syn-number",
    syn_function = "syn-function", syn_comment = "syn-comment",
}

/// Drafting film: the light theme.
pub const FILM: Palette = Palette {
    ground: 0xF6F8FA,
    chrome: 0xE4EAF1,
    side: 0xEDF1F6,
    panel: 0xFFFFFF,
    raised: 0xE8EDF4,
    rule: 0xB4C1D1,
    hair: 0xE2E8EF,
    frame: 0x0F3C78,
    ink: 0x0D2747,
    muted: 0x3D5372,
    faint: 0x4E6281,
    line: 0x0F3C78,
    on_line: 0xFFFFFF,
    sel: 0xDCE5F1,
    focus: 0x0F3C78,
    rev: 0xB8261B,
    rev_tint: 0xFCEDEB,
    on_rev: 0xFFFFFF,
    env_prod: 0x6B1E9C,
    on_env_prod: 0xFFFFFF,
    err: 0x8A4B00,
    err_tint: 0xFBF3E2,
    ok: 0x1E6B3A,
    warn: 0x8A5A00,
    teal: 0x0C6670,
    null: 0x4E6281,
    syn_keyword: 0x0F3C78,
    syn_string: 0x7A4B00,
    syn_number: 0x9C2B5E,
    syn_function: 0x0C6670,
    syn_comment: 0x4E6281,
};

/// Blueprint: the dark theme.
pub const PRINT: Palette = Palette {
    ground: 0x123A6B,
    chrome: 0x0D3060,
    side: 0x103566,
    panel: 0x143F74,
    raised: 0x1B4A84,
    rule: 0x728CAC,
    hair: 0x335886,
    frame: 0xF2F6FB,
    ink: 0xF2F6FB,
    muted: 0xC4D3E6,
    faint: 0xB3C6DE,
    line: 0xBFD8FF,
    on_line: 0x0D3060,
    sel: 0x1A4A86,
    focus: 0xBFD8FF,
    rev: 0xFFAD9F,
    rev_tint: 0x4A3966,
    on_rev: 0x0D3060,
    env_prod: 0xE9B3FF,
    on_env_prod: 0x0D3060,
    err: 0xF5CD7A,
    err_tint: 0x4A4430,
    ok: 0x8FE0A8,
    warn: 0xF5CD7A,
    teal: 0x8EDDE5,
    null: 0xB3C6DE,
    syn_keyword: 0xBFD8FF,
    syn_string: 0xF5CD7A,
    syn_number: 0xFFB3D6,
    syn_function: 0x8EDDE5,
    syn_comment: 0xB3C6DE,
};

/// Text/background pairs that carry text, for the AA test and nothing else.
/// Each entry: (text token, background tokens it is drawn on).
pub const TEXT_PAIRS: &[(&str, &[&str])] = &[
    (
        "ink",
        &[
            "ground", "chrome", "side", "panel", "raised", "sel", "rev-tint", "err-tint",
        ],
    ),
    (
        "muted",
        &["ground", "chrome", "side", "panel", "raised", "sel"],
    ),
    (
        "faint",
        &["ground", "chrome", "side", "panel", "raised", "sel"],
    ),
    ("null", &["panel", "sel", "side"]),
    ("line", &["ground", "chrome", "panel", "raised"]),
    ("rev", &["panel", "rev-tint", "sel", "chrome"]),
    ("env-prod", &["chrome", "panel", "raised"]),
    ("err", &["panel", "err-tint", "chrome"]),
    ("ok", &["panel", "chrome", "raised"]),
    ("warn", &["panel", "chrome", "raised", "sel"]),
    ("teal", &["panel", "chrome"]),
    ("on-line", &["line"]),
    ("on-rev", &["rev"]),
    ("on-env-prod", &["env-prod"]),
    ("syn-keyword", &["panel", "sel"]),
    ("syn-string", &["panel", "sel"]),
    ("syn-number", &["panel", "sel"]),
    ("syn-function", &["panel", "sel"]),
    ("syn-comment", &["panel", "sel"]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Film,
    Print,
}

impl Appearance {
    /// Film for a light system appearance, print for a dark one.
    pub fn from_window(a: WindowAppearance) -> Self {
        match a {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Film,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Print,
        }
    }

    pub fn palette(self) -> &'static Palette {
        match self {
            Appearance::Film => &FILM,
            Appearance::Print => &PRINT,
        }
    }
}

/// Layout metrics. Pixels, at 1x.
pub mod metrics {
    pub const RADIUS: f32 = 2.0;
    pub const TITLE_BAR: f32 = 40.0;
    pub const TOOLBAR: f32 = 46.0;
    pub const FILTER_BAR: f32 = 40.0;
    pub const GRID_HEADER: f32 = 30.0;
    pub const ROW: f32 = 26.0;
    /// The grid's row-number gutter.
    pub const GUTTER: f32 = 46.0;
    pub const PAGER: f32 = 34.0;
    pub const TITLE_BLOCK: f32 = 30.0;
    pub const SIDEBAR: f32 = 232.0;
    pub const RIGHT_PANEL: f32 = 300.0;
    /// Resizing panes: the limits a dragged edge stays within.
    pub const SIDEBAR_MIN: f32 = 160.0;
    pub const SIDEBAR_MAX: f32 = 480.0;
    pub const RIGHT_PANEL_MIN: f32 = 240.0;
    pub const RIGHT_PANEL_MAX: f32 = 600.0;
    /// The SQL editor's height above its results, and its least.
    pub const EDITOR: f32 = 300.0;
    pub const EDITOR_MIN: f32 = 80.0;
    /// The least the SQL tab's results keep below a dragged editor.
    pub const RESULTS_MIN: f32 = 120.0;
    pub const CONTROL: f32 = 28.0;
    /// The title bar's tabs start after the traffic lights.
    pub const TRAFFIC_LIGHTS: f32 = 86.0;
    /// A connection tab, and the active one overlapping the bar's rule.
    pub const TAB: f32 = 32.0;
    pub const TAB_ACTIVE: f32 = 33.0;
    /// The object tabs strip; a SQL tab's result tabs.
    pub const OBJECT_TABS: f32 = 32.0;
    pub const RESULT_TABS: f32 = 34.0;
    /// The ⌘P/⌘K picker: its width and its distance from the window top.
    pub const PICKER: f32 = 560.0;
    pub const PICKER_TOP: f32 = 76.0;
    /// The time column of a Messages line and a query log row.
    pub const TIME_COLUMN: f32 = 64.0;
    /// The widest an empty state with actions runs (No rows match).
    pub const EMPTY_WIDE: f32 = 340.0;
    /// The connections window's list and its search field.
    pub const CONNECTION_LIST: f32 = 340.0;
    pub const CONNECTION_SEARCH: f32 = 300.0;
    /// The body's connecting and failed notes sit this far down, centred;
    /// the failed note is at most `NOTE_MAX` wide.
    pub const NOTE_TOP: f32 = 120.0;
    pub const NOTE_MAX: f32 = 560.0;
    /// The connections list's empty note sits this far down.
    pub const LIST_NOTE_TOP: f32 = 80.0;
    /// The query log: its header and its panel's height.
    pub const LOG_HEADER: f32 = 30.0;
    pub const LOG_PANEL: f32 = 220.0;
    /// The Explain tab: a tree level's indent, a step's share bar, its rows
    /// column, and the selected step's details beside the tree.
    pub const PLAN_INDENT: f32 = 16.0;
    pub const PLAN_BAR: f32 = 72.0;
    pub const PLAN_ROWS: f32 = 170.0;
    pub const PLAN_DETAILS: f32 = 340.0;
    /// The Explain tab's hints, at most this tall before they scroll.
    pub const PLAN_HINTS: f32 = 140.0;
    /// The review sheet's line-number column.
    pub const REVIEW_NUMBER: f32 = 30.0;
    /// Small fields: the export sheet's rows per INSERT, the pager's page.
    pub const BATCH_FIELD: f32 = 100.0;
    pub const PAGE_FIELD: f32 = 56.0;
    /// An object tab's widest, and its rename field.
    pub const OBJECT_TAB_MAX: f32 = 220.0;
    pub const TAB_FIELD_W: f32 = 140.0;
    pub const TAB_FIELD_H: f32 = 22.0;
    /// The cell viewer's hex lines: their line height and the hex column.
    pub const HEX_LINE: f32 = 20.0;
    pub const HEX_COLUMN: f32 = 380.0;
    /// Windows: the workspace's first size and the least a saved size may
    /// be; the traffic lights' inset; About's size and icon; Settings' height.
    pub const WINDOW: (f32, f32) = (1280.0, 820.0);
    pub const WINDOW_MIN: (f32, f32) = (400.0, 300.0);
    pub const TRAFFIC_LIGHT_INSET: f32 = 14.0;
    pub const ABOUT: (f32, f32) = (560.0, 380.0);
    pub const ABOUT_ICON: f32 = 96.0;
    pub const SETTINGS_HEIGHT: f32 = 820.0;
    /// The import sheet: a mapping line, its table column and its CSV
    /// column picker, and the preview's height.
    pub const MAPPING_ROW: f32 = 32.0;
    pub const MAPPING_TARGET: f32 = 180.0;
    pub const MAPPING_SOURCE: f32 = 240.0;
    pub const PREVIEW: f32 = 240.0;
    /// Shapes: a cloud overhangs its box across and
    /// down; a delta's triangle; the drafting grid's square.
    pub const CLOUD_OVERHANG: (f32, f32) = (3.0, 4.0);
    pub const DELTA: (f32, f32) = (17.0, 15.0);
    pub const DRAFTING_GRID: f32 = 24.0;
    /// A skeleton bar's height; an empty state's widest; a checkbox.
    pub const SKELETON_BAR: f32 = 10.0;
    pub const EMPTY_MAX: f32 = 300.0;
    pub const CHECKBOX: f32 = 14.0;
    /// The connections window's right pane: its inset across and down.
    pub const PANE_X: f32 = 28.0;
    pub const PANE_Y: f32 = 22.0;
    pub const RULE: f32 = 1.0;
    pub const FRAME: f32 = 2.0;
    pub const CLOUD_STROKE: f32 = 1.6;
    /// A sheet's inset above its title.
    pub const SHEET_TOP: f32 = 16.0;
    /// A line under the line it belongs to: a sheet's subtitle, a row
    /// detail field's value under its name.
    pub const NUDGE: f32 = 2.0;
    /// Under a form section's fields, before the next section.
    pub const FORM_SECTION: f32 = 18.0;
    /// An environment plate's padding across and down.
    pub const PLATE_X: f32 = 5.0;
    pub const PLATE_Y: f32 = 2.0;
    /// Filter bar: the join picker's column, the column and operator pickers.
    pub const FILTER_JOIN: f32 = 110.0;
    pub const FILTER_COLUMN: f32 = 180.0;
    pub const FILTER_OP: f32 = 140.0;
    /// A quiet button in the title block's last cell (Cancel, Load more).
    pub const QUIET_BUTTON: f32 = 22.0;
    /// A popup menu's least width.
    pub const MENU_MIN: f32 = 200.0;
    /// The overview's map, in model space (zoom 1): a card's width, its
    /// name row and one key row; at most this many key rows, the rest as
    /// "+N more"; the gaps between cards; a group frame's inset and title.
    pub const MAP_CARD: f32 = 200.0;
    pub const MAP_HEADER: f32 = 26.0;
    pub const MAP_ROW: f32 = 18.0;
    pub const MAP_MAX_KEYS: usize = 8;
    pub const MAP_GAP_X: f32 = 64.0;
    pub const MAP_GAP_Y: f32 = 16.0;
    pub const MAP_PAD: f32 = 16.0;
    pub const MAP_TITLE: f32 = 24.0;
    /// At most this many cards in one column of a group.
    pub const MAP_COLUMN: usize = 25;
    /// The map's side panel, and its minimap's size.
    pub const MAP_PANEL: f32 = 320.0;
    pub const MINIMAP: (f32, f32) = (180.0, 120.0);
    /// A click this close to a line (screen px) picks it.
    pub const MAP_HIT: f32 = 4.0;
    /// The Objects tab's list.
    pub const OBJECT_LIST: f32 = 300.0;
    /// Spacing scale: xxs, xs, sm, md, lg, xl, xxl.
    pub const SPACE: [f32; 7] = [4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 20.0];
}

/// Type sizes.
pub mod type_scale {
    pub const SHEET_TITLE: f32 = 19.0;
    pub const EMPTY_TITLE: f32 = 16.0;
    pub const PANEL_TITLE: f32 = 15.0;
    pub const BREADCRUMB: f32 = 14.0;
    pub const BODY: f32 = 13.0;
    pub const GRID_HEADER: f32 = 12.5;
    pub const META: f32 = 12.0;
    pub const GROUP_LABEL: f32 = 11.5;
    pub const BLOCK_LABEL: f32 = 10.5;
    pub const DELTA: f32 = 9.0;
    pub const CODE_EDITOR: f32 = 13.0;
    pub const CODE: f32 = 12.5;
    pub const CODE_DDL: f32 = 12.0;
}

/// The active theme, as a GPUI global.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub appearance: Appearance,
}

impl Global for Theme {}

impl Theme {
    pub fn palette(&self) -> &'static Palette {
        self.appearance.palette()
    }

    pub fn get(cx: &App) -> &Theme {
        cx.global::<Theme>()
    }

    /// The drafting grid's lines: `line` at 6% on
    /// film, white at 7% on print.
    pub fn grid_line(&self) -> Rgba {
        match self.appearance {
            Appearance::Film => with_alpha(FILM.line, 0.06),
            Appearance::Print => with_alpha(0xFFFFFF, 0.07),
        }
    }
}

/// Elevation: the only shadows, and the sheet's scrim. The
/// same in both themes.
pub mod elevation {
    /// (colour, alpha, y offset, blur) of each shadow.
    pub const POPOVER: (u32, f32, f32, f32) = (0x0D2747, 0.18, 8.0, 24.0);
    pub const MENU: (u32, f32, f32, f32) = (0x05142D, 0.35, 8.0, 24.0);
    pub const SHEET: (u32, f32, f32, f32) = (0x0D2747, 0.35, 24.0, 60.0);
    pub const SCRIM: (u32, f32) = (0x0D2747, 0.32);
    /// Sheets sit this far from the window's top.
    pub const SHEET_TOP: f32 = 76.0;
}

pub fn with_alpha(value: u32, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(value)
    }
}

pub fn shadow((value, alpha, y, blur): (u32, f32, f32, f32)) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: with_alpha(value, alpha).into(),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// A token value as a GPUI colour.
/// gpui-component colour → our token, applied by [`install`] (and checked
/// field by field by its test).
const WIDGET_COLORS: &[(WidgetField, Token)] = &[
    // Fields and inputs paint `background`; our views paint their own ground.
    (|c| &mut c.background, |p| p.panel),
    (|c| &mut c.foreground, |p| p.ink),
    (|c| &mut c.border, |p| p.rule),
    (|c| &mut c.input, |p| p.rule),
    (|c| &mut c.ring, |p| p.focus),
    (|c| &mut c.selection, |p| p.sel),
    (|c| &mut c.caret, |p| p.line),
    (|c| &mut c.link, |p| p.line),
    (|c| &mut c.link_hover, |p| p.line),
    (|c| &mut c.link_active, |p| p.line),
    (|c| &mut c.accent, |p| p.raised),
    (|c| &mut c.accent_foreground, |p| p.ink),
    (|c| &mut c.muted, |p| p.raised),
    (|c| &mut c.muted_foreground, |p| p.muted),
    (|c| &mut c.popover, |p| p.panel),
    (|c| &mut c.popover_foreground, |p| p.ink),
    (|c| &mut c.primary, |p| p.line),
    (|c| &mut c.primary_foreground, |p| p.on_line),
    (|c| &mut c.primary_hover, |p| p.line),
    (|c| &mut c.primary_active, |p| p.line),
    (|c| &mut c.secondary, |p| p.panel),
    (|c| &mut c.secondary_foreground, |p| p.ink),
    (|c| &mut c.secondary_hover, |p| p.raised),
    (|c| &mut c.secondary_active, |p| p.sel),
    (|c| &mut c.button, |p| p.panel),
    (|c| &mut c.button_foreground, |p| p.ink),
    (|c| &mut c.button_hover, |p| p.raised),
    (|c| &mut c.button_active, |p| p.sel),
    (|c| &mut c.button_primary, |p| p.line),
    (|c| &mut c.button_primary_foreground, |p| p.on_line),
    (|c| &mut c.button_primary_hover, |p| p.line),
    (|c| &mut c.button_primary_active, |p| p.line),
    (|c| &mut c.danger, |p| p.err),
    (|c| &mut c.danger_foreground, |p| p.panel),
    (|c| &mut c.success, |p| p.ok),
    (|c| &mut c.warning, |p| p.warn),
    (|c| &mut c.info, |p| p.teal),
    (|c| &mut c.list, |p| p.panel),
    (|c| &mut c.list_even, |p| p.panel),
    (|c| &mut c.list_head, |p| p.raised),
    (|c| &mut c.list_hover, |p| p.raised),
    (|c| &mut c.list_active, |p| p.sel),
    (|c| &mut c.list_active_border, |p| p.focus),
    (|c| &mut c.table, |p| p.panel),
    (|c| &mut c.table_even, |p| p.panel),
    (|c| &mut c.table_hover, |p| p.raised),
    (|c| &mut c.table_head, |p| p.raised),
    (|c| &mut c.table_head_foreground, |p| p.ink),
    (|c| &mut c.table_active, |p| p.sel),
    (|c| &mut c.table_active_border, |p| p.focus),
    (|c| &mut c.table_row_border, |p| p.hair),
    (|c| &mut c.sidebar, |p| p.side),
    (|c| &mut c.sidebar_foreground, |p| p.ink),
    (|c| &mut c.sidebar_border, |p| p.rule),
    (|c| &mut c.sidebar_accent, |p| p.sel),
    (|c| &mut c.sidebar_accent_foreground, |p| p.ink),
    (|c| &mut c.sidebar_primary, |p| p.line),
    (|c| &mut c.sidebar_primary_foreground, |p| p.on_line),
    (|c| &mut c.tab_bar, |p| p.chrome),
    (|c| &mut c.tab, |p| p.chrome),
    (|c| &mut c.tab_active, |p| p.ground),
    (|c| &mut c.tab_foreground, |p| p.muted),
    (|c| &mut c.tab_active_foreground, |p| p.ink),
    (|c| &mut c.title_bar, |p| p.chrome),
    (|c| &mut c.title_bar_border, |p| p.rule),
    (|c| &mut c.status_bar, |p| p.chrome),
    (|c| &mut c.status_bar_border, |p| p.rule),
    (|c| &mut c.window_border, |p| p.rule),
    (|c| &mut c.scrollbar_thumb, |p| p.rule),
    (|c| &mut c.scrollbar_thumb_hover, |p| p.faint),
    (|c| &mut c.skeleton, |p| p.hair),
    (|c| &mut c.drag_border, |p| p.focus),
    (|c| &mut c.drop_target, |p| p.sel),
];

type WidgetField = fn(&mut ThemeColor) -> &mut Hsla;
type Token = fn(&Palette) -> u32;

/// Sets our theme and writes its tokens into gpui-component's, whose
/// widgets (`DataTable`, `Input`, the editor, menus) colour themselves from
/// `cx.theme()`. Call at startup and when the appearance changes.
pub fn install(appearance: Appearance, cx: &mut App) {
    cx.set_global(Theme { appearance });
    let p = appearance.palette();
    let mode = match appearance {
        Appearance::Film => ThemeMode::Light,
        Appearance::Print => ThemeMode::Dark,
    };
    // The mode loads its registered theme: our colours go on top, after it.
    WidgetTheme::change(mode, None, cx);
    let highlight = highlight_theme(p, mode);
    WidgetTheme::update(cx, |t| {
        for (field, token) in WIDGET_COLORS {
            *field(&mut t.colors) = rgb(token(p)).into();
        }
        t.font_family = fonts::UI.into();
        t.mono_font_family = fonts::MONO.into();
        t.font_size = px(type_scale::BODY);
        t.mono_font_size = px(type_scale::CODE_EDITOR);
        t.radius = radius();
        t.radius_lg = radius();
        // A caret that blinks forever redraws the window twice a second
        // (1.5% CPU idle in a SQL tab): it rests after 10 s.
        t.cursor_blink =
            gpui_kit::base::input::CursorBlink::blinking(CARET_BLINK).with_idle_timeout(CARET_REST);
        if let Some(h) = highlight {
            t.highlight_theme = h;
        }
    });
}

/// The caret's blink: each phase, and how long after the last key, click
/// or focus it rests, shown.
pub const CARET_BLINK: std::time::Duration = std::time::Duration::from_millis(500);
pub const CARET_REST: std::time::Duration = std::time::Duration::from_secs(10);

/// The names gpui-component's highlighter recognises (`HIGHLIGHT_NAMES` in
/// its `highlighter/registry.rs`, 0.12.0). A grammar capture outside them
/// gets no style: tree-sitter-sequel's `float`, `conditional` and
/// `storageclass` fall back to the grammar's broader captures.
const HIGHLIGHT_NAMES: [&str; 41] = [
    "attribute",
    "boolean",
    "comment",
    "comment.doc",
    "constant",
    "constructor",
    "embedded",
    "emphasis",
    "emphasis.strong",
    "enum",
    "function",
    "hint",
    "keyword",
    "label",
    "link_text",
    "link_uri",
    "number",
    "operator",
    "predictive",
    "preproc",
    "primary",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.list_marker",
    "punctuation.special",
    "string",
    "string.escape",
    "string.regex",
    "string.special",
    "string.special.symbol",
    "tag",
    "tag.doctype",
    "text.code.span",
    "text.literal",
    "title",
    "type",
    "variable",
    "variable.special",
    "variant",
];

/// gpui-component's highlight theme for the mode with our editor and syntax
/// colours, through its JSON form (its style fields are private).
fn highlight_theme(p: &Palette, mode: ThemeMode) -> Option<Arc<HighlightTheme>> {
    let base = match mode {
        ThemeMode::Light => HighlightTheme::default_light(),
        ThemeMode::Dark => HighlightTheme::default_dark(),
    };
    let hex = |v: u32| serde_json::Value::String(format!("#{v:06X}"));
    let mut json = serde_json::to_value(&*base).ok()?;
    let style = json.get_mut("style")?.as_object_mut()?;
    for (key, v) in [
        ("editor.background", p.panel),
        ("editor.foreground", p.ink),
        ("editor.active_line.background", p.sel),
        ("editor.line_number", p.faint),
        ("editor.active_line_number", p.ink),
        ("editor.gutter.background", p.ground),
    ] {
        style.insert(key.into(), hex(v));
    }
    // Every name the highlighter knows gets a colour of ours, so nothing
    // keeps the default theme's: the five syntax tokens, `ink` for the rest.
    let syntax = style.get_mut("syntax")?.as_object_mut()?;
    for name in HIGHLIGHT_NAMES {
        let token = match name.split('.').next().unwrap_or(name) {
            // tree-sitter-sequel: ASC/DESC are `attribute`.
            "keyword" | "attribute" => p.syn_keyword,
            "string" => p.syn_string,
            "number" | "boolean" => p.syn_number,
            "function" => p.syn_function,
            "comment" => p.syn_comment,
            _ => p.ink,
        };
        syntax.insert(name.into(), serde_json::json!({ "color": hex(token) }));
    }
    match serde_json::from_value(json) {
        Ok(theme) => Some(Arc::new(theme)),
        Err(e) => {
            tracing::warn!("highlight theme not applied: {e}");
            None
        }
    }
}

pub fn color(value: u32) -> Rgba {
    rgb(value)
}

pub fn radius() -> Pixels {
    px(metrics::RADIUS)
}

/// WCAG 2.1 contrast ratio between two `0xRRGGBB` colours.
pub fn contrast(a: u32, b: u32) -> f64 {
    fn lum(c: u32) -> f64 {
        let ch = |shift: u32| {
            let v = f64::from((c >> shift) & 0xFF) / 255.0;
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
    }
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The shadows are valid and ordered: a sheet sits highest, a popover
    /// and a menu at the same height, the menu darker (it sits on more).
    #[test]
    fn elevation_is_ordered() {
        let shadows = [elevation::POPOVER, elevation::MENU, elevation::SHEET];
        for (value, alpha, y, blur) in shadows {
            assert!(value <= 0xFF_FFFF, "{value:#X} is not 0xRRGGBB");
            assert!(alpha > 0.0 && alpha <= 1.0, "alpha {alpha}");
            assert!(y > 0.0 && blur > y, "y {y}, blur {blur}");
        }
        let (_, popover, py, pb) = elevation::POPOVER;
        let (_, menu, my, mb) = elevation::MENU;
        let (_, sheet, sy, sb) = elevation::SHEET;
        assert!((py, pb) == (my, mb), "popover and menu at one height");
        assert!(menu > popover, "a menu's shadow is darker than a popover's");
        assert!(
            sy > py && sb > pb && sheet >= popover,
            "a sheet sits highest"
        );
        let (_, scrim) = elevation::SCRIM;
        assert!(scrim > 0.0 && scrim < 1.0, "the scrim lets the window show");
    }

    fn lookup(p: &Palette) -> HashMap<&'static str, u32> {
        p.entries().into_iter().collect()
    }

    #[test]
    fn every_text_pair_meets_aa() {
        let mut failures = Vec::new();
        for (name, palette) in [("film", &FILM), ("print", &PRINT)] {
            let t = lookup(palette);
            for (fg, bgs) in TEXT_PAIRS {
                for bg in *bgs {
                    let ratio = contrast(t[fg], t[bg]);
                    if ratio < 4.5 {
                        failures.push(format!("{name}: {fg} on {bg} = {ratio:.2}"));
                    }
                }
            }
            // Focus rings are UI, not text: 3:1 against the surfaces they sit on.
            for bg in ["ground", "panel", "sel"] {
                let ratio = contrast(t["focus"], t[bg]);
                if ratio < 3.0 {
                    failures.push(format!("{name}: focus on {bg} = {ratio:.2}"));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "below WCAG AA:\n{}",
            failures.join("\n")
        );
    }

    /// Every token has a unique kebab-case name and a 24-bit value, and the
    /// two themes are what their names say: Print (dark) has a darker ground
    /// and lighter ink than Film (light).
    #[test]
    fn palettes_are_well_formed() {
        for (name, palette) in [("film", &FILM), ("print", &PRINT)] {
            let entries = palette.entries();
            let mut seen = std::collections::HashSet::new();
            for (token, value) in &entries {
                assert!(seen.insert(*token), "{name}: {token} twice");
                assert!(
                    !token.is_empty() && token.chars().all(|c| c.is_ascii_lowercase() || c == '-'),
                    "{name}: {token} is not kebab-case"
                );
                assert!(*value <= 0xFF_FFFF, "{name}-{token}: {value:#X}");
            }
        }
        let luminance = |v: u32| contrast(v, 0x000000);
        assert!(luminance(PRINT.ground) < luminance(FILM.ground));
        assert!(luminance(PRINT.ink) > luminance(FILM.ink));
    }

    #[test]
    fn contrast_reference_values() {
        assert!((contrast(0x000000, 0xFFFFFF) - 21.0).abs() < 1e-9);
        assert!((contrast(0x777777, 0x777777) - 1.0).abs() < 1e-9);
    }

    /// Gpui-component's widgets get our tokens, fonts, radius and
    /// syntax colours, in both themes and when switching back and forth.
    #[gpui_kit::test]
    fn widgets_take_our_tokens(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::input::HighlightStyleResolver;

        cx.update(|cx| {
            gpui_kit::component::init(cx);
            for appearance in [Appearance::Print, Appearance::Film, Appearance::Print] {
                install(appearance, cx);
                let p = appearance.palette();
                let h = |v: u32| -> Hsla { rgb(v).into() };
                let t = WidgetTheme::global(cx);
                assert_eq!(Theme::get(cx).appearance, appearance);
                assert_eq!(t.mode.is_dark(), appearance == Appearance::Print);
                let mut colors = t.colors;
                for (i, (field, token)) in WIDGET_COLORS.iter().enumerate() {
                    assert_eq!(*field(&mut colors), h(token(p)), "WIDGET_COLORS[{i}]");
                }
                assert_eq!(WIDGET_COLORS.len(), 73);
                assert_eq!(t.colors.background, h(p.panel));
                assert_eq!(t.font_family.as_ref(), fonts::UI);
                assert_eq!(t.mono_font_family.as_ref(), fonts::MONO);
                assert_eq!(t.radius, radius());
                let colour = |name: &str| t.highlight_theme.style(name).and_then(|s| s.color);
                assert_eq!(colour("keyword"), Some(h(p.syn_keyword)));
                assert_eq!(colour("attribute"), Some(h(p.syn_keyword)));
                assert_eq!(colour("string.escape"), Some(h(p.syn_string)));
                assert_eq!(colour("number"), Some(h(p.syn_number)));
                assert_eq!(colour("function"), Some(h(p.syn_function)));
                assert_eq!(colour("comment.doc"), Some(h(p.syn_comment)));
                for name in HIGHLIGHT_NAMES {
                    assert!(colour(name).is_some(), "{name} has no colour of ours");
                }
                assert_eq!(colour("type"), Some(h(p.ink)));
                assert_eq!(t.highlight_theme.style.editor_background, Some(h(p.panel)));
            }
        });
    }
}
