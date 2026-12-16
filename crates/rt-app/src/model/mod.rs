//! The app's state and rules without GPUI, so they are tested without a
//! window. Each view in [`crate::views`] draws one of these.

pub mod completion;
pub mod connections;
pub mod explain;
pub mod grid;
pub mod text;
pub mod transfer;
pub mod workspace;
