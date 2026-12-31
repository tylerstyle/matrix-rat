//! A room as the app keeps it: with its messages, and with what the room list and the header show
//! of it. The worker sends the list of rooms as [`crate::matrix::RoomSummary`]; the app makes its
//! rooms from that and keeps in them what is its own, as the messages and the draft.

use std::fmt;

use super::{Message, RoomPower};

#[derive(Clone)]
pub struct Room {
    /// Stable identity (the Matrix room id); indices change as the list reorders.
    pub id: String,
    pub name: String,
    pub kind: RoomKind,
    /// Notification count shown as a badge.
    pub unread: u32,
    /// Has unread messages, even without a notification count.
    pub bold: bool,
    /// Marked as unread by hand (here or in another client), until it is opened,
    /// marked as read or written in. Looks like a room with unread messages.
    pub marked_unread: bool,
    pub mention: bool,
    /// Unread mention count for this room.
    pub mentions: u32,
    pub online: bool,
    pub typing: Option<String>,
    pub messages: Vec<Message>,
    /// Unsent text, kept while another room is open.
    pub draft: String,
    /// `mxc://` address of the room's picture.
    pub avatar: Option<String>,
    /// The latest message in one line, for the room list.
    pub preview: Option<String>,
    /// The server's notification count as last seen, to notice when it rises.
    pub server_count: u64,
    /// Canonical room alias (e.g. `#rust:matrix.org`), if any.
    pub alias: Option<String>,
    /// True for direct chats (`m.direct`), even when moved to Favourites or Low priority.
    pub direct: bool,
    /// True when the room's notification mode is `Mute` (excluded from space unread counts).
    pub muted: bool,
    /// The room is encrypted, or it is not known yet that it is not (a link in it must
    /// not be given to the homeserver on a guess).
    pub encrypted: bool,
    /// Power levels and moderation rights for the current user in this room.
    pub power: RoomPower,
    /// Event IDs listed in `m.room.pinned_events` (server order).
    pub pinned_ids: Vec<String>,
    /// Deduplicated bridge network names declared by `m.bridge` / `uk.half-shot.bridge`.
    pub bridges: Vec<String>,
    /// Number of unique participants currently in an active room call (`m.call.member`).
    pub call_participants: usize,
    /// The room it continues in (it was upgraded or closed), and the room it continues.
    pub lineage: crate::replaced::Lineage,
}

/// Hand-written: which room, its name, its messages and the draft stay out of logs.
impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Room")
            .field("kind", &self.kind)
            .field("unread", &self.unread)
            .field("bold", &self.bold)
            .field("marked_unread", &self.marked_unread)
            .field("mention", &self.mention)
            .field("mentions", &self.mentions)
            .field("messages", &self.messages.len())
            .field("draft_bytes", &self.draft.len())
            .field("direct", &self.direct)
            .field("muted", &self.muted)
            .field("encrypted", &self.encrypted)
            .field("power", &self.power)
            .field("pinned", &self.pinned_ids.len())
            .field("bridges", &self.bridges.len())
            .field("call_participants", &self.call_participants)
            .field("lineage", &self.lineage)
            .finish_non_exhaustive()
    }
}

impl Room {
    /// Whether this room is an unresolved invitation or outgoing join request.
    pub fn is_pending(&self) -> bool {
        self.kind.is_pending()
    }

    /// Why something that takes a right in the room is refused: `not_allowed`, unless we are
    /// in the room and its permissions have not arrived yet.
    pub fn refusal(&self, not_allowed: impl Into<String>) -> String {
        if self.power.levels_known || self.is_pending() {
            not_allowed.into()
        } else {
            crate::manage::PERMISSIONS_NOT_YET.to_owned()
        }
    }

    /// Whether the room has news that notifies: a number on its badge that counts.
    /// The window title adds these numbers up and the rooms bar shows these rooms.
    ///
    /// - A muted room does not count (its badge is not news either).
    /// - A room marked unread by hand, or bold without a number, has nothing to count.
    /// - Invitations and join requests are not messages; the room list shows them apart.
    pub fn notifies(&self) -> bool {
        self.unread > 0 && !self.muted && !self.is_pending()
    }

    /// Whether the room list shows the room as unread, for whatever reason.
    pub fn shows_unread(&self) -> bool {
        self.bold || self.unread > 0 || self.mention || self.marked_unread
    }

    /// How many unread mentions this room has that notify (0 if muted, pending, or none).
    /// Falls back to `1` when `mention` is set without an explicit count (e.g. unit tests).
    pub fn mention_count(&self) -> u32 {
        if self.muted || self.is_pending() {
            return 0;
        }
        if self.mentions > 0 {
            self.mentions
        } else if self.mention {
            1
        } else {
            0
        }
    }

    pub fn new(id: &str, name: &str, kind: RoomKind) -> Room {
        Room {
            id: id.into(),
            ..room(name, kind, 0, Vec::new())
        }
    }
}

/// A demo room; its name doubles as its id.
pub(super) fn room(name: &str, kind: RoomKind, unread: u32, messages: Vec<Message>) -> Room {
    Room {
        id: name.into(),
        name: name.into(),
        kind,
        unread,
        bold: unread > 0,
        marked_unread: false,
        mention: false,
        mentions: 0,
        online: false,
        typing: None,
        messages,
        draft: String::new(),
        avatar: None,
        preview: None,
        server_count: 0,
        alias: None,
        direct: kind == RoomKind::Person,
        muted: false,
        encrypted: true,
        power: RoomPower {
            levels_known: true,
            can_invite: true,
            ..RoomPower::default()
        },
        pinned_ids: Vec::new(),
        bridges: Vec::new(),
        call_participants: 0,
        lineage: Default::default(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomKind {
    Invite,
    Knock,
    Favourite,
    Person,
    Room,
    LowPriority,
}

impl RoomKind {
    pub const SECTIONS: [RoomKind; 6] = [
        RoomKind::Invite,
        RoomKind::Knock,
        RoomKind::Favourite,
        RoomKind::Person,
        RoomKind::Room,
        RoomKind::LowPriority,
    ];

    pub fn title(self) -> &'static str {
        match self {
            RoomKind::Invite => "Invites",
            RoomKind::Knock => "Pending knocks",
            RoomKind::Favourite => "Favourites",
            RoomKind::Person => "People",
            RoomKind::Room => "Rooms",
            RoomKind::LowPriority => "Low priority",
        }
    }

    pub fn is_pending(self) -> bool {
        matches!(self, Self::Invite | Self::Knock)
    }

    /// Toast message shown when trying a member-only action on an unresolved invite or knock.
    pub fn pending_hint(self) -> &'static str {
        match self {
            Self::Knock => "Wait for your join request to be accepted first",
            Self::Invite | Self::Favourite | Self::Person | Self::Room | Self::LowPriority => {
                "Accept the invitation first"
            }
        }
    }
}

/// Aggregated unread state for a space (or "All rooms").
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SpaceUnread {
    pub unread: bool,
    pub notifications: u64,
    pub mention: bool,
}
