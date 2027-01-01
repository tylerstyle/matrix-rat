//! Who has read up to a message, as far as they tell. The newest [`ReadBy::KEPT`] are kept by name,
//! the others only counted.

use std::fmt;

use super::disambiguated;

/// The people whose read receipt sits on a message: never ourselves, never its sender.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadBy {
    /// Newest first; at most `ReadBy::KEPT` of them.
    pub readers: Vec<Reader>,
    /// How many there are in all.
    pub total: u32,
}

impl ReadBy {
    /// Names kept per message; the rest are only counted.
    pub const KEPT: usize = 20;

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Reader {
    /// Display name, safe to show.
    pub name: String,
    /// Their user ID, which their colour comes from as a sender's does; `None` for
    /// demo data.
    pub id: Option<String>,
    /// Someone else in the room goes by the same name (see [`Reader::shown_name`]).
    pub ambiguous: bool,
    /// When they read it, in milliseconds since 1970; `None` if the receipt does not say, and
    /// for demo data.
    pub at: Option<u64>,
    /// The same in words ("14:05", or with the day when it was not today); empty if
    /// the receipt does not say.
    pub time: String,
}

impl Reader {
    /// What tells them from anyone else (see [`super::Message::sender_key`]).
    pub fn key(&self) -> &str {
        self.id.as_deref().unwrap_or(&self.name)
    }

    /// Their name as a list of readers shows it: with their user ID where someone else
    /// in the room goes by the same name. (A read marker has no room for the ID: its
    /// initials are in the colour of the ID instead.)
    pub fn shown_name(&self) -> std::borrow::Cow<'_, str> {
        match &self.id {
            Some(id) if self.ambiguous => disambiguated(&self.name, id).into(),
            _ => self.name.as_str().into(),
        }
    }
}

/// Hand-written: who read it stays out of logs.
impl fmt::Debug for Reader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}
