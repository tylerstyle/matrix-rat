//! People & safety helpers: ignored users, content reporting, and user directory search.
//!
//! | File | Holds |
//! |---|---|
//! | `ignored.rs` | who is ignored, and the changes to that list |
//! | `report.rs` | reporting a message to the people who run the server |
//! | `user_search.rs` | looking for people in the server's directory |
//!
//! Here: [`safe_mxc`], the check of the address that a room's or a person's picture is said to
//! have.

mod ignored;
mod report;
mod user_search;

use matrix_sdk::ruma::MxcUri;

pub(super) use ignored::{IgnoreTracker, IgnoredSet, LOCAL_IGNORE_GRACE, is_ignored_in};
pub(super) use report::report_content;
pub(super) use user_search::UserSearcher;

/// Accepts only well-formed `mxc://server/id` URIs without whitespace or control chars.
pub(super) fn safe_mxc(uri: &MxcUri) -> Option<String> {
    let valid = uri
        .parts()
        .is_ok_and(|(server, id)| !matches!(server.as_str(), "" | "." | "..") && !id.is_empty());
    if !valid {
        return None;
    }
    let text = uri.to_string();
    (!text.contains(|c: char| c.is_control() || c.is_whitespace())).then_some(text)
}

#[cfg(test)]
mod tests;
