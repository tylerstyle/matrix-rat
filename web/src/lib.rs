//! matrix-rat in the browser: the page's shell around the engine (docs/WEB-PHASE-2.md
//! §2), as `shell::terminal` is the terminal's.
//!
//! The page (`index.html`) holds a thin top bar with the version, `#term` for the grid
//! and an overlay for when the app cannot go on. At start the shell refuses to run in a
//! frame, waits for the bundled font, builds the engine's `App` over the browser's
//! storage and draws it into ratzilla's DOM grid. Everything runs on the page's one
//! thread: input is handled in the DOM listener that got it, a tick and the search
//! timers are tasks of their own, and a frame is drawn on an animation frame when the
//! app says something changed (`shell`). Once the app has started, the page registers
//! its service worker (`sw.js`), which keeps the build's files for a start without the
//! network, and the bar offers a new build when one waits (`service_worker`).
//!
//! What is pure is built and tested natively too (`cargo test --workspace`): the native
//! text field rules ([`field`]), the file rules ([`files`]), the key bar and its Ctrl/Alt
//! latch ([`keybar`]), the keys ([`keys`]), browser notifications ([`notify`]), the page's
//! words ([`page`]), the cell under the pointer ([`pointer`]), the storage over a map
//! ([`storage`]), the update prompt's state ([`update`]) and the visual viewport geometry
//! ([`viewport`]). What touches the
//! page is wasm32's only.
//!
//! The page runs live sessions (or `?demo`) with keyboard, mouse, touch, paste, files,
//! half-block pictures, the service worker, visual viewport sizing, the HTML key bar, and
//! the native text field + Send button.

// A `RefCell` borrow held across an `.await` would be a panic at the next event (§2).
#![deny(clippy::await_holding_refcell_ref)]
// As in the engine: every match on one of our own enums names its variants.
#![warn(clippy::wildcard_enum_match_arm)]
#![cfg_attr(test, allow(clippy::wildcard_enum_match_arm))]

pub mod avatars;
pub mod field;
pub mod files;
pub mod keybar;
pub mod keys;
pub mod notify;
pub mod page;
pub mod pointer;
pub mod storage;
pub mod update;
pub mod viewport;

#[cfg(target_family = "wasm")]
mod avatars_dom;
#[cfg(all(target_family = "wasm", feature = "bench-pictures"))]
mod bench;
#[cfg(target_family = "wasm")]
mod dom;
#[cfg(target_family = "wasm")]
mod field_dom;
#[cfg(target_family = "wasm")]
mod files_dom;
#[cfg(target_family = "wasm")]
mod listen;
#[cfg(target_family = "wasm")]
mod lock;
#[cfg(target_family = "wasm")]
mod notify_dom;
#[cfg(target_family = "wasm")]
mod service_worker;
#[cfg(target_family = "wasm")]
mod shell;
#[cfg(target_family = "wasm")]
mod start;
