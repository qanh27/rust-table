//! The rust-table desktop app. `main.rs` starts it; integration tests and
//! examples use the same modules.
//!
//! - [`model`]: the app's state and rules without GPUI, tested without a window.
//! - [`components`]: reusable GPUI widgets.
//! - [`views`]: the windows, which draw a model with components.
//! - [`shell`]: app-wide pieces: actions, menus, theme, fonts, panes, crash.
//! - [`storage`]: what the app keeps on disk and in the Keychain.
//! - [`backend`]: the link to `rt-service`.

// The `Action` derive names `gpui::`; GPUI comes through gpui-kit only.
extern crate gpui_kit as gpui;

pub mod backend;
pub mod components;
pub mod model;
pub mod shell;
pub mod storage;
pub mod views;
