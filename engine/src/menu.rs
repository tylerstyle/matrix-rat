//! The context menu: a small list of what can be done with a message, a room, a link
//! or the draft, opened by a right click or by key. This module decides where
//! the menu sits and what is chosen in it, `entries` what is on offer; `app::menu` opens it
//! and runs the choice.
//!
//! Every entry ends in an `Action` or a flow that exists outside the menu too, so
//! the menu can never do something its key would not. What does not apply is left
//! out rather than greyed.

mod entries;

use crate::action::Action;
use crate::keymap::{Context, Keymap};
use crate::lists::Move;
use crate::model::{ItemRef, Message, MsgKind, RoomKind, SendState};
use crate::text::{sanitize_line, width};
pub use entries::{
    ComposerVoiceNote, MessageFacts, RoomSpaces, can_react, code_items, composer_items,
    filter_for_platform_with_voice, link_items, message_items, permalink, read_by_items,
    room_items, space_items,
};
use ratatui::layout::Rect;

#[cfg(test)]
pub use entries::filter_for_platform;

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
    /// The timeline that the id is of (`App::ids_of`).
    pub ids_of: u64,
    /// What it is in every timeline.
    pub item: Option<ItemRef>,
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

#[cfg(test)]
mod tests;
