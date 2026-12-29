//! The context menu: a small list of what can be done with a message, a room, a link
//! or the draft, opened by a right click or by key. This module decides what is on
//! offer and where the menu sits; `app::menu` opens it and runs the choice.
//!
//! Every entry ends in an `Action` or a flow that exists outside the menu too, so
//! the menu can never do something its key would not. What does not apply is left
//! out rather than greyed.

use ratatui::layout::Rect;

use crate::action::Action;
use crate::keymap::{Context, Keymap};
use crate::lists::Move;
use crate::manage::Click;
use crate::model::{FailedChange, ItemRef, Message, MsgKind, ReadBy, Room, RoomKind, SendState};
use crate::platform::Platform;
use crate::text::{sanitize_line, truncate, width};

/// What a menu is about. Held by identity, never by position: the thing is looked
/// up again when an entry is run, and the menu closes when it is gone.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    Message(MessageRef),
    /// A link inside a message.
    Link {
        message: MessageRef,
        url: String,
    },
    /// A room in the room list, by its id, and the section it was in when the menu
    /// was made (what the menu offers depends on it).
    Room {
        id: String,
        kind: RoomKind,
    },
    /// The draft of this room.
    Composer {
        room_id: String,
    },
    /// The space line of the room list, and the space it was narrowed to.
    Space {
        id: Option<String>,
    },
}

/// Outside tests: rooms, spaces and links stay out of logs.
#[cfg(not(test))]
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(message) => f.debug_tuple("Message").field(message).finish(),
            Self::Link { message, .. } => f.debug_tuple("Link").field(message).finish(),
            Self::Room { kind, .. } => f.debug_tuple("Room").field(kind).finish(),
            Self::Composer { .. } => f.write_str("Composer"),
            Self::Space { id } => write!(f, "Space(narrowed: {})", id.is_some()),
        }
    }
}

/// A message of the open room or thread.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub struct MessageRef {
    pub room_id: String,
    /// The thread it was shown in (its first message's event id), if any.
    pub thread: Option<String>,
    /// The message's stable id. Empty for demo data, which is found by `index`.
    pub id: String,
    pub index: usize,
    /// What the menu's entries were chosen for. A message that is sent, fails or
    /// is deleted keeps its id, but its menu is no longer the right one.
    pub state: SendState,
    pub kind: MsgKind,
    /// The server has it (it has an event id).
    pub on_server: bool,
    pub pinned: bool,
}

/// Outside tests: the ids of the room, the thread and the message stay out of logs.
#[cfg(not(test))]
impl std::fmt::Debug for MessageRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageRef")
            .field("thread", &self.thread.is_some())
            .field("index", &self.index)
            .field("state", &self.state)
            .field("kind", &self.kind)
            .field("on_server", &self.on_server)
            .field("pinned", &self.pinned)
            .finish_non_exhaustive()
    }
}

impl MessageRef {
    /// Whether `message` is still what the menu was made for.
    pub fn fits(&self, message: &Message) -> bool {
        self.state == message.state
            && self.kind == message.kind
            && self.on_server == matches!(message.item, Some(ItemRef::Event(_)))
            && self.pinned == message.pinned
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    /// Done exactly as its key would do it, on the menu's target.
    Do(Action),
    /// Copy a `matrix.to` link to the message.
    CopyPermalink,
    /// List who has read up to the message.
    ReadBy,
    OpenLink,
    CopyLink,
    /// Copy the code block at this index (among the message's non-empty ones).
    CopyCode(usize),
    OpenRoom,
    MarkRead,
    MarkUnread,
    /// The room's notification setting, in its room info.
    Notifications,
    ClearDraft,
    /// Read text from the browser clipboard (`OsRequest::ReadClipboard`) and paste into
    /// the composer (browser-only fallback when a platform shows no native Paste callout).
    Paste,
    /// Ignore the message's sender (`m.ignored_user_list`).
    IgnoreUser,
    /// Remove the message's sender from `m.ignored_user_list`.
    UnignoreUser,
    /// Report the message to the homeserver.
    Report,
    /// Ban the message's sender from the room.
    BanUser,
    /// Open the poll voting chooser for the targeted poll.
    VotePoll,
    /// End our own open poll (`m.poll.end`).
    EndPoll,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    /// The key that does the same, or a detail (the time in "Read by").
    pub hint: String,
    /// `None`: a line that only says something.
    pub run: Option<Run>,
    /// Asks before it runs: the first Enter or click turns the label into this prompt.
    pub confirm: Option<&'static str>,
}

/// Hand-written: a label can be a person's name (in "Read by"), a hint a time.
impl std::fmt::Debug for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Item")
            .field("run", &self.run)
            .field("confirm", &self.confirm.is_some())
            .finish_non_exhaustive()
    }
}

impl Item {
    pub(crate) fn new(label: &str, hint: &str, run: Run) -> Self {
        Self {
            label: label.to_owned(),
            hint: hint.to_owned(),
            run: Some(run),
            confirm: None,
        }
    }

    /// An entry that performs `action`, with the key bound to it in `context`.
    fn action(keys: &Keymap, label: &str, context: Context, action: Action) -> Self {
        Self::new(
            label,
            key_hint(keys, context, action, false),
            Run::Do(action),
        )
    }

    /// A line that only says something.
    fn only_says(label: String) -> Self {
        Self {
            label,
            hint: String::new(),
            run: None,
            confirm: None,
        }
    }

    fn asking(self) -> Self {
        self.asking_label("Again to delete")
    }

    fn asking_label(mut self, prompt: &'static str) -> Self {
        self.confirm = Some(prompt);
        self
    }
}

/// The key that performs `action` where the focus is in `context`, as the keymap in
/// effect spells it (presets and the user's own bindings included); empty when no
/// key does. With two keys for one action, `first` picks the one listed first.
pub fn key_hint(keys: &Keymap, context: Context, action: Action, first: bool) -> &str {
    let in_context = |wanted: Context| {
        if first {
            keys.label_in(wanted, action)
        } else {
            keys.last_label_in(wanted, action)
        }
    };
    in_context(context)
        .or_else(|| in_context(Context::Global))
        .unwrap_or("")
}

#[derive(Clone)]
pub struct Menu {
    pub target: Target,
    /// Shown in the top border; may be empty.
    pub title: String,
    pub items: Vec<Item>,
    pub selected: usize,
    /// The first entry shown where the screen is too low for all of them (as of the last
    /// draw). An entry that is in sight is chosen without moving it: one that asks to be
    /// chosen again stays under the finger.
    pub first: usize,
    pub anchor: Anchor,
    /// Optional floating Quick-React Pill shown directly above a message context menu
    /// (skin-tone-applied slots). `None` for non-message menus or unreactable messages.
    pub quick_react: Option<Vec<&'static emojis::Emoji>>,
    /// Set by `ui::menu::draw` when the above-menu Quick-React Pill actually fit on screen
    /// so `1`–`7` shortcuts only fire when the pill is visible.
    pub quick_react_shown: bool,
}

/// Hand-written: the title can be a room's or a person's name, and the entries of
/// "Read by" are people. Of the target only its kind is shown, as `Target` shows
/// everything in tests. Emoji slots stay out of logs (only count is shown).
impl std::fmt::Debug for Menu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let target = match &self.target {
            Target::Message(_) => "Message",
            Target::Link { .. } => "Link",
            Target::Room { .. } => "Room",
            Target::Composer { .. } => "Composer",
            Target::Space { .. } => "Space",
        };
        f.debug_struct("Menu")
            .field("target", &target)
            .field("items", &self.items)
            .field("selected", &self.selected)
            .field("first", &self.first)
            .field("anchor", &self.anchor)
            .field("quick_react_len", &self.quick_react.as_ref().map(Vec::len))
            .field("quick_react_shown", &self.quick_react_shown)
            .finish_non_exhaustive()
    }
}

/// What the menu hangs from: the pointer, or the rows of the thing it is about. The
/// menu goes below it where there is room, else above, and does not cover it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub column: u16,
    /// First and last row.
    pub top: u16,
    pub bottom: u16,
}

impl Anchor {
    /// One cell: the pointer.
    pub fn at(column: u16, row: u16) -> Self {
        Self {
            column,
            top: row,
            bottom: row,
        }
    }

    /// Something drawn in `rect`, with the menu `indent` columns in.
    pub fn below(rect: Rect, indent: u16) -> Self {
        Self {
            column: rect.x.saturating_add(indent),
            top: rect.y,
            bottom: rect.bottom().saturating_sub(1).max(rect.y),
        }
    }
}

impl Menu {
    /// `None` when there is nothing to offer.
    pub fn new(target: Target, title: &str, items: Vec<Item>, anchor: Anchor) -> Option<Self> {
        (!items.is_empty()).then(|| Self {
            target,
            title: sanitize_line(title),
            items,
            selected: 0,
            first: 0,
            anchor,
            quick_react: None,
            quick_react_shown: false,
        })
    }

    /// Outer width of a bordered Quick-React Pill holding `slot_count` emoji slots plus `| +`.
    pub fn quick_react_width(slot_count: usize) -> u16 {
        // Borders (2) + left pad (1) + 3 cols/slot + "│ " (2) + "+" (1) + right pad (1)
        (7 + slot_count.saturating_mul(3)).min(usize::from(u16::MAX)) as u16
    }

    /// Places a bordered 3-row Quick-React Pill on `screen`. When `menu_rect` is `Some`,
    /// the pill sits directly above the context menu only when at least 3 rows remain above
    /// it; otherwise it is omitted so the menu falls back to its `"React…"` entry.
    pub fn place_quick_react(
        screen: Rect,
        slot_count: usize,
        anchor: Anchor,
        menu_rect: Option<Rect>,
    ) -> Option<Rect> {
        const PILL_H: u16 = 3;
        if slot_count == 0 {
            return None;
        }
        let pill_w = Self::quick_react_width(slot_count);
        if screen.width < pill_w || screen.height < PILL_H {
            return None;
        }
        if let Some(menu) = menu_rect {
            if menu.y < screen.y.saturating_add(PILL_H) {
                return None;
            }
            let x = menu
                .x
                .clamp(screen.x, screen.right().saturating_sub(pill_w));
            return Some(Rect::new(x, menu.y - PILL_H, pill_w, PILL_H));
        }
        let last_row = screen.bottom() - 1;
        let column = anchor
            .column
            .clamp(screen.x, screen.right().saturating_sub(1));
        let bottom = anchor.bottom.clamp(screen.y, last_row);
        let top = anchor.top.clamp(screen.y, bottom);
        let x = column.min(screen.right().saturating_sub(pill_w));
        let y = if top >= screen.y.saturating_add(PILL_H) {
            top - PILL_H
        } else if bottom.saturating_add(PILL_H) <= last_row {
            bottom + 1
        } else {
            screen.y
        };
        Some(Rect::new(x, y, pill_w, PILL_H))
    }

    /// A key moves through the entries, round at the ends.
    pub fn go(&mut self, to: Move) {
        let len = self.items.len();
        self.select(to.round_from(self.selected, len, len));
    }

    /// Selects an entry.
    pub fn select(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected = index;
        }
    }

    /// What the entry at `index` does, if it asks before it does it.
    pub(crate) fn asks_first(&self, index: usize) -> Option<Run> {
        let item = self.items.get(index)?;
        item.run.filter(|_| item.confirm.is_some())
    }

    /// Selects the next entry that starts with `letter`. Nothing is run by a letter:
    /// one slip of a finger must not delete a message.
    pub fn jump(&mut self, letter: char) {
        let wanted: Vec<char> = letter.to_lowercase().collect();
        let count = self.items.len();
        let found = (1..=count)
            .map(|step| (self.selected + step) % count)
            .find(|at| {
                let first = self.items[*at].label.chars().next();
                first.is_some_and(|c| c.to_lowercase().collect::<Vec<_>>() == wanted)
            });
        if let Some(at) = found {
            self.select(at);
        }
    }

    pub fn run_at(&self, index: usize) -> Option<Run> {
        self.items.get(index)?.run
    }

    /// Where the menu is drawn on `screen`, and the first entry shown (it scrolls
    /// where the screen is too low for all of them, no further than the selected one
    /// needs). Next to its anchor: below it
    /// where there is room, else above, and pushed back inside at the edges.
    /// `None` on a screen too small for even one entry.
    pub fn place(&self, screen: Rect) -> Option<(Rect, usize)> {
        if screen.width < 8 || screen.height < 3 {
            return None;
        }
        // Border, one column of padding on either side, two between label and hint.
        let content = self
            .items
            .iter()
            .map(|item| {
                let label = match width(&item.hint) {
                    0 => width(&item.label),
                    hint => width(&item.label) + 2 + hint,
                };
                // The question takes the label's place and must fit as well.
                if let Some(prompt) = item.confirm {
                    label.max(width(prompt))
                } else {
                    label
                }
            })
            .max()
            .unwrap_or(0)
            .max(width(&self.title).min(30));
        let menu_width = (content + 4).min(screen.width as usize) as u16;
        let menu_height = (self.items.len() + 2).min(screen.height as usize) as u16;
        let last_row = screen.bottom() - 1;
        let column = self.anchor.column.clamp(screen.x, screen.right() - 1);
        let bottom = self.anchor.bottom.clamp(screen.y, last_row);
        let top = self.anchor.top.clamp(screen.y, bottom);
        let x = column.min(screen.right() - menu_width);
        let y = if bottom + menu_height <= last_row {
            bottom + 1
        } else if top >= screen.y + menu_height {
            top - menu_height
        } else {
            screen.bottom() - menu_height
        };
        let shown = (menu_height - 2) as usize;
        let selected = self.selected..self.selected + 1;
        let first = crate::scroll::to_show(self.first, selected, shown, self.items.len());
        Some((Rect::new(x, y, menu_width, menu_height), first))
    }
}

/// What the app knows around a message, as far as the menu depends on it.
#[derive(Debug, Clone, Copy, Default)]
pub struct MessageFacts {
    /// There is an account (not the demo).
    pub connected: bool,
    /// The message is shown in a thread.
    pub in_thread: bool,
    /// A link to the message can be made.
    pub permalink: bool,
    /// The user wants to see who has read what (the `read_markers` setting).
    pub read_markers: bool,
    /// Whether the message's sender is currently in `m.ignored_user_list`.
    pub sender_ignored: bool,
    /// Whether the current user can redact other users' messages in this room.
    pub can_redact_other: bool,
    /// Whether the current user can pin/unpin events in this room.
    pub can_pin: bool,
    /// Whether the current user can ban the message's sender.
    pub can_ban_sender: bool,
    /// Whether the room's permissions have not arrived yet: what needs one is left out.
    pub permissions_pending: bool,
    /// Whether the message plays in here, or plays now (see `AudioCaps`).
    pub audio: crate::palette::AudioCaps,
    /// What transcribing and translating would do with the message (see `NoteCaps`).
    pub notes: crate::palette::NoteCaps,
    /// The message can be saved for later (it has an address of its own).
    pub can_keep: bool,
    /// The message's picture moves, and the open key plays it before it opens the viewer.
    pub picture_plays: bool,
    /// The message could not be decrypted, and the recovery key may help.
    pub wants_recovery_key: bool,
    /// The app runs in a browser: it has no system player to hand a sound to (opening
    /// a file downloads it, as "Download original" does).
    pub browser: bool,
}

/// Whether `message` currently accepts reactions (shared by the context menu entry,
/// above-menu Quick-React Pill, and standalone `Action::React`).
pub fn can_react(message: &Message, connected: bool) -> bool {
    if message.local.is_some() {
        return false;
    }
    let on_server = matches!(message.item, Some(ItemRef::Event(_)));
    let addressable = on_server || !connected;
    let sent = message.state == SendState::Sent;
    let readable = matches!(
        message.kind,
        MsgKind::Text | MsgKind::Emote | MsgKind::Notice
    );
    sent && addressable && readable
}

/// The entries for a message. Empty for lines that are not messages.
pub fn message_items(message: &Message, facts: MessageFacts, keys: &Keymap) -> Vec<Item> {
    use Context::Timeline;
    if matches!(message.kind, MsgKind::System | MsgKind::ReadMarker) {
        return Vec::new();
    }
    // A big file of ours on its way (`app::big_upload`): no message yet, only what can
    // be done with the upload.
    if message.local.is_some() {
        return match message.state {
            SendState::Failed => {
                let mut items = Vec::new();
                if facts.connected {
                    items.push(Item::action(
                        keys,
                        "Try sending again",
                        Timeline,
                        Action::Reply,
                    ));
                }
                items.push(Item::action(keys, "Discard", Timeline, Action::Delete));
                items
            }
            SendState::Sending | SendState::Sent => {
                vec![Item::action(
                    keys,
                    "Cancel upload",
                    Timeline,
                    Action::Delete,
                )]
            }
        };
    }
    let on_server = matches!(message.item, Some(ItemRef::Event(_)));
    // The demo's messages have no address and need none.
    let addressable = on_server || !facts.connected;
    let sent = message.state == SendState::Sent;
    let deleted = message.kind == MsgKind::Redacted;
    let readable = matches!(
        message.kind,
        MsgKind::Text | MsgKind::Emote | MsgKind::Notice
    );
    let mut items = Vec::new();

    // A change of ours to a message on the server that could not be sent.
    let failed_change = message.failed_change().filter(|_| sent);
    // Not a send whose file was lost: only Discard helps there.
    if facts.connected && message.can_retry() {
        // The reply key retries what was not sent.
        items.push(Item::action(
            keys,
            "Try sending again",
            Timeline,
            Action::Reply,
        ));
    }
    // The reply key tries again while a change failed.
    if sent && addressable && !deleted && failed_change.is_none() {
        items.push(Item::action(keys, "Reply", Timeline, Action::Reply));
    }
    if sent && addressable && !facts.in_thread && (message.thread.is_some() || !deleted) {
        let label = if message.thread.is_some() {
            "Open thread"
        } else {
            "Reply in thread"
        };
        items.push(Item::action(keys, label, Timeline, Action::OpenThread));
    }
    if message.reply_event.is_some() {
        items.push(Item::action(
            keys,
            "Go to replied message",
            Timeline,
            Action::JumpToReply,
        ));
    }
    if can_react(message, facts.connected) {
        items.push(Item::action(keys, "React…", Timeline, Action::React));
    }
    if sent && addressable && readable && message.editable() {
        items.push(Item::action(keys, "Edit", Timeline, Action::Edit));
    }
    if let Some(poll) = &message.poll
        && !poll.ended
        && !deleted
    {
        if sent && on_server {
            items.push(Item::new("Vote in poll…", "", Run::VotePoll));
        }
        if message.own && sent && on_server {
            items.push(Item::new("End poll", "", Run::EndPoll).asking_label("Again to end poll"));
        }
    }
    if !deleted && !message.body.is_empty() {
        items.push(Item::action(keys, "Copy text", Timeline, Action::Copy));
    }
    if !deleted && message.has_code() {
        items.push(Item::action(
            keys,
            "Copy code block",
            Timeline,
            Action::CopyCode,
        ));
    }
    if facts.permalink && on_server {
        items.push(Item::new("Copy link to message", "", Run::CopyPermalink));
    }
    // One entry for what the open key does with this message: the picture first,
    // then the file, then the first link.
    let has_link = || {
        !crate::rich::Rich::of(message.html.as_deref(), &message.body)
            .links
            .is_empty()
    };
    // Voice and audio play in here where they can; the system's player stays the other
    // way to them.
    let in_app = !deleted && (facts.audio.can_play || facts.audio.selected);
    if in_app {
        let label = if facts.audio.selected {
            "Stop audio"
        } else {
            "Play audio"
        };
        items.push(Item::action(keys, label, Timeline, Action::PlayAudio));
        if let Some(why) = facts.audio.speed_refused {
            items.push(Item::only_says(format!("Playback speed ({why})")));
        } else {
            let label = format!("Playback speed ({})", facts.audio.speed.label());
            items.push(Item::action(keys, &label, Timeline, Action::PlaybackSpeed));
        }
    }
    // Text under the message, for the user only: offered where it is set up and the
    // message is one for it.
    for (offer, kind, action) in [
        (
            facts.notes.transcribe,
            crate::notes::NoteKind::Transcript,
            Action::Transcribe,
        ),
        (
            facts.notes.translate,
            crate::notes::NoteKind::Translation,
            Action::Translate,
        ),
    ] {
        let label = match (offer, kind) {
            (crate::palette::NoteOffer::Run, crate::notes::NoteKind::Transcript) => "Transcribe",
            (crate::palette::NoteOffer::Run, crate::notes::NoteKind::Translation) => "Translate",
            _ => offer.title(kind),
        };
        if offer.possible() {
            items.push(Item::action(keys, label, Timeline, action));
        }
    }
    if facts.notes.transcribe_again {
        let again = Action::TranscribeAgain;
        items.push(Item::action(keys, "Transcribe again", Timeline, again));
    }
    if facts.notes.translate_again {
        let again = Action::TranslateAgain;
        items.push(Item::action(keys, "Translate again", Timeline, again));
    }
    if !deleted {
        let open = if let Some(file) = &message.file {
            let label = match file.kind {
                // The browser's only other way to a sound is "Download original".
                crate::model::MediaKind::Audio | crate::model::MediaKind::Voice
                    if in_app && facts.browser =>
                {
                    None
                }
                crate::model::MediaKind::Audio | crate::model::MediaKind::Voice if in_app => {
                    Some("Play in system player")
                }
                crate::model::MediaKind::Audio | crate::model::MediaKind::Voice => {
                    Some("Play audio")
                }
                crate::model::MediaKind::Video => Some("Play video"),
                crate::model::MediaKind::File | crate::model::MediaKind::Picture => {
                    Some("Open file")
                }
            };
            label.map(|label| (label, false))
        } else if message.image.is_some() {
            let label = if facts.picture_plays {
                "Play picture"
            } else {
                "View picture"
            };
            Some((label, true))
        } else if has_link() {
            Some(("Open link", false))
        } else {
            None
        };
        if let Some((label, first)) = open {
            let hint = key_hint(keys, Timeline, Action::Open, first);
            items.push(Item::new(label, hint, Run::Do(Action::Open)));
        }
        // A picture is viewed in here; the system's viewer shows it at full quality.
        if message.file.is_none() && message.image.is_some() {
            let hint = key_hint(keys, Timeline, Action::OpenExternal, true);
            items.push(Item::new(
                "Open in system viewer",
                hint,
                Run::Do(Action::OpenExternal),
            ));
        }
    }
    if !deleted && message.attachment().is_some() {
        items.push(Item::action(
            keys,
            "Download original",
            Timeline,
            Action::Save,
        ));
    }
    if facts.read_markers && !message.read_by.is_empty() {
        items.push(Item::new("Read by…", "", Run::ReadBy));
    }
    let undecryptable = message.kind == MsgKind::Undecryptable;
    if undecryptable && facts.connected && on_server && message.utd.is_some() {
        items.push(Item::action(
            keys,
            "Try decrypting again",
            Timeline,
            Action::RetryDecryption,
        ));
        if facts.wants_recovery_key {
            items.push(Item::new(
                "Enter recovery key…",
                "",
                Run::Do(Action::Devices(crate::devices::Click::RecoveryKey)),
            ));
        }
    }
    if sent && addressable && !deleted && !undecryptable {
        items.push(Item::action(
            keys,
            "Forward…",
            Timeline,
            Action::ForwardMessage,
        ));
    }
    if facts.can_pin && sent && addressable && (message.pinned || (!deleted && !undecryptable)) {
        let label = if message.pinned { "Unpin" } else { "Pin" };
        items.push(Item::action(keys, label, Timeline, Action::PinMessage));
    }
    if facts.can_keep {
        let label = if message.saved {
            "Remove from saved"
        } else {
            "Save for later"
        };
        items.push(Item::action(keys, label, Timeline, Action::SaveForLater));
        items.push(Item::action(keys, "Remind me…", Timeline, Action::RemindMe));
    }
    if message.sender_id.is_some() {
        items.push(Item::action(keys, "User info", Timeline, Action::UserInfo));
    }
    items.push(Item::action(
        keys,
        "Message details",
        Timeline,
        Action::MessageDetails,
    ));
    if let Some(change) = failed_change {
        // Del throws away what did not go out; a deletion would wait behind it anyway.
        let label = match change {
            FailedChange::Edit => "Discard edit",
            FailedChange::Deletion => "Keep the message",
            FailedChange::Reaction => "Remove the reaction",
            FailedChange::Several => "Discard what was not sent",
        };
        items.push(Item::action(keys, label, Timeline, Action::Delete));
    } else if message.own && !sent {
        // Deleting what has not been sent takes it out of the queue.
        items.push(Item::action(keys, "Discard", Timeline, Action::Delete));
    } else if message.own && addressable && !deleted {
        // A click lands on the wrong row more easily than a finger on Del.
        items.push(Item::action(keys, "Delete", Timeline, Action::Delete).asking());
        items.push(Item::action(
            keys,
            "Delete with a reason…",
            Timeline,
            Action::DeleteWithReason,
        ));
    } else if !message.own && facts.can_redact_other && sent && addressable && !deleted {
        items.push(Item::action(keys, "Delete…", Timeline, Action::Delete));
    }
    if facts.connected && !message.own {
        if message.sender_id.is_some() {
            let item = if facts.sender_ignored {
                Item::new("Stop ignoring", "", Run::UnignoreUser)
                    .asking_label("Again to stop ignoring")
            } else {
                Item::new("Ignore user", "", Run::IgnoreUser).asking_label("Again to ignore")
            };
            items.push(item);
        }
        if on_server && sent {
            items.push(Item::new("Report…", "", Run::Report));
        }
        if on_server && facts.can_ban_sender && message.sender_id.is_some() {
            items.push(Item::new("Ban user…", "", Run::BanUser));
        }
    }
    // (In the menu of our own message that cannot be decrypted only "Unpin" waits for them.)
    let by_permission = !message.own || !undecryptable || message.pinned;
    let not_yet = facts.permissions_pending && by_permission;
    if facts.connected && not_yet && sent && addressable && !deleted {
        items.push(Item::only_says("Permissions not here yet".to_owned()));
    }
    items
}

/// Who has read up to a message: one line each, with the time where it is known.
pub fn read_by_items(read_by: &ReadBy) -> Vec<Item> {
    let mut items: Vec<Item> = read_by
        .readers
        .iter()
        .map(|reader| Item {
            label: crate::model::fit_name(&sanitize_line(&reader.shown_name()), 30),
            hint: sanitize_line(&reader.time),
            run: None,
            confirm: None,
        })
        .collect();
    let more = (read_by.total as usize).saturating_sub(items.len());
    if more > 0 {
        items.push(Item::only_says(format!("and {more} more")));
    }
    items
}

/// One entry per non-empty code block: its language tag and first line, with the
/// number of lines as the hint. Each runs `Run::CopyCode` with the block's index.
pub fn code_items(blocks: &[crate::rich::CodeBlock]) -> Vec<Item> {
    blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| !block.text.is_empty())
        .map(|(at, block)| {
            let first = block.text.lines().find(|l| !l.trim().is_empty());
            let first = sanitize_line(first.unwrap_or("").trim());
            let label = match &block.lang {
                Some(lang) => format!("{lang}: {first}"),
                None => first,
            };
            let lines = block.text.lines().count().max(1);
            let hint = if lines == 1 {
                "1 line".to_owned()
            } else {
                format!("{lines} lines")
            };
            Item::new(&truncate(&label, 40), &hint, Run::CopyCode(at))
        })
        .collect()
}

/// The entries for a link in a message.
pub fn link_items() -> Vec<Item> {
    vec![
        Item::new("Open link", "", Run::OpenLink),
        Item::new("Copy link", "", Run::CopyLink),
    ]
}

/// What a room's menu offers about spaces.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomSpaces {
    /// Some space of ours could take the room.
    pub can_add: bool,
    /// The space the room list is narrowed to, by name, if the room is directly in it
    /// and we may take rooms out of it.
    pub remove_from: Option<String>,
    /// Not about spaces: a summary command is set, so catching up can be offered.
    pub catch_up: bool,
}

/// The entries for a room in the room list.
pub fn room_items(room: &Room, spaces: &RoomSpaces, keys: &Keymap) -> Vec<Item> {
    use Context::Sidebar;
    let mut items = vec![
        Item::new(
            "Open",
            key_hint(keys, Sidebar, Action::SidebarOpen, true),
            Run::OpenRoom,
        ),
        Item::action(keys, "Room info", Sidebar, Action::RoomInfo),
    ];
    if room.kind == RoomKind::Invite {
        items.push(Item::action(
            keys,
            "Decline invitation…",
            Sidebar,
            Action::LeaveRoom,
        ));
        return items;
    }
    if room.kind == RoomKind::Knock {
        items.push(Item::action(
            keys,
            "Withdraw request…",
            Sidebar,
            Action::LeaveRoom,
        ));
        return items;
    }
    // Right after the room info, as in it: not for invitations or requests to join.
    items.push(Item::action(
        keys,
        "Media and files",
        Sidebar,
        Action::OpenGallery,
    ));
    items.push(Item::action(keys, "Threads", Sidebar, Action::OpenThreads));
    items.push(Item::action(
        keys,
        "Archive as Markdown…",
        Sidebar,
        Action::ArchiveRoom,
    ));
    if spaces.catch_up && room.shows_unread() {
        items.push(Item::action(
            keys,
            "Catch up (summary)",
            Sidebar,
            Action::CatchUp,
        ));
    }
    if room.shows_unread() {
        items.push(Item::new("Mark as read", "", Run::MarkRead));
    } else {
        items.push(Item::new("Mark as unread", "", Run::MarkUnread));
    }
    let favourite = if room.kind == RoomKind::Favourite {
        "Remove from favourites"
    } else {
        "Add to favourites"
    };
    items.push(Item::new(
        favourite,
        "",
        Run::Do(Action::Manage(Click::Favourite)),
    ));
    let low_priority = if room.kind == RoomKind::LowPriority {
        "Remove from low priority"
    } else {
        "Move to low priority"
    };
    items.push(Item::new(
        low_priority,
        "",
        Run::Do(Action::Manage(Click::LowPriority)),
    ));
    if spaces.can_add {
        items.push(Item::new(
            "Add to a space…",
            "",
            Run::Do(Action::Manage(Click::AddToSpace)),
        ));
    }
    if let Some(space) = &spaces.remove_from {
        // Asked in the room info, as leaving is.
        items.push(Item::new(
            &format!("Remove from {}…", truncate(space, 24)),
            "",
            Run::Do(Action::Manage(Click::RemoveFromSpace)),
        ));
    }
    items.push(Item::new("Notification mode…", "", Run::Notifications));
    items.push(Item::action(keys, "Leave…", Sidebar, Action::LeaveRoom));
    items
}

/// The entries for the space line of the room list: about the space the list is
/// narrowed to (`selected`: whether we may change its rooms), and making one.
pub fn space_items(selected: Option<bool>, keys: &Keymap) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(can_edit) = selected {
        items.push(Item::action(
            keys,
            "Space info",
            Context::Sidebar,
            Action::SpaceInfo,
        ));
        if can_edit {
            items.push(Item::new(
                "Add a room…",
                "",
                Run::Do(Action::Manage(Click::AddRoomToSpace)),
            ));
        }
    }
    items.push(Item::new(
        "Create a space…",
        "",
        Run::Do(Action::Manage(Click::Stage(
            crate::manage::Stage::CreateSpace,
        ))),
    ));
    items
}

/// State of any waiting recorded voice message in the open composer, for [`composer_items`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ComposerVoiceNote {
    #[default]
    None,
    Waiting,
    Playing,
}

/// The entries for the composer. Pasting is the terminal's business.
/// `can_record`: a voice message can be recorded on this machine (and a file could
/// be attached). `recording`: a recording runs now (always offered to stop it).
pub fn composer_items(
    can_attach: bool,
    can_record: bool,
    recording: bool,
    voice_note: ComposerVoiceNote,
    has_draft: bool,
    keys: &Keymap,
) -> Vec<Item> {
    use Context::Composer;
    let mut items = Vec::new();
    if can_attach {
        items.push(Item::action(keys, "Attach file…", Composer, Action::Attach));
    }
    if recording {
        items.push(Item::action(
            keys,
            "Stop recording",
            Composer,
            Action::RecordVoice,
        ));
    } else if can_attach && can_record {
        items.push(Item::action(
            keys,
            "Record voice message",
            Composer,
            Action::RecordVoice,
        ));
    }
    match voice_note {
        ComposerVoiceNote::Playing => items.push(Item::action(
            keys,
            "Stop waiting voice message",
            Composer,
            Action::PlayVoiceNote,
        )),
        ComposerVoiceNote::Waiting => items.push(Item::action(
            keys,
            "Listen to waiting voice message",
            Composer,
            Action::PlayVoiceNote,
        )),
        ComposerVoiceNote::None => {}
    }
    items.push(Item::action(keys, "Emoji…", Composer, Action::OpenEmoji));
    items.push(Item::action(keys, "Line break", Composer, Action::Newline));
    if has_draft {
        items.push(Item::new("Clear draft", "", Run::ClearDraft));
    }
    items
}

/// Drops entries whose action is hidden on `platform`.
#[cfg(test)]
pub fn filter_for_platform(items: &mut Vec<Item>, platform: Platform) {
    filter_for_platform_with_voice(items, platform, false);
}

/// Drops entries whose action is hidden on `platform`, exposing voice-recording items on
/// [`Platform::Browser`] only when `browser_voice` is enabled.
pub fn filter_for_platform_with_voice(
    items: &mut Vec<Item>,
    platform: Platform,
    browser_voice: bool,
) {
    items.retain(|item| match item.run {
        Some(Run::Do(action)) => action.available_with_voice(platform, browser_voice),
        Some(Run::Paste) => platform.is_browser(),
        None
        | Some(
            Run::CopyPermalink
            | Run::ReadBy
            | Run::OpenLink
            | Run::CopyLink
            | Run::CopyCode(_)
            | Run::OpenRoom
            | Run::MarkRead
            | Run::MarkUnread
            | Run::Notifications
            | Run::ClearDraft
            | Run::IgnoreUser
            | Run::UnignoreUser
            | Run::Report
            | Run::BanUser
            | Run::VotePoll
            | Run::EndPoll,
        ) => true,
    });
}

/// A `matrix.to` link to an event, routed through our own server (which is in the
/// room, since we are). `None` for ids that are not real ones (the demo's).
pub fn permalink(room_id: &str, event_id: &str, own_user: Option<&str>) -> Option<String> {
    use matrix_sdk::ruma::{EventId, RoomId, UserId};
    let room = RoomId::parse(room_id).ok()?;
    let event = EventId::parse(event_id).ok()?;
    let via = own_user
        .and_then(|user| UserId::parse(user).ok())
        .map(|user| user.server_name().to_owned());
    Some(room.matrix_to_event_uri_via(event, via).to_string())
}

#[cfg(test)]
mod tests;
