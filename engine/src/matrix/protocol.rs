//! What the two halves of the program say to each other. The app (`crate::app`, with all that is
//! drawn) never calls the Matrix SDK; the worker (`matrix`) owns the SDK and draws nothing. The app
//! sends a [`MatrixCmd`], the worker answers and tells news with a [`MatrixEvent`]. Many carry a
//! number (`request`, `send`, `generation`) that comes back with the answer, so that the app knows
//! an answer that comes too late.
//!
//! Here is what both carry; the commands are in `protocol/commands.rs`, the events in
//! `protocol/events.rs`. The events travel through `channel.rs`, and `home.rs` says where the worker
//! handles each command.

mod commands;
mod events;

pub use commands::MatrixCmd;
pub use events::MatrixEvent;

/// A password, a passphrase or a recovery key on its way to the worker: wiped from
/// memory when dropped. See [`crate::lineedit::LineEdit`] for what that does not
/// cover.
pub type Secret = zeroize::Zeroizing<String>;

/// Outcome error of [`MatrixCmd::EventByTimestamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateJumpError {
    NotFound,
    Unsupported,
    Failed,
}

/// What became of a message after [`MatrixCmd::RetryDecryption`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retried {
    Decrypted,
    /// Still no key.
    StillLocked,
    /// No longer in the timeline as a message of its own: decrypted into an edit or
    /// a reaction (which show on the message they belong to), or no longer loaded.
    /// Which of the two cannot be told.
    Gone,
}

#[derive(Clone, PartialEq, Eq)]
pub enum SyncStatus {
    /// Started, and no answer of the server yet.
    Connecting,
    /// The server answers.
    Synced,
    /// It runs, and for longer than a long poll takes no answer has come
    /// ([`sync_retry::PATIENCE`](super::sync_retry::PATIENCE)).
    NoAnswer,
    Offline,
    Error(String),
    Stopped,
}

/// Hand-written: an error is the SDK's own text.
impl std::fmt::Debug for SyncStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Connecting => "Connecting",
            Self::Synced => "Synced",
            Self::NoAnswer => "NoAnswer",
            Self::Offline => "Offline",
            Self::Error(_) => "Error",
            Self::Stopped => "Stopped",
        })
    }
}

/// The sync's last failure, for Settings > Connection and the browser's offer to load
/// the page anew. Nothing in it is private (see [`crate::logsafe::Why`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTrouble {
    /// What failed, in a few words: "store: TransactionInactiveError", "HTTP 502",
    /// "network: request failed".
    pub why: String,
    /// When, on the clock ("07:20").
    pub at: String,
    /// Failures in a row, this one included.
    pub in_a_row: u32,
    /// The app failed with what the server sent, several times in a row, and the sync
    /// has not held since: in the browser, loading the page anew is worth offering (it
    /// ended such a loop on an iPhone).
    pub reload: bool,
    /// The server answered, if only with an error: it is there, and what else it is asked may
    /// well come through.
    pub answered: bool,
}

/// Whether this device can read encrypted history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStatus {
    Unknown,
    /// Nothing to do: recovery is set up and this device has the keys.
    Ready,
    /// The account has no recovery set up.
    NotSetUp,
    /// The account has recovery, but this device still needs the recovery key.
    NeedsKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomCategory {
    Invite,
    Knock,
    Favourite,
    Person,
    Room,
    LowPriority,
}

impl RoomCategory {
    #[cfg(test)]
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Invite | Self::Knock)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct RoomSummary {
    pub id: String,
    pub name: String,
    pub category: RoomCategory,
    /// Notification count, shown as a badge.
    pub notifications: u64,
    /// The latest message in one line ("ann: see you then"), if known.
    pub preview: Option<String>,
    /// The count as the server reports it; unlike ours it needs nothing from us.
    pub server_notifications: u64,
    pub mention: bool,
    /// Unread mention count for this room.
    pub mentions: u64,
    /// Has unread messages, even if they do not notify.
    pub unread: bool,
    /// The user marked the room as unread by hand, here or in another client.
    pub marked_unread: bool,
    /// `mxc://` address of the room's picture (for a chat with one person without
    /// a picture of its own: that person's).
    pub avatar: Option<String>,
    /// Canonical alias (e.g. `#rust:matrix.org`), when set.
    pub alias: Option<String>,
    /// True for direct chats (`m.direct`), even when moved to Favourites or Low priority.
    pub direct: bool,
    /// True when the room's notification mode is `Mute`.
    pub muted: bool,
    /// Encrypted, or not known to be unencrypted yet.
    pub encrypted: bool,
    /// Number of unique participants currently in an active room call (`m.call.member`).
    pub call_participants: usize,
    /// The room it continues in (it was upgraded or closed), and the room it continues.
    pub lineage: crate::replaced::Lineage,
}

/// Hand-written: which room, its name and its latest message stay out of logs.
impl std::fmt::Debug for RoomSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomSummary")
            .field("category", &self.category)
            .field("notifications", &self.notifications)
            .field("mention", &self.mention)
            .field("mentions", &self.mentions)
            .field("unread", &self.unread)
            .field("marked_unread", &self.marked_unread)
            .field("direct", &self.direct)
            .field("muted", &self.muted)
            .field("encrypted", &self.encrypted)
            .field("call_participants", &self.call_participants)
            .field("lineage", &self.lineage)
            .finish_non_exhaustive()
    }
}

impl RoomSummary {
    #[cfg(test)]
    pub fn is_pending(&self) -> bool {
        self.category.is_pending()
    }
}

/// A user returned by the homeserver's user directory search.
#[derive(Clone, PartialEq, Eq)]
pub struct UserMatch {
    pub user_id: String,
    pub display_name: Option<String>,
    /// Safe `mxc://` address of the user's avatar, if any.
    pub avatar: Option<String>,
}

impl std::fmt::Debug for UserMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserMatch")
            .field("has_name", &self.display_name.is_some())
            .field("has_avatar", &self.avatar.is_some())
            .finish()
    }
}

/// Metadata attached to [`MatrixEvent::Timeline`] when it shows a detached
/// slice centered around an older event rather than the live tip.
#[derive(Clone, PartialEq, Eq)]
pub struct DetachedTimeline {
    /// Event id the detached slice was centered on.
    pub target_event: String,
    /// Thread root event id when `/context` resolved to a thread timeline.
    pub thread_root: Option<String>,
    /// Whether forward pagination has already reached the live end.
    pub reached_end: bool,
}

/// Hand-written: which event and thread stay out of logs.
impl std::fmt::Debug for DetachedTimeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetachedTimeline")
            .field("thread", &self.thread_root.is_some())
            .field("reached_end", &self.reached_end)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
