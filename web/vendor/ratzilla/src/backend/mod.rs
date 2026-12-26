//! ## Backends
//!
//! This vendored copy has one backend for rendering terminal UIs in the browser:
//!
//! - [`DomBackend`]: Renders cells as HTML elements. Unicode and emoji, linear text selection,
//!   underline and strikethrough, in every browser; no hyperlinks.
//!
//! It supports [`WebEventHandler`] for all mouse events, with grid coordinate translation.
//!
//! Upstream's `WebGl2Backend` and `CanvasBackend` are not in it (`PATCHES.md`, section 1).
//!
//! [`DomBackend`]: dom::DomBackend
//! [`WebEventHandler`]: crate::WebEventHandler

/// DOM backend.
pub mod dom;

/// Color handling.
mod color;
/// Event callback management.
pub(super) mod event_callback;
/// Backend utilities.
pub(crate) mod utils;

/// Cell size metrics for backends.
pub mod cell_sized;
/// Cursor shapes.
pub mod cursor;
