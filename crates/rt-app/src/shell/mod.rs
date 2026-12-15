//! App-wide pieces: actions and menus, theme and fonts, bundled assets,
//! pane sizes, crash reports, and the headless snapshot entry.

pub mod actions;
pub mod assets;
pub mod crash;
pub mod fonts;
pub mod menus;
pub mod panes;
#[cfg(feature = "snapshot")]
pub mod snapshot;
pub mod theme;
pub mod warm;
