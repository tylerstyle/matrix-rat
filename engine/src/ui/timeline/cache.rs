//! The rows of the open room are kept from frame to frame: what they depend on, and what was at the
//! bottom of a view that is scrolled up.

use super::memo;
use super::row::Row;
use crate::config::LinkPreviews;
use crate::dates::Dates;
use crate::ui::jumbo;

/// Everything the rows depend on: they are laid out again when any of it changes.
#[derive(PartialEq)]
#[cfg_attr(test, derive(Default))]
pub(super) struct RowKey {
    pub(super) room: String,
    pub(super) messages: u64,
    pub(super) width: usize,
    /// Changes whenever a theme is (re)loaded, even under the same name.
    pub(super) theme: String,
    pub(super) revealed: Option<usize>,
    /// Changes when a picture arrives or fails, which may change its height.
    pub(super) images: u64,
    /// What decides about link previews: one arrives, the mode or the room's encryption
    /// changes, or who is ignored (which decides about custom emoji pictures too).
    pub(super) previews: (u64, LinkPreviews, bool, u64),
    /// Changes when image packs arrive: reactions show their shortcodes.
    pub(super) emotes: u64,
    /// Changes when a custom emoji's picture arrives or goes: two cells or its name.
    pub(super) emote_pictures: u64,
    /// Changes when a transcript or translation comes, goes, is hidden or shown.
    pub(super) notes: u64,
    /// Changes when the room is found to continue an older one (see `Lay::way_back`).
    pub(super) way_back: bool,
    /// The style of the dates beside the times, and today: changes at midnight.
    pub(super) dates: Dates,
    /// Whether messages of a few emoji are drawn big: the setting, and what can.
    pub(super) big: jumbo::Support,
}

/// Hand-written: the room's id and the theme's name stay out of logs.
impl std::fmt::Debug for RowKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowKey")
            .field("messages", &self.messages)
            .field("width", &self.width)
            .field("revealed", &self.revealed)
            .field("images", &self.images)
            .field("previews", &self.previews)
            .field("emotes", &self.emotes)
            .field("emote_pictures", &self.emote_pictures)
            .field("notes", &self.notes)
            .field("way_back", &self.way_back)
            .field("dates", &self.dates)
            .field("big", &self.big)
            .finish_non_exhaustive()
    }
}

/// See [`RowCache::asks_for_colours`].
pub(crate) const COLOUR_TRIES: u8 = 20;

/// The laid-out rows of the open room, reused between frames while nothing that
/// affects them has changed.
pub struct RowCache {
    pub(super) key: RowKey,
    pub(super) rows: Vec<Row>,
    /// The links to ask the homeserver about (see `Layout::wants`).
    pub(super) wants: Vec<(usize, String)>,
    /// The custom emoji pictures to fetch (see `Layout::emote_wants`).
    pub(super) emote_wants: Vec<(usize, String)>,
    /// What the rows of each message were laid out from: when anything changes, those
    /// of the messages that are as they were are kept.
    pub(super) memo: memo::Memo,
    /// How often the room was laid out again only for the colours of its code, since all of
    /// it had them (see [`RowCache::asks_for_colours`]).
    pub(super) colour_tries: u8,
    /// What was at the bottom of the view when it was last drawn scrolled up.
    pub(super) anchor: Option<Anchor>,
}

impl RowCache {
    /// Whether it is worth laying the room out again for the colours of its code: some was
    /// left without them for now (see [`crate::highlight::colour`]). Asked with the app's
    /// `timeline_rev`, which has to rise after a yes: nothing more is asked for until the
    /// room was drawn with it, as it may be out of sight for long. And only [`COLOUR_TRIES`]
    /// times while some code goes without: a message can hold more blocks than are
    /// remembered, and would never be done.
    pub(crate) fn asks_for_colours(&mut self, rev: u64) -> bool {
        let asks = self.key.messages == rev
            && self.colour_tries < COLOUR_TRIES
            && self.memo.is_cut_short();
        if asks {
            self.colour_tries += 1;
        }
        asks
    }
}

/// Hand-written: the rows are the room's messages, the key names the room, and the
/// wanted ones are addresses from messages; how many there are is shown.
impl std::fmt::Debug for RowCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowCache")
            .field("key", &self.key)
            .field("rows", &self.rows.len())
            .field("wants", &self.wants.len())
            .field("emote_wants", &self.emote_wants.len())
            .field("colour_tries", &self.colour_tries)
            .field("memo", &self.memo)
            .field("anchor", &self.anchor)
            .finish_non_exhaustive()
    }
}

/// Pins the view to a message while the rows around it change: new messages below,
/// a picture whose size becomes known, another width.
#[derive(Clone)]
pub(super) struct Anchor {
    /// The message the bottom row of the view belonged to.
    pub(super) id: String,
    /// Rows of that message below the bottom row of the view.
    pub(super) below: usize,
    /// The scroll position this was recorded at.
    pub(super) scroll: usize,
}

/// Hand-written: which message it is stays out of logs.
impl std::fmt::Debug for Anchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anchor")
            .field("below", &self.below)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(RowCache {
    key,
    rows,
    wants,
    emote_wants,
    memo,
    colour_tries,
    anchor,
});

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(RowKey {
    room,
    messages,
    width,
    theme,
    revealed,
    images,
    previews,
    emotes,
    emote_pictures,
    notes,
    way_back,
    dates,
    big,
});
