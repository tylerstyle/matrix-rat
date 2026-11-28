//! matrix-rat in the browser: the page's shell around the engine (docs/WEB-PHASE-2.md
//! §2), as `shell::terminal` is the terminal's.

// A `RefCell` borrow held across an `.await` would be a panic at the next event (§2).
#![deny(clippy::await_holding_refcell_ref)]
// As in the engine: every match on one of our own enums names its variants.
#![warn(clippy::wildcard_enum_match_arm)]
#![cfg_attr(test, allow(clippy::wildcard_enum_match_arm))]

pub mod keys;
pub mod pointer;
pub mod storage;
pub mod page;
