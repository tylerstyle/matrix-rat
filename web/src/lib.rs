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
//! What is pure is built and tested natively too (`cargo test --workspace`): the keys
//! ([`keys`]), the cell under the pointer ([`pointer`]), the storage over a map
//! ([`storage`]), the file rules ([`files`]), browser notifications ([`notify`]), the
//! page's words ([`page`]) and the update prompt's state ([`update`]). What touches the
//! page is wasm32's only.
//!
//! In this step (10) the page runs the demo (`?demo`) with a desktop's keyboard and
//! mouse. The session (login, restore) is step 11; touch, paste and the whole key
//! translation step 13; the key bar step 14; the text field step 15.

// A `RefCell` borrow held across an `.await` would be a panic at the next event (§2).
#![deny(clippy::await_holding_refcell_ref)]
// As in the engine: every match on one of our own enums names its variants.
#![warn(clippy::wildcard_enum_match_arm)]
#![cfg_attr(test, allow(clippy::wildcard_enum_match_arm))]

pub mod files;
pub mod keys;
pub mod notify;
pub mod page;
pub mod pointer;
pub mod storage;
pub mod update;

#[cfg(all(target_family = "wasm", feature = "bench-pictures"))]
mod bench;
#[cfg(target_family = "wasm")]
mod dom;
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
