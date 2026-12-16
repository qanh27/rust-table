//! Bundled fonts (SIL OFL 1.1; licences in `assets/fonts/`). Static weights
//! instanced from the upstream variable fonts, so GPUI sees plain families.

use std::borrow::Cow;
use std::sync::Arc;

use gpui_kit::{App, Font, FontFeatures, FontWeight, SharedString};

/// UI and data face.
pub const UI: &str = "Sofia Sans Semi Condensed";
/// SQL, types and DDL only (the Mono Is For SQL rule).
pub const MONO: &str = "Red Hat Mono";

macro_rules! font_bytes {
    ($file:literal) => {
        Cow::Borrowed(include_bytes!(concat!("../../assets/fonts/", $file)).as_slice())
    };
}

/// The bundled faces' files.
pub fn faces() -> Vec<Cow<'static, [u8]>> {
    vec![
        font_bytes!("SofiaSansSemiCondensed-Regular.ttf"),
        font_bytes!("SofiaSansSemiCondensed-Medium.ttf"),
        font_bytes!("SofiaSansSemiCondensed-SemiBold.ttf"),
        font_bytes!("SofiaSansSemiCondensed-Bold.ttf"),
        font_bytes!("SofiaSansSemiCondensed-Italic.ttf"),
        font_bytes!("SofiaSansSemiCondensed-BoldItalic.ttf"),
        font_bytes!("RedHatMono-Regular.ttf"),
        font_bytes!("RedHatMono-Medium.ttf"),
    ]
}

/// Register the bundled fonts with GPUI. Call once at startup.
pub fn load(cx: &App) -> anyhow::Result<()> {
    cx.text_system().add_fonts(faces())
}

/// The UI face with tabular, lining figures, so numbers align in columns.
pub fn ui(weight: FontWeight) -> Font {
    Font {
        family: SharedString::new_static(UI),
        features: FontFeatures(Arc::new(vec![("tnum".into(), 1), ("lnum".into(), 1)])),
        fallbacks: None,
        weight,
        style: Default::default(),
    }
}

/// The UI face, italic (NULL in the grid).
pub fn ui_italic(weight: FontWeight) -> Font {
    Font {
        style: gpui_kit::FontStyle::Italic,
        ..ui(weight)
    }
}

/// The code face.
pub fn mono(weight: FontWeight) -> Font {
    Font {
        family: SharedString::new_static(MONO),
        features: FontFeatures::default(),
        fallbacks: None,
        weight,
        style: Default::default(),
    }
}
