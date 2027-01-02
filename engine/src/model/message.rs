//! A message as the timeline shows it. [`Message`] also stands for the lines between messages, as a
//! join or "new messages below" ([`MsgKind`]).
//!
//! [`ItemRef`] is how the app tells the worker which message it means: one of ours that the server
//! has not confirmed yet has no event ID.

use std::fmt;

use super::{
    Attachment, ChangesWaiting, Deletion, ImageInfo, MediaKind, PollInfo, ReadBy, Shield,
    ThreadSummary, TriedAgain, UtdWhy, disambiguated,
};

#[derive(Clone, Default)]
pub struct Message {
    /// Stable identity within the room's timeline; empty for demo data.
    pub id: String,
    /// `None` for demo data and for lines that are not events.
    pub item: Option<ItemRef>,
    pub kind: MsgKind,
    pub state: SendState,
    pub sender: String,
    /// Full Matrix user ID (`@user:server`), when known (real events from the SDK).
    pub sender_id: Option<String>,
    /// Someone else in the room goes by the same name, as the SDK finds: the name is
    /// shown with the user ID (see [`Message::sender_name`]).
    pub sender_ambiguous: bool,
    pub time: String,
    /// The day in words ("Today", "Yesterday", "Tue 3 Nov 2026"), for a message
    /// without a `date` (the demo's): its day lines go where these change and say
    /// them. The worker writes them for its messages too, on its own day, and writes
    /// them again only when the room changes, so after midnight they can be a day
    /// behind: nothing reads them where there is a date.
    pub day: String,
    /// The day it was sent on, in the user's time zone, worked out with `time`: the
    /// interface tells days apart by it, and makes from it the date beside the time
    /// and the day lines' words, as on the day they are drawn. `None` for demo data
    /// and lines that are not events.
    pub date: Option<jiff::civil::Date>,
    /// When it was sent, in milliseconds since 1970: as the sender's server says, or
    /// for a message of ours on its way, when it was queued. `None` for demo data.
    pub sent_at: Option<u64>,
    /// The day and the time zone that the worker wrote its times for, those of who read it with them:
    /// where the app is at another day or zone by the time that it takes the message in, it writes them
    /// again. `None` for what does not come with a room's timeline.
    pub seen_on: Option<(jiff::civil::Date, crate::time::Offsets)>,
    /// It came encrypted, whether or not it could be decrypted.
    pub encrypted: bool,
    pub body: String,
    pub own: bool,
    pub edited: bool,
    pub pinned: bool,
    /// The user saved it for later (see `crate::saved`); set by the app, not the worker.
    pub saved: bool,
    /// The formatted (HTML) version of the body, when the sender provided one.
    pub html: Option<String>,
    /// Sender and text of the message this one replies to.
    pub reply_to: Option<(String, String)>,
    /// The user ID of whoever wrote the message replied to, when known: who is quoted
    /// is told apart from a namesake as a sender is (see [`super::mark_namesakes`]).
    pub reply_sender: Option<String>,
    /// For a line about someone (a membership change, a new profile): their name as
    /// the line begins with it, and their user ID (see [`super::mark_namesakes`]).
    pub subject: Option<(String, String)>,
    /// Event id of the message this one replies to.
    pub reply_event: Option<String>,
    pub reactions: Vec<Reaction>,
    /// Set for picture messages; `body` then holds the text shown when pictures are off.
    pub image: Option<ImageInfo>,
    /// Set for file, audio and video messages.
    pub file: Option<Attachment>,
    /// Set for a message that started a thread.
    pub thread: Option<ThreadSummary>,
    /// Set for Matrix poll start events (`org.matrix.msc3381.poll.start` / `m.poll.*`).
    pub poll: Option<PollInfo>,
    /// Bytes sent and bytes in all, while a file of ours is on its way to the server.
    pub upload: Option<(u64, u64)>,
    /// Why sending failed, in a few words.
    pub send_error: Option<String>,
    /// Sending failed for good: the file to send was lost before its upload (in the
    /// browser, by a reload of the page). Trying again cannot help; it waits to be
    /// discarded, and holds up what we send after it in the room until then.
    pub send_lost: bool,
    /// Our edit of it could not be sent: why, in a few words.
    pub edit_error: Option<String>,
    /// Our deletion of it could not be sent: why, in a few words.
    pub delete_error: Option<String>,
    /// Reactions of ours to it could not be sent (those are marked in `reactions`): why the first
    /// of them, in a few words.
    pub reaction_error: Option<String>,
    /// Our vote in this poll could not be sent: why, in a few words.
    pub vote_error: Option<String>,
    /// Changes of ours to it that wait in the room's send queue, from which nothing goes out now (see
    /// `prepare_messages`).
    pub waits: ChangesWaiting,
    /// A message of ours that waits there, too.
    pub held: bool,
    /// What failed and is tried again by itself: it still waits, though it has a reason above.
    pub tried_again: TriedAgain,
    /// A doubt about who really sent this (encrypted rooms only).
    pub shield: Option<Shield>,
    /// Mentions (`m.mentions`) carried by the message, used to preserve them on edit.
    pub mentions: Option<matrix_sdk::ruma::events::Mentions>,
    /// Who has read up to this message (and no further), as far as they tell.
    pub read_by: ReadBy,
    /// Why the message could not be decrypted (`kind` is `Undecryptable`). `None`
    /// for demo data.
    pub utd: Option<UtdWhy>,
    /// Who deleted it and why (`kind` is `Redacted`). `None` for demo data; `body`
    /// still says "Message deleted", for previews, replies, notifications and agents.
    pub deleted: Option<Deletion>,
    /// The line of the room's creation, where the room continues an older one (it was
    /// made by an upgrade): it links back there.
    pub continues: bool,
    /// Set for a file of ours on its way that the conversation does not have yet
    /// (`app::big_upload`): no event, only the app's stand-in for it at the end of the
    /// conversation.
    pub local: Option<LocalUpload>,
}

/// Hand-written: what it says, who sent it and which event it is stay out of logs.
impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("kind", &self.kind)
            .field("state", &self.state)
            .field("own", &self.own)
            .field("encrypted", &self.encrypted)
            .field("edited", &self.edited)
            .field("body_bytes", &self.body.len())
            .field("reply", &self.reply_to.is_some())
            .field("reactions", &self.reactions.len())
            .field("image", &self.image.is_some())
            .field("file", &self.file.is_some())
            .field("thread", &self.thread)
            .field("poll", &self.poll)
            .field("upload", &self.upload)
            .field("send_error", &self.send_error.is_some())
            .field("send_lost", &self.send_lost)
            .field("edit_error", &self.edit_error.is_some())
            .field("delete_error", &self.delete_error.is_some())
            .field("reaction_error", &self.reaction_error.is_some())
            .field("vote_error", &self.vote_error.is_some())
            .field("waits", &self.waits)
            .field("held", &self.held)
            .field("tried_again", &self.tried_again)
            .field("shield", &self.shield)
            .field("utd", &self.utd)
            .field("deleted", &self.deleted)
            .field("continues", &self.continues)
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// How the Matrix side addresses a message, for replies, edits, reactions and deletion.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum ItemRef {
    Event(String),
    /// A message of ours that the server has not confirmed yet.
    Transaction(String),
}

/// Hand-written: which event it is stays out of logs.
impl fmt::Debug for ItemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Event(_) => "ItemRef::Event",
            Self::Transaction(_) => "ItemRef::Transaction",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MsgKind {
    #[default]
    Text,
    /// A `/me` action, shown as "* alice waves".
    Emote,
    /// An `m.notice` (bridge/bot status or `/notice`), shown muted with a small mark.
    Notice,
    /// Joins, leaves, renames and the like: one muted line, no header.
    System,
    Redacted,
    Undecryptable,
    /// The "new messages below" line.
    ReadMarker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendState {
    #[default]
    Sent,
    Sending,
    Failed,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Reaction {
    pub key: String,
    pub count: u32,
    pub own: bool,
    /// Ours, and it could not be sent: it waits to be tried again or removed.
    pub failed: bool,
}

/// Hand-written: the key of a reaction can be any text.
impl fmt::Debug for Reaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Reaction(count: {}, own: {}, failed: {})",
            self.count, self.own, self.failed
        )
    }
}

/// What of a message that is on the server could not be sent (see
/// [`Message::failed_change`]): what Del discards, and what the status line names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedChange {
    Edit,
    Deletion,
    Reaction,
    /// In a poll.
    Vote,
    /// More than one of them.
    Several,
}

/// What stands in for a file of ours on its way (`app::big_upload`) until its message is
/// there: for a big or spilled one in the browser, for one that waits behind such a one, and for
/// any other that takes longer than a second to get into the send queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalUpload {
    /// The app's number for the upload (or deferred file stand-in when `waiting` or
    /// `reading` is set).
    pub id: u64,
    /// Its slices are being encrypted: not uploading yet.
    pub encrypting: bool,
    /// Deferred file waiting in pick order behind an earlier big upload (`"◌ waiting"`,
    /// cancellable with Del).
    pub waiting: bool,
    /// It is with the worker, which reads it once its turn has come and puts it into the send
    /// queue (`"◌ sending"`). Del takes it out.
    pub reading: bool,
    /// Its message may have been sent, or not: which is not known.
    pub unsure: bool,
}

pub const OWN_NAME: &str = "you";

impl Message {
    /// Returns the Matrix event ID if this message corresponds to a confirmed timeline event.
    pub fn event_id(&self) -> Option<&str> {
        match &self.item {
            Some(ItemRef::Event(id)) => Some(id.as_str()),
            _ => None,
        }
    }

    /// The sender's name as shown: with their user ID after it where someone else in
    /// the room goes by the same name.
    pub fn sender_name(&self) -> std::borrow::Cow<'_, str> {
        match &self.sender_id {
            Some(id) if self.sender_ambiguous => disambiguated(&self.sender, id).into(),
            _ => self.sender.as_str().into(),
        }
    }

    /// What tells the sender from anyone else (their colour comes from it): their user
    /// ID, or their name where that is not known.
    pub fn sender_key(&self) -> &str {
        self.sender_id.as_deref().unwrap_or(&self.sender)
    }

    /// Whether `other` is by the same person: the same user ID where both have one,
    /// else the same name.
    pub fn same_sender(&self, other: &Message) -> bool {
        match (&self.sender_id, &other.sender_id) {
            (Some(one), Some(two)) => one == two,
            _ => self.sender == other.sender,
        }
    }

    /// What a deleted message shows in place of its text: who deleted it and why, where
    /// that is known (see [`Deletion::line`]).
    pub fn deleted_line(&self) -> std::borrow::Cow<'_, str> {
        match &self.deleted {
            Some(deletion) => deletion.line().into(),
            None => self.body.as_str().into(),
        }
    }

    /// True for non-interactive status or divider rows (`System` or `ReadMarker`).
    pub fn is_system_or_marker(&self) -> bool {
        matches!(self.kind, MsgKind::System | MsgKind::ReadMarker)
    }

    /// What is shown after a message of ours that is on its way.
    pub fn sending_label(&self) -> String {
        if let Some(local) = self.local {
            if local.waiting {
                return "◌ waiting".to_owned();
            }
            if local.encrypting {
                return "◌ encrypting…".to_owned();
            }
        }
        match self.upload {
            Some((sent, total)) if total > 0 => {
                format!("◌ uploading {}%", sent.min(total) * 100 / total)
            }
            _ if self.file.is_some() || self.image.is_some() => "◌ uploading…".to_owned(),
            _ => "◌ sending".to_owned(),
        }
    }

    /// What of this message could not be sent, if anything: the message itself, or a
    /// change of ours to it (an edit, a deletion, a reaction, a vote).
    pub fn failed_any(&self) -> bool {
        self.state == SendState::Failed || self.failed_change().is_some()
    }

    /// What of this message could not be sent can be tried again: not a send whose
    /// file was lost ([`Self::send_lost`]), which can only be discarded.
    pub fn can_retry(&self) -> bool {
        self.failed_any() && !self.send_lost
    }

    /// Which change of ours to this message could not be sent, if any. The message
    /// may be someone else's: our reaction to it, or our deletion as a moderator.
    pub fn failed_change(&self) -> Option<FailedChange> {
        let reactions = self.reactions.iter().filter(|r| r.failed).count();
        let edit = usize::from(self.edit_error.is_some());
        let deletion = usize::from(self.delete_error.is_some());
        let vote = usize::from(self.vote_error.is_some());
        match (edit, deletion, reactions, vote) {
            (0, 0, 0, 0) => None,
            (1, 0, 0, 0) => Some(FailedChange::Edit),
            (0, 1, 0, 0) => Some(FailedChange::Deletion),
            (0, 0, 1, 0) => Some(FailedChange::Reaction),
            (0, 0, 0, 1) => Some(FailedChange::Vote),
            _ => Some(FailedChange::Several),
        }
    }

    /// What is shown after a message of ours that could not be sent.
    pub fn failed_label(&self) -> String {
        match &self.send_error {
            // (It says so by itself.)
            Some(reason) if self.local.is_some_and(|local| local.unsure) => format!("✕ {reason}"),
            Some(reason) => format!("✕ not sent: {reason}"),
            None => "✕ not sent".to_owned(),
        }
    }

    /// Whether the user can change this message: their own text, `/me` action, or an
    /// open unvoted poll, not a file, a picture, or something deleted.
    ///
    /// The key, the menu and the palette all ask this. How far the message is does not matter: while the
    /// server does not have it, the new text takes the place of the old one in the send queue. That is so
    /// as well after a try that failed. If the server had refused it, it is sent again with the new text.
    pub fn editable(&self) -> bool {
        if !self.own || !matches!(self.kind, MsgKind::Text | MsgKind::Emote | MsgKind::Notice) {
            return false;
        }
        match &self.poll {
            Some(poll) => poll.editable && !poll.ended,
            None => self.image.is_none() && self.file.is_none() && self.local.is_none(),
        }
    }

    /// Whether `file` is audio, voice, or video (played rather than opened as a document).
    pub fn is_playable(&self) -> bool {
        self.file.as_ref().is_some_and(|file| {
            matches!(
                file.kind,
                MediaKind::Audio | MediaKind::Voice | MediaKind::Video
            )
        })
    }

    /// Whether this is a voice or audio message that can be played in the app: one
    /// that was sent (and so is on the server) and not deleted.
    pub fn is_sound(&self) -> bool {
        self.state == SendState::Sent
            && self.kind != MsgKind::Redacted
            && self
                .file
                .as_ref()
                .is_some_and(|file| matches!(file.kind, MediaKind::Audio | MediaKind::Voice))
    }

    /// Whether this is a bridged silent looping video (`fi.mau.gif == true`).
    pub fn is_gif_loop(&self) -> bool {
        self.is_video() && self.file.as_ref().is_some_and(|file| file.gif_loop)
    }

    /// Whether this is a video message (not deleted).
    pub fn is_video(&self) -> bool {
        self.kind != MsgKind::Redacted
            && self
                .file
                .as_ref()
                .is_some_and(|file| file.kind == MediaKind::Video)
    }

    /// What saving this message would write to disk, if anything.
    pub fn attachment(&self) -> Option<Attachment> {
        if let Some(file) = &self.file {
            return Some(file.clone());
        }
        self.image.as_ref()?.attachment()
    }

    /// The code blocks of the message, in order (empty ones included: their index is
    /// what the display refers to). Only formatted messages have any: a plain body
    /// with backticks is shown as it was written.
    pub fn code_blocks(&self) -> Vec<crate::rich::CodeBlock> {
        const MARK: &[u8] = b"<pre";
        let Some(html) = self.html.as_deref() else {
            return Vec::new();
        };
        // Parsing is for messages that have one.
        if !html
            .as_bytes()
            .windows(MARK.len())
            .any(|window| window.eq_ignore_ascii_case(MARK))
        {
            return Vec::new();
        }
        crate::rich::from_html(html).code_blocks
    }

    pub fn has_code(&self) -> bool {
        self.code_blocks()
            .iter()
            .any(|block| !block.text.is_empty())
    }

    pub fn has_spoiler(&self) -> bool {
        const MARK: &[u8] = b"data-mx-spoiler";
        // Attribute names are case-insensitive, like in the parser.
        self.html.as_deref().is_some_and(|html| {
            html.as_bytes()
                .windows(MARK.len())
                .any(|window| window.eq_ignore_ascii_case(MARK))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Room, RoomKind, RoomPower};

    #[test]
    fn a_message_and_its_room_print_nothing_private() {
        let message = Message {
            id: "$event:example.org".into(),
            item: Some(ItemRef::Event("$event:example.org".into())),
            sender: "Alice".into(),
            sender_id: Some("@alice:example.org".into()),
            body: "the secret plan".into(),
            reply_to: Some(("Bob".into(), "earlier secret".into())),
            reactions: vec![Reaction {
                key: "secret".into(),
                count: 1,
                own: false,
                failed: false,
            }],
            thread: Some(ThreadSummary {
                replies: 2,
                latest: Some(("Bob".into(), "a secret reply".into())),
                ..ThreadSummary::default()
            }),
            ..Message::default()
        };
        let room = Room {
            id: "!room:example.org".into(),
            name: "Secret room".into(),
            kind: RoomKind::Room,
            unread: 0,
            bold: false,
            marked_unread: false,
            mention: false,
            mentions: 0,
            online: false,
            typing: Some("Bob".into()),
            messages: vec![message.clone()],
            draft: "a secret draft".into(),
            avatar: None,
            preview: Some("Alice: the secret plan".into()),
            server_count: 0,
            alias: Some("#secret:example.org".into()),
            direct: false,
            muted: false,
            encrypted: true,
            power: RoomPower::default(),
            pinned_ids: vec!["$event:example.org".into()],
            bridges: vec!["Signal".into()],
            call_participants: 0,
            lineage: crate::replaced::Lineage {
                tombstoned: true,
                successor: Some("!new-secret:example.org".into()),
                reason: Some("Secret move".into()),
                predecessor: Some("!old-secret:example.org".into()),
                predecessor_via: vec!["example.org".into()],
            },
        };
        for text in [format!("{message:?}"), format!("{room:?}")] {
            for private in ["example.org", "secret", "Secret", "Alice", "Bob", "Signal"] {
                assert!(!text.contains(private), "{private} in {text}");
            }
        }
    }
}
