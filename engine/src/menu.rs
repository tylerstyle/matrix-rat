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
    /// Whether the entry that was chosen once and asks to be chosen again.
    pub armed: Option<usize>,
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
            .field("armed", &self.armed)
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
            armed: None,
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

    /// Selects an entry. Moving away from an armed one takes its question back.
    pub fn select(&mut self, index: usize) {
        if index < self.items.len() && index != self.selected {
            self.selected = index;
            self.armed = None;
        }
    }

    /// What the entry at `index` shows: its label, or the question once armed.
    pub fn label(&self, index: usize) -> &str {
        match self.items.get(index) {
            Some(item) if self.armed == Some(index) => item.confirm.unwrap_or(&item.label),
            Some(item) => &item.label,
            None => "",
        }
    }

    /// Choosing the entry at `index`: true if it may run now. An entry that asks
    /// first is armed by the first choice and runs on the second.
    pub fn confirmed(&mut self, index: usize) -> bool {
        let asks = self
            .items
            .get(index)
            .is_some_and(|item| item.confirm.is_some());
        if asks && self.armed != Some(index) {
            self.selected = index;
            self.armed = Some(index);
            return false;
        }
        true
    }

    /// Moves the selection, going round at the ends.
    pub fn step(&mut self, delta: isize) {
        let count = self.items.len() as isize;
        if count > 0 {
            self.select((self.selected as isize + delta).rem_euclid(count) as usize);
        }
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
    if let Some(local) = message.local {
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
            SendState::Sending | SendState::Sent if local.reading => Vec::new(),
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
            items.push(Item {
                label: format!("Playback speed ({why})"),
                hint: String::new(),
                run: None,
                confirm: None,
            });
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
        items.push(Item {
            label: format!("and {more} more"),
            hint: String::new(),
            run: None,
            confirm: None,
        });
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
mod tests {
    use super::*;
    use crate::model::{Attachment, ImageInfo, ImageSource, Reader, ThreadSummary};

    fn keys() -> Keymap {
        Keymap::from_preset(crate::keymap::Preset::Default)
    }

    fn room_target() -> Target {
        Target::Room {
            id: "r".into(),
            kind: RoomKind::Room,
        }
    }

    fn labels(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    fn text(own: bool) -> Message {
        Message {
            id: "m1".into(),
            item: Some(ItemRef::Event("$event".into())),
            sender: if own { "you" } else { "bob" }.into(),
            body: "hello".into(),
            own,
            ..Message::default()
        }
    }

    const CONNECTED: MessageFacts = MessageFacts {
        connected: true,
        in_thread: false,
        permalink: true,
        read_markers: true,
        sender_ignored: false,
        can_redact_other: false,
        can_pin: false,
        can_ban_sender: false,
        audio: crate::palette::AudioCaps::NONE,
        notes: crate::palette::NoteCaps {
            transcribe: crate::palette::NoteOffer::NotThis,
            translate: crate::palette::NoteOffer::NotThis,
            transcribe_again: false,
            translate_again: false,
        },
        can_keep: false,
        picture_plays: false,
        wants_recovery_key: false,
        browser: false,
    };

    #[test]
    fn a_menu_and_its_entries_keep_names_rooms_links_and_code_out_of_debug() {
        let message = MessageRef {
            room_id: "!secret-room:example.org".into(),
            thread: Some("$secret-root:example.org".into()),
            id: "$secret-event:example.org".into(),
            index: 3,
            state: SendState::Sent,
            kind: MsgKind::Text,
            on_server: true,
            pinned: false,
        };
        let read_by = ReadBy {
            readers: vec![Reader {
                name: "Alice Secret".into(),
                time: "14:05".into(),
                ..Default::default()
            }],
            total: 1,
        };
        let code = [crate::rich::CodeBlock {
            lang: Some("secretlang".into()),
            text: "let secret = 1;".into(),
        }];
        let menus = [
            Menu::new(
                Target::Message(message.clone()),
                "Read by",
                read_by_items(&read_by),
                Anchor::at(0, 0),
            ),
            Menu::new(
                Target::Link {
                    message,
                    url: "https://secret.example.org/plans".into(),
                },
                "https://secret.example.org/plans",
                link_items(),
                Anchor::at(0, 0),
            ),
            Menu::new(
                Target::Room {
                    id: "!secret-room:example.org".into(),
                    kind: RoomKind::Favourite,
                },
                "Secret Room",
                code_items(&code),
                Anchor::at(0, 0),
            ),
            Menu::new(
                Target::Composer {
                    room_id: "!secret-room:example.org".into(),
                },
                "",
                composer_items(true, false, false, ComposerVoiceNote::None, true, &keys()),
                Anchor::at(0, 0),
            ),
            Menu::new(
                Target::Space {
                    id: Some("!secret-space:example.org".into()),
                },
                "Secret Space",
                space_items(Some(true), &keys()),
                Anchor::at(0, 0),
            ),
        ];
        for menu in menus {
            let menu = menu.unwrap();
            let shown = format!("{menu:?} {:?}", menu.items);
            for private in ["secret", "Secret", "Alice", "14:05"] {
                assert!(!shown.contains(private), "{private} in {shown}");
            }
        }
    }

    fn file() -> Attachment {
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::mxc_uri;
        Attachment {
            key: "mxc://example.org/f".into(),
            name: "notes.pdf".into(),
            size: None,
            kind: crate::model::MediaKind::File,
            source: Box::new(MediaSource::Plain(
                mxc_uri!("mxc://example.org/f").to_owned(),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        }
    }

    #[test]
    fn a_message_of_someone_else() {
        let items = message_items(&text(false), CONNECTED, &keys());
        assert_eq!(
            labels(&items),
            [
                "Reply",
                "Reply in thread",
                "React…",
                "Copy text",
                "Copy link to message",
                "Forward…",
                "Message details",
                "Report…",
            ]
        );
        // Nothing to edit or delete there, and nothing is listed as unavailable.
        assert!(items.iter().all(|item| item.run.is_some()));
    }

    #[test]
    fn a_message_of_ours() {
        let items = message_items(&text(true), CONNECTED, &keys());
        assert_eq!(
            labels(&items),
            [
                "Reply",
                "Reply in thread",
                "React…",
                "Edit",
                "Copy text",
                "Copy link to message",
                "Forward…",
                "Message details",
                "Delete",
                "Delete with a reason…"
            ]
        );
        assert_eq!(items[3].run, Some(Run::Do(Action::Edit)));
        assert_eq!(items[8].run, Some(Run::Do(Action::Delete)));
        // Del deletes at once; this one asks for the reason, so it asks nothing first.
        assert_eq!(items[9].run, Some(Run::Do(Action::DeleteWithReason)));
        assert!(items[9].confirm.is_none());
    }

    /// Deleting with a reason is offered where Delete is: on our own messages that are
    /// on the server and not deleted yet. Someone else's message is deleted with a
    /// reason by "Delete…" already.
    #[test]
    fn delete_with_a_reason_only_on_our_own_sent_messages() {
        let with_reason = |message: &Message, facts: MessageFacts| {
            labels(&message_items(message, facts, &keys())).contains(&"Delete with a reason…")
        };
        let moderator = MessageFacts {
            can_redact_other: true,
            ..CONNECTED
        };
        assert!(with_reason(&text(true), CONNECTED));
        assert!(!with_reason(&text(false), moderator));
        assert!(labels(&message_items(&text(false), moderator, &keys())).contains(&"Delete…"));
        let mut deleted = text(true);
        deleted.kind = MsgKind::Redacted;
        assert!(!with_reason(&deleted, moderator));
        for state in [SendState::Sending, SendState::Failed] {
            let mut unsent = text(true);
            unsent.state = state;
            unsent.item = Some(ItemRef::Transaction("t".into()));
            assert!(!with_reason(&unsent, CONNECTED));
        }
        // Sent, but the server has not said so yet: not addressable.
        let mut echo = text(true);
        echo.item = Some(ItemRef::Transaction("t".into()));
        assert!(!with_reason(&echo, CONNECTED));
    }

    #[test]
    fn key_hints_come_from_the_keymap() {
        let items = message_items(&text(true), CONNECTED, &keys());
        for item in &items {
            let Some(Run::Do(action)) = item.run else {
                assert_eq!(item.hint, "", "{}", item.label);
                continue;
            };
            let keys = keys();
            if item.hint.is_empty() {
                assert!(
                    !keys.bindings().iter().any(|binding| {
                        binding.action == action
                            && matches!(binding.context, Context::Timeline | Context::Global)
                    }),
                    "{} has a binding in Timeline/Global but no hint",
                    item.label
                );
                continue;
            }
            let bound = keys.bindings().iter().any(|binding| {
                binding.action == action
                    && binding.label == item.hint
                    && matches!(binding.context, Context::Timeline | Context::Global)
            });
            assert!(bound, "{}: {:?}", item.label, item.hint);
        }
        let keys = keys();
        // The context's own key wins over a global one, and a missing one is no hint.
        assert_eq!(
            key_hint(&keys, Context::Timeline, Action::Reply, false),
            "Enter"
        );
        assert_eq!(key_hint(&keys, Context::Composer, Action::Reply, false), "");
        assert_eq!(
            key_hint(&keys, Context::Timeline, Action::RoomInfo, false),
            "F4"
        );
        // Two keys open things: the first is the one for pictures.
        let first = key_hint(&keys, Context::Timeline, Action::Open, true);
        let last = key_hint(&keys, Context::Timeline, Action::Open, false);
        assert_ne!(first, last);
        assert!(!first.is_empty() && !last.is_empty());

        // The keys in effect, not the built-in ones: rebound, and unbound.
        let mut keys = keys;
        let (code, mods) = crate::keymap::parse_key(Context::Timeline, "x").unwrap();
        keys.apply_rebind(Context::Timeline, Action::Edit, code, mods);
        keys.unbind_action(Context::Timeline, Action::Copy).unwrap();
        let items = message_items(&text(true), CONNECTED, &keys);
        let hint = |label: &str| {
            let item = items.iter().find(|item| item.label == label).unwrap();
            item.hint.clone()
        };
        assert_eq!(hint("Edit"), "x");
        assert_eq!(hint("Copy text"), "");
        assert_eq!(hint("Reply"), "Enter");
        // The vim keys are added to the usual ones, and `m` stays the menu's.
        let vim = Keymap::from_preset(crate::keymap::Preset::Vim);
        assert_eq!(
            key_hint(&vim, Context::Timeline, Action::ContextMenu, true),
            "m"
        );
        assert_eq!(
            key_hint(&vim, Context::Composer, Action::ContextMenu, true),
            "Menu"
        );
    }

    #[test]
    fn threads_links_pictures_and_files() {
        let mut message = text(false);
        message.thread = Some(ThreadSummary::default());
        message.body = "see https://example.org".into();
        let items = message_items(&message, CONNECTED, &keys());
        assert!(labels(&items).contains(&"Open thread"));
        assert!(!labels(&items).contains(&"Reply in thread"));
        assert!(labels(&items).contains(&"Open link"));
        assert!(!labels(&items).contains(&"Download original"));

        // Inside a thread there is no thread to open.
        let in_thread = MessageFacts {
            in_thread: true,
            ..CONNECTED
        };
        let items = message_items(&message, in_thread, &keys());
        assert!(!labels(&items).iter().any(|label| label.contains("thread")));

        let mut picture = text(true);
        picture.image = Some(ImageInfo {
            key: "demo".into(),
            source: ImageSource::Demo,
            name: "cat.png".into(),
            caption: None,
            dimensions: None,
            size: None,
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        });
        let items = message_items(&picture, CONNECTED, &keys());
        assert!(labels(&items).contains(&"View picture"));
        assert!(labels(&items).contains(&"Open in system viewer"));
        // The open key does one thing first with a picture that moves: so does this.
        let plays = MessageFacts {
            picture_plays: true,
            ..CONNECTED
        };
        let items = message_items(&picture, plays, &keys());
        assert!(labels(&items).contains(&"Play picture"));
        assert!(!labels(&items).contains(&"View picture"));
        // Pictures are not edited; the demo picture has no file to save.
        assert!(!labels(&items).contains(&"Edit"));
        assert!(!labels(&items).contains(&"Download original"));

        // Real Matrix picture and sticker both offer "Download original".
        let mut matrix_picture = text(false);
        matrix_picture.image = Some(ImageInfo {
            key: "mxc://example.org/pic".into(),
            source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
                full: matrix_sdk::ruma::events::room::MediaSource::Plain(
                    matrix_sdk::ruma::mxc_uri!("mxc://example.org/pic").to_owned(),
                ),
                thumbnail: None,
            })),
            name: "photo.jpg".into(),
            caption: None,
            dimensions: None,
            size: None,
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        });
        let pic_items = message_items(&matrix_picture, CONNECTED, &keys());
        assert!(labels(&pic_items).contains(&"Download original"));

        let mut sticker = matrix_picture.clone();
        sticker.image.as_mut().unwrap().sticker = true;
        let sticker_items = message_items(&sticker, CONNECTED, &keys());
        assert!(labels(&sticker_items).contains(&"Download original"));

        let mut with_file = text(false);
        with_file.file = Some(file());
        let items = message_items(&with_file, CONNECTED, &keys());
        assert!(labels(&items).contains(&"Open file"));
        assert!(labels(&items).contains(&"Download original"));
        assert!(!labels(&items).contains(&"Open link"));

        let mut voice = text(false);
        voice.file = Some(Attachment {
            kind: crate::model::MediaKind::Voice,
            ..file()
        });
        let voice_items = message_items(&voice, CONNECTED, &keys());
        let voice_labels = labels(&voice_items);
        assert!(voice_labels.contains(&"Play audio"));
        assert!(voice_labels.contains(&"Download original"));
        // Played in here: the system's player is the other way, but not in the browser,
        // where opening it would only download it again.
        let plays = MessageFacts {
            audio: crate::palette::AudioCaps {
                can_play: true,
                ..crate::palette::AudioCaps::NONE
            },
            ..CONNECTED
        };
        let in_app = message_items(&voice, plays, &keys());
        assert!(labels(&in_app).contains(&"Play in system player"));
        let in_browser = message_items(
            &voice,
            MessageFacts {
                browser: true,
                ..plays
            },
            &keys(),
        );
        let browser_labels = labels(&in_browser);
        assert!(browser_labels.contains(&"Play audio"), "{browser_labels:?}");
        assert!(!browser_labels.contains(&"Play in system player"));
        assert!(browser_labels.contains(&"Download original"));

        let mut video = text(false);
        video.file = Some(Attachment {
            kind: crate::model::MediaKind::Video,
            ..file()
        });
        video.image = picture.image.clone();
        let video_items = message_items(&video, CONNECTED, &keys());
        let video_labels = labels(&video_items);
        assert!(video_labels.contains(&"Play video"));
        assert!(video_labels.contains(&"Download original"));
        assert!(!video_labels.contains(&"View picture"));
    }

    #[test]
    fn unsent_messages_can_be_retried_or_discarded() {
        let mut failed = text(true);
        failed.item = Some(ItemRef::Transaction("txn".into()));
        failed.state = SendState::Failed;
        assert_eq!(
            labels(&message_items(&failed, CONNECTED, &keys())),
            [
                "Try sending again",
                "Copy text",
                "Message details",
                "Discard"
            ]
        );
        let mut sending = failed.clone();
        sending.state = SendState::Sending;
        assert_eq!(
            labels(&message_items(&sending, CONNECTED, &keys())),
            ["Copy text", "Message details", "Discard"]
        );
        // Its file lost (a reload of the page): not tried again, only discarded.
        let mut lost = failed.clone();
        lost.send_lost = true;
        assert_eq!(
            labels(&message_items(&lost, CONNECTED, &keys())),
            ["Copy text", "Message details", "Discard"]
        );
    }

    /// A change of ours that could not be sent: tried again at the top, and the Del
    /// entry names what it throws away, in place of the deletions; on someone else's
    /// message too.
    #[test]
    fn failed_changes_can_be_retried_or_discarded() {
        let facts = MessageFacts {
            can_redact_other: true,
            ..CONNECTED
        };
        let reaction = |failed| crate::model::Reaction {
            key: "👍".into(),
            count: 1,
            own: true,
            failed,
        };
        let mut edited = text(true);
        edited.edit_error = Some("not allowed in this room".into());
        let mut deleted = text(false);
        deleted.kind = MsgKind::Redacted;
        deleted.delete_error = Some(String::new());
        let mut reacted = text(false);
        reacted.reactions = vec![reaction(true)];
        let mut both = edited.clone();
        both.reactions = vec![reaction(true)];
        for (message, del) in [
            (&edited, "Discard edit"),
            (&deleted, "Keep the message"),
            (&reacted, "Remove the reaction"),
            (&both, "Discard what was not sent"),
        ] {
            let items = message_items(message, facts, &keys());
            let labels = labels(&items);
            assert_eq!(labels[0], "Try sending again", "{labels:?}");
            assert_eq!(items[0].hint, "Enter", "{labels:?}");
            let entry = items.iter().find(|item| item.label == del).unwrap();
            assert_eq!(entry.hint, "Del");
            for gone in ["Reply", "Delete", "Delete…", "Delete with a reason…"] {
                assert!(!labels.contains(&gone), "{labels:?}");
            }
        }
        // Once it went out: as before.
        reacted.reactions = vec![reaction(false)];
        let items = message_items(&reacted, facts, &keys());
        let labels = labels(&items);
        assert!(labels.contains(&"Reply") && labels.contains(&"Delete…"));
        assert!(!labels.contains(&"Try sending again"));
    }

    #[test]
    fn deleted_unreadable_and_system_lines() {
        let mut deleted = text(true);
        deleted.kind = MsgKind::Redacted;
        deleted.body = "Message deleted".into();
        assert_eq!(
            labels(&message_items(&deleted, CONNECTED, &keys())),
            ["Copy link to message", "Message details"]
        );
        let mut locked = text(false);
        locked.kind = MsgKind::Undecryptable;
        let items = message_items(&locked, CONNECTED, &keys());
        assert!(labels(&items).contains(&"Reply"));
        assert!(!labels(&items).contains(&"React…"));
        let mut system = text(false);
        system.kind = MsgKind::System;
        assert!(message_items(&system, CONNECTED, &keys()).is_empty());
    }

    #[test]
    fn the_demo_has_no_links_to_messages_but_everything_else() {
        let mut message = text(true);
        message.item = None;
        let items = message_items(&message, MessageFacts::default(), &keys());
        assert_eq!(
            labels(&items),
            [
                "Reply",
                "Reply in thread",
                "React…",
                "Edit",
                "Copy text",
                "Forward…",
                "Message details",
                "Delete",
                "Delete with a reason…"
            ]
        );
    }

    #[test]
    fn readers_are_listed_with_their_times() {
        let mut message = text(true);
        assert!(!labels(&message_items(&message, CONNECTED, &keys())).contains(&"Read by…"));
        message.read_by = ReadBy {
            readers: vec![
                Reader {
                    name: "bob".into(),
                    time: "14:05".into(),
                    ..Default::default()
                },
                Reader {
                    name: "carol\u{1b}[2J".into(),
                    time: String::new(),
                    ..Default::default()
                },
            ],
            total: 5,
        };
        assert!(labels(&message_items(&message, CONNECTED, &keys())).contains(&"Read by…"));
        // Not wanted: not offered either.
        let quiet = MessageFacts {
            read_markers: false,
            ..CONNECTED
        };
        assert!(!labels(&message_items(&message, quiet, &keys())).contains(&"Read by…"));
        let items = read_by_items(&message.read_by);
        assert_eq!(labels(&items), ["bob", "carol[2J", "and 3 more"]);
        assert_eq!(items[0].hint, "14:05");
        assert!(items.iter().all(|item| item.run.is_none()));
    }

    /// A long name someone else has too is shortened before the user ID, which tells
    /// the two apart: the ID stays whole.
    #[test]
    fn a_reader_of_a_shared_long_name_keeps_the_id_whole() {
        let read_by = ReadBy {
            readers: vec![Reader {
                name: "Alexander Hamilton".into(),
                id: Some("@alexander:example.org".into()),
                ambiguous: true,
                time: "14:05".into(),
            }],
            total: 1,
        };
        let items = read_by_items(&read_by);
        assert_eq!(labels(&items), ["Alex… (@alexander:example.org)"]);
    }

    #[test]
    fn rooms_invitations_links_and_the_composer() {
        let mut room = Room::new("!a:example.org", "rust", RoomKind::Room);
        assert_eq!(
            labels(&room_items(&room, &RoomSpaces::default(), &keys())),
            [
                "Open",
                "Room info",
                "Media and files",
                "Threads",
                "Archive as Markdown…",
                "Mark as unread",
                "Add to favourites",
                "Move to low priority",
                "Notification mode…",
                "Leave…"
            ]
        );
        room.kind = RoomKind::Favourite;
        room.bold = true;
        let items = room_items(&room, &RoomSpaces::default(), &keys());
        assert_eq!(
            labels(&items),
            [
                "Open",
                "Room info",
                "Media and files",
                "Threads",
                "Archive as Markdown…",
                "Mark as read",
                "Remove from favourites",
                "Move to low priority",
                "Notification mode…",
                "Leave…"
            ]
        );
        // Leaving goes through the question in the room info.
        assert_eq!(items[9].run, Some(Run::Do(Action::LeaveRoom)));
        assert_eq!(items[2].run, Some(Run::Do(Action::OpenGallery)));
        assert_eq!(items[4].run, Some(Run::Do(Action::ArchiveRoom)));
        // Catching up: only with a summary command, and only where something is unread.
        let with_command = RoomSpaces {
            catch_up: true,
            ..RoomSpaces::default()
        };
        let items = room_items(&room, &with_command, &keys());
        assert_eq!(items[5].label, "Catch up (summary)");
        assert_eq!(items[5].run, Some(Run::Do(Action::CatchUp)));
        room.bold = false;
        assert!(
            !labels(&room_items(&room, &with_command, &keys())).contains(&"Catch up (summary)")
        );
        room.bold = true;
        let items = room_items(&room, &RoomSpaces::default(), &keys());
        assert_eq!(items[3].run, Some(Run::Do(Action::OpenThreads)));
        assert_eq!(items[1].hint, "F4");
        room.kind = RoomKind::Invite;
        assert_eq!(
            labels(&room_items(&room, &RoomSpaces::default(), &keys())),
            ["Open", "Room info", "Decline invitation…"]
        );

        assert_eq!(labels(&link_items()), ["Open link", "Copy link"]);

        assert_eq!(
            labels(&composer_items(
                true,
                false,
                false,
                ComposerVoiceNote::None,
                true,
                &keys()
            )),
            ["Attach file…", "Emoji…", "Line break", "Clear draft"]
        );
        assert_eq!(
            labels(&composer_items(
                false,
                true,
                false,
                ComposerVoiceNote::None,
                false,
                &keys()
            )),
            ["Emoji…", "Line break"]
        );
        // Recording has its entry where the machine can record.
        assert_eq!(
            labels(&composer_items(
                true,
                true,
                false,
                ComposerVoiceNote::None,
                false,
                &keys()
            )),
            [
                "Attach file…",
                "Record voice message",
                "Emoji…",
                "Line break"
            ]
        );
        // While a recording runs, the entry says "Stop recording" even if attaching
        // or the recorder is unavailable.
        assert_eq!(
            labels(&composer_items(
                false,
                false,
                true,
                ComposerVoiceNote::None,
                false,
                &keys()
            )),
            ["Stop recording", "Emoji…", "Line break"]
        );
        // Waiting voice draft exposes Listen/Stop in the composer menu (L7) and respects
        // browser voice opt-in filtering.
        let mut waiting =
            composer_items(true, true, false, ComposerVoiceNote::Waiting, true, &keys());
        assert_eq!(
            labels(&waiting),
            [
                "Attach file…",
                "Record voice message",
                "Listen to waiting voice message",
                "Emoji…",
                "Line break",
                "Clear draft"
            ]
        );
        let mut browser_off = waiting.clone();
        filter_for_platform_with_voice(&mut browser_off, Platform::Browser, false);
        assert!(!labels(&browser_off).contains(&"Listen to waiting voice message"));
        filter_for_platform_with_voice(&mut waiting, Platform::Browser, true);
        assert!(labels(&waiting).contains(&"Listen to waiting voice message"));
        assert_eq!(
            labels(&composer_items(
                true,
                true,
                false,
                ComposerVoiceNote::Playing,
                true,
                &keys()
            )),
            [
                "Attach file…",
                "Record voice message",
                "Stop waiting voice message",
                "Emoji…",
                "Line break",
                "Clear draft"
            ]
        );
        // No word about pasting: that is the terminal's.
        assert!(
            composer_items(true, false, false, ComposerVoiceNote::None, true, &keys())
                .iter()
                .all(|item| !item.label.contains("Paste"))
        );
    }

    fn menu(count: usize, anchor: (u16, u16)) -> Menu {
        let items = (0..count)
            .map(|n| Item::new(&format!("Entry {n}"), "Ctrl-X", Run::OpenLink))
            .collect();
        let anchor = Anchor::at(anchor.0, anchor.1);
        Menu::new(room_target(), "", items, anchor).unwrap()
    }

    #[test]
    fn nothing_to_offer_is_no_menu() {
        let target = room_target();
        assert!(Menu::new(target, "", Vec::new(), Anchor::at(0, 0)).is_none());
    }

    #[test]
    fn the_menu_stays_on_screen() {
        let screen = Rect::new(0, 0, 80, 24);
        // In the open: right below the pointer.
        let (rect, first) = menu(5, (10, 5)).place(screen).unwrap();
        assert_eq!((rect.x, rect.y, rect.height, first), (10, 6, 7, 0));
        // Wherever it is asked for, and whatever the size of the screen, it is
        // inside, and the selected entry is among those shown.
        for (width, height) in [(80, 24), (30, 8), (12, 4), (8, 3), (200, 60)] {
            let screen = Rect::new(0, 0, width, height);
            for anchor in [
                (0, 0),
                (width - 1, 0),
                (0, height - 1),
                (width - 1, height - 1),
                (width / 2, height / 2),
                (u16::MAX, u16::MAX),
            ] {
                for selected in [0, 4, 8] {
                    let mut menu = menu(9, anchor);
                    menu.selected = selected;
                    let (rect, first) = menu.place(screen).unwrap();
                    let what = format!("{width}x{height} at {anchor:?}");
                    assert!(rect.width >= 3 && rect.height >= 3, "{what}");
                    assert_eq!(screen.intersection(rect), rect, "{what}");
                    let shown = (rect.height - 2) as usize;
                    assert!((first..first + shown).contains(&selected), "{what}");
                    assert!(first + shown <= 9, "{what}");
                }
            }
        }
        // Near the bottom it opens upwards, and does not cover its anchor row.
        let (rect, _) = menu(5, (10, 22)).place(screen).unwrap();
        assert_eq!(rect.bottom(), 22);
        // About something of several rows: below it, or above all of it.
        let mut tall = menu(5, (10, 0));
        tall.anchor = Anchor::below(Rect::new(4, 8, 30, 3), 2);
        let (rect, _) = tall.place(screen).unwrap();
        assert_eq!((rect.x, rect.y), (6, 11));
        tall.anchor = Anchor::below(Rect::new(4, 18, 30, 3), 2);
        let (rect, _) = tall.place(screen).unwrap();
        assert_eq!(rect.bottom(), 18);
        // Too small for anything.
        assert!(menu(5, (0, 0)).place(Rect::new(0, 0, 7, 10)).is_none());
        assert!(menu(5, (0, 0)).place(Rect::new(0, 0, 40, 2)).is_none());
        // Not at the origin either.
        let offset = Rect::new(5, 3, 20, 6);
        let (rect, _) = menu(9, (0, 0)).place(offset).unwrap();
        assert_eq!(offset.intersection(rect), rect);
    }

    #[test]
    fn moving_goes_round_and_letters_only_select() {
        let items = vec![
            Item::new("Reply", "", Run::Do(Action::Reply)),
            Item::new("React…", "", Run::Do(Action::React)),
            Item::new("Delete", "", Run::Do(Action::Delete)),
        ];
        let target = room_target();
        let mut menu = Menu::new(target, "", items, Anchor::at(0, 0)).unwrap();
        menu.step(-1);
        assert_eq!(menu.selected, 2);
        menu.step(1);
        assert_eq!(menu.selected, 0);
        menu.jump('r');
        assert_eq!(menu.selected, 1);
        menu.jump('R');
        assert_eq!(menu.selected, 0);
        menu.jump('d');
        assert_eq!(menu.selected, 2);
        menu.jump('x');
        assert_eq!(menu.selected, 2);
        assert_eq!(menu.run_at(2), Some(Run::Do(Action::Delete)));
        assert_eq!(menu.run_at(3), None);
    }

    #[test]
    fn delete_asks_once_before_it_runs() {
        let items = message_items(&text(true), CONNECTED, &keys());
        let delete = items
            .iter()
            .position(|item| item.label == "Delete")
            .unwrap();
        assert!(items[delete].confirm.is_some());
        // Nothing else asks; discarding what was never sent does not either.
        assert_eq!(
            items.iter().filter(|item| item.confirm.is_some()).count(),
            1
        );
        let mut failed = text(true);
        failed.state = SendState::Failed;
        let unsent = message_items(&failed, CONNECTED, &keys());
        assert!(unsent.iter().all(|item| item.confirm.is_none()));

        let target = room_target();
        let mut menu = Menu::new(target, "", items, Anchor::at(0, 0)).unwrap();
        assert!(menu.confirmed(0));
        assert!(!menu.confirmed(delete));
        assert_eq!(menu.selected, delete);
        assert_eq!(menu.label(delete), "Again to delete");
        // The question fits whatever else is in the menu, also without a key.
        let mut bare = keys();
        for action in [
            Action::Delete,
            Action::Reply,
            Action::Copy,
            Action::OpenThread,
            Action::MessageDetails,
        ] {
            bare.unbind_action(Context::Timeline, action).unwrap();
        }
        let mut short = text(true);
        short.item = None;
        let facts = MessageFacts {
            in_thread: true,
            ..MessageFacts::default()
        };
        let mut items = message_items(&short, facts, &bare);
        // Without the one entry wider than the question.
        items.retain(|item| item.run != Some(Run::Do(Action::DeleteWithReason)));
        let narrow = Menu::new(room_target(), "", items, Anchor::at(0, 0)).unwrap();
        let (rect, _) = narrow.place(Rect::new(0, 0, 80, 24)).unwrap();
        assert_eq!(rect.width as usize, width("Again to delete") + 4);
        // A message that changed is not what its menu was made for.
        let mut wanted = MessageRef {
            room_id: "!r".into(),
            thread: None,
            id: "m1".into(),
            index: 0,
            state: SendState::Sending,
            kind: MsgKind::Text,
            on_server: false,
            pinned: false,
        };
        let mut message = text(true);
        message.item = Some(ItemRef::Transaction("t".into()));
        message.state = SendState::Sending;
        assert!(wanted.fits(&message));
        message.state = SendState::Sent;
        assert!(!wanted.fits(&message));
        wanted.state = SendState::Sent;
        message.item = Some(ItemRef::Event("$e".into()));
        assert!(!wanted.fits(&message));
        wanted.on_server = true;
        assert!(wanted.fits(&message));
        message.kind = MsgKind::Redacted;
        assert!(!wanted.fits(&message));
        assert!(menu.confirmed(delete));
        // Moving away takes the question back.
        menu.armed = None;
        assert!(!menu.confirmed(delete));
        menu.step(-1);
        assert_eq!(menu.armed, None);
        assert_eq!(menu.label(delete), "Delete");
        menu.step(1);
        assert!(!menu.confirmed(delete));
        menu.jump('r');
        assert_eq!(menu.armed, None);
    }

    #[test]
    fn links_to_messages() {
        assert_eq!(
            permalink(
                "!room:example.org",
                "$event:example.org",
                Some("@me:home.example")
            )
            .as_deref(),
            Some("https://matrix.to/#/!room:example.org/$event:example.org?via=home.example")
        );
        assert!(
            permalink("!room:example.org", "$abc", None)
                .unwrap()
                .starts_with("https://matrix.to/#/!room:example.org/$abc")
        );
        // The demo's rooms and messages have no address.
        assert_eq!(permalink("rust", "$event", None), None);
        assert_eq!(permalink("!room:example.org", "", None), None);
    }

    #[test]
    fn remote_message_offers_ignore_and_report_with_custom_confirm_labels() {
        let mut message = text(false);
        message.sender_id = Some("@bob:example.org".into());

        let items = message_items(&message, CONNECTED, &keys());
        assert!(
            items
                .iter()
                .any(|i| i.label == "Report…" && i.confirm.is_none())
        );
        let ignore_at = items
            .iter()
            .position(|i| i.run == Some(Run::IgnoreUser))
            .unwrap();
        assert_eq!(items[ignore_at].label, "Ignore user");
        let mut menu = Menu::new(room_target(), "", items, Anchor::at(0, 0)).unwrap();
        assert!(!menu.confirmed(ignore_at));
        assert_eq!(menu.label(ignore_at), "Again to ignore");
        assert!(menu.confirmed(ignore_at));

        let unignore_facts = MessageFacts {
            sender_ignored: true,
            ..CONNECTED
        };
        let items = message_items(&message, unignore_facts, &keys());
        let unignore_at = items
            .iter()
            .position(|i| i.run == Some(Run::UnignoreUser))
            .unwrap();
        assert_eq!(items[unignore_at].label, "Stop ignoring");
        let mut menu = Menu::new(room_target(), "", items, Anchor::at(0, 0)).unwrap();
        assert!(!menu.confirmed(unignore_at));
        assert_eq!(menu.label(unignore_at), "Again to stop ignoring");
        assert!(menu.confirmed(unignore_at));
    }
}
