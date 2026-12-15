//! The rust-table desktop app: views, theme, storage. `main.rs` starts it;
//! integration tests and examples use the same modules.

// The `Action` derive names `gpui::`; GPUI comes through gpui-kit only.
extern crate gpui_kit as gpui;

pub mod actions;
pub mod assets;
pub mod backend;
pub mod cell_edit;
pub mod cell_view;
pub mod completion;
pub mod components;
pub mod connect_result;
pub mod connection_form;
pub mod connection_list;
pub mod crash;
pub mod export;
pub mod fonts;
pub mod grid;
pub mod history;
pub mod import;
pub mod menus;
pub mod pager;
pub mod panes;
pub mod picker;
pub mod read_only;
pub mod revision;
pub mod secrets;
pub mod settings;
pub mod sidebar;
#[cfg(feature = "snapshot")]
pub mod snapshot;
pub mod store;
pub mod structure;
pub mod text;
pub mod theme;
pub mod views;
pub mod warm;
pub mod workspace;
