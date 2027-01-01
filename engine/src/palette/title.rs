//! What an entry of the palette is called, and what is written after that.
//!
//! The two are kept apart, because the name alone is said in a sentence when the entry cannot be
//! done ("Leave Rats: you are not in this room yet"). It is never cut out of the written title: the
//! name of a room or a person may be in it, and may itself end in dots or in words in brackets.

use std::borrow::Cow;
use std::fmt;

/// (Not `Debug`: there are names in it.)
#[derive(Clone)]
pub(super) struct Title {
    name: Cow<'static, str>,
    /// Something more is asked for before anything is done: a "…" says so.
    asks: bool,
    /// In brackets: what it is set to, or why it cannot be done.
    note: Option<Cow<'static, str>>,
}

impl Title {
    /// Words of ours as they stand in a table, where the dots belong to them. (That nobody else's
    /// name is in them, the lifetime sees to.)
    pub(super) fn ours(words: &'static str) -> Self {
        match words.strip_suffix('…') {
            Some(name) => Self::asking(name),
            None => Self::named(words),
        }
    }

    /// A name as it is, or a sentence with one in it.
    pub(super) fn named(name: impl Into<Cow<'static, str>>) -> Self {
        Self {
            name: name.into(),
            asks: false,
            note: None,
        }
    }

    /// The same for what asks for something more first.
    pub(super) fn asking(name: impl Into<Cow<'static, str>>) -> Self {
        Self {
            asks: true,
            ..Self::named(name)
        }
    }

    /// With `note` in brackets after it.
    pub(super) fn with(self, note: impl Into<Cow<'static, str>>) -> Self {
        Self {
            note: Some(note.into()),
            ..self
        }
    }

    /// What it is called, without what is written after it.
    pub(super) fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for Title {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        // (The name of a room can be cut, and ends in dots of its own then.)
        if self.asks && !self.name.ends_with('…') {
            f.write_str("…")?;
        }
        match &self.note {
            Some(note) => write!(f, " ({note})"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_what_looks_like_something_added_to_it() {
        let reason = "not allowed";
        for (title, written, name) in [
            (
                Title::ours("Create a room…"),
                "Create a room…",
                "Create a room",
            ),
            (Title::ours("Room info"), "Room info", "Room info"),
            (
                Title::asking("Leave x (not allowed)"),
                "Leave x (not allowed)…",
                "Leave x (not allowed)",
            ),
            (
                Title::asking("Invite someone to a very long na…").with(reason),
                "Invite someone to a very long na… (not allowed)",
                "Invite someone to a very long na…",
            ),
            (Title::named("Wait for it…"), "Wait for it…", "Wait for it…"),
            (
                Title::ours("Record a voice message").with("no microphone found"),
                "Record a voice message (no microphone found)",
                "Record a voice message",
            ),
        ] {
            assert_eq!(title.to_string(), written);
            assert_eq!(title.name(), name);
        }
    }
}
