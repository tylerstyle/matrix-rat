//! A row in the list of a room's pinned messages: who wrote it and when, and a line of its text, or
//! that it is deleted or cannot be read.

use std::fmt;

/// Summary of one pinned event for the Pinned Messages popup.
#[derive(Clone, PartialEq, Eq)]
pub struct PinnedMessage {
    pub event_id: String,
    pub sender: String,
    pub sender_id: Option<String>,
    /// The day in words, for the demo's messages, which have no date; empty where
    /// there is one.
    pub day: String,
    /// The day it was sent on: the popup names the day ("Yesterday") from it when it
    /// is drawn, so a list loaded before midnight (or kept in the worker's cache)
    /// does not call yesterday's message today's.
    pub date: Option<jiff::civil::Date>,
    pub time: String,
    pub snippet: String,
    pub redacted: bool,
    pub undecryptable: bool,
    pub ignored: bool,
}

/// Redacts event IDs, sender IDs, and message content.
impl fmt::Debug for PinnedMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PinnedMessage({} chars, redacted: {}, undecryptable: {}, ignored: {})",
            self.snippet.len(),
            self.redacted,
            self.undecryptable,
            self.ignored
        )
    }
}
