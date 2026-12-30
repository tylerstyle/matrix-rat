//! The rows of the open room are kept from frame to frame, with everything that they depend on: they are
//! laid out again only when some of that changed, and then only the messages that it touches.

use std::hash::{DefaultHasher, Hash, Hasher};

#[cfg(any(test, feature = "fuzzing"))]
use ratatui::text::Span;

use super::lay::{EmoteView, Lay, PreviewView};
use super::memo;
use super::place::Anchor;
use super::row::Row;
use crate::app::App;
use crate::config::LinkPreviews;
use crate::dates::Dates;
use crate::model::Room;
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
    /// Changes when the room becomes a chat with one person, or stops being one: who has read a message
    /// is "read" there, not a name.
    pub(super) direct: bool,
    /// The style of the dates beside the times, and today: changes at midnight.
    pub(super) dates: Dates,
    /// Whether messages of a few emoji are drawn big: the setting, and what can.
    pub(super) big: jumbo::Support,
}

impl RowKey {
    /// What the rows of `room` depend on, as it is now, in a pane of `width` columns.
    fn now(app: &App, room: &Room, width: usize) -> Self {
        // The people themselves, not how many: one may take another's place.
        let mut ignored = DefaultHasher::new();
        app.ignored_users.hash(&mut ignored);
        Self {
            room: room.id.clone(),
            messages: app.timeline_rev,
            width,
            theme: app.theme_rev.to_string(),
            // Spoilers are uncovered while their message is selected.
            revealed: app
                .timeline
                .selected
                .filter(|i| room.messages.get(*i).is_some_and(|m| m.has_spoiler())),
            images: app.images.layout_rev,
            previews: (
                app.previews.rev,
                app.link_previews,
                room.encrypted,
                ignored.finish(),
            ),
            emotes: app.emotes.rev,
            emote_pictures: app.images.emote_rev(),
            notes: app.notes().rev,
            way_back: room.lineage.predecessor.is_some(),
            direct: memo::one_person(room),
            dates: app.dates(),
            big: jumbo::Support::of(app),
        }
    }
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
            .field("direct", &self.direct)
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
    /// Whether the last frame drew them, until [`outdated_by_drawing`] was asked after it.
    pub(super) just_drawn: bool,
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
            .field("just_drawn", &self.just_drawn)
            .finish_non_exhaustive()
    }
}

/// The rows of the room at `open`, `width` columns wide: those of the last frame, with what changed since
/// laid out again. They are taken out of the app: who draws them puts them back into `App::row_cache`.
pub(super) fn current_rows(app: &mut App, open: usize, width: usize) -> RowCache {
    let room = &app.rooms[open];
    let key = RowKey::now(app, room, width);
    let mut previous = app.row_cache.take();
    if let Some(cache) = previous.take_if(|cache| cache.key == key) {
        return cache;
    }
    let anchor = previous
        .as_mut()
        .filter(|old| old.key.room == key.room)
        .and_then(|old| old.anchor.take());
    let cache = lay_out(app, room, key, previous);
    // Reading older messages (or paging forwards in a detached view): keep the
    // same bottom row on screen when messages arrive below or change height.
    let view = &mut app.timeline;
    if let Some(anchor) = anchor
        && (view.scroll > 0 || view.detached)
        && let Some(scroll) = anchor.hold(&cache.rows, &room.messages, view.scroll)
    {
        view.scroll = scroll;
    }
    cache
}

/// Whether the rows that the last frame drew are of before already. What is drawn asks for pictures, ends
/// the pauses of those that failed, and drops what was not used for long: each may change what the rows
/// are laid out from, after they were. Only another frame shows it then. Asked once after every frame.
/// Rows that were not drawn in it ask for nothing: the next one may not draw them either, and so on.
pub(crate) fn outdated_by_drawing(app: &mut App) -> bool {
    let drawn = |cache: &mut RowCache| std::mem::take(&mut cache.just_drawn);
    if !app.row_cache.as_mut().is_some_and(drawn) {
        return false;
    }
    let room = app.open_index().and_then(|open| app.rooms.get(open));
    room.zip(app.row_cache.as_ref())
        .is_some_and(|(room, kept)| RowKey::now(app, room, kept.key.width) != kept.key)
}

/// Lays `room` out as `key` has it. What is right still among the rows of `previous` is kept.
fn lay_out(app: &App, room: &Room, key: RowKey, previous: Option<RowCache>) -> RowCache {
    let view = PreviewView {
        store: &app.previews,
        mode: app.link_previews,
        encrypted: room.encrypted,
        ignored: &app.ignored_users,
    };
    let emote_view = EmoteView {
        catalog: &app.emotes.catalog,
        ignored: &app.ignored_users,
    };
    let lay = Lay::new(
        key.width,
        &app.theme,
        key.revealed,
        &app.images,
        Some(&view),
        &emote_view,
    )
    .with_dates(key.dates)
    .with_big(key.big);
    // Transcripts and translations go under their messages.
    let notes = memo::NoteView {
        notes: app.notes(),
        current: &|message, kind, note| app.note_current(message, kind, note),
    };
    // Only the messages that changed are laid out again (see `memo`).
    memo::lay_out(
        room,
        &lay,
        &notes,
        app.theme_rev,
        app.read_markers,
        key,
        previous,
    )
}

/// The first of the kept rows that is not what the open room would be laid out as now, though by their
/// key they need not be laid out again: something that they depend on is missing in [`RowKey`], or
/// changed without its number. The random runs of the whole app ask for it after every step.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn outdated_row(app: &App) -> Option<usize> {
    let kept = app.row_cache.as_ref()?;
    let room = app.rooms.get(app.open_index()?)?;
    let key = RowKey::now(app, room, kept.key.width);
    if key != kept.key || room.is_pending() {
        return None;
    }
    let fresh = lay_out(app, room, key, None);
    let (rows, now) = (&kept.rows, &fresh.rows);
    // Code that was left without colours for lack of time may have them by now. Nothing else may differ.
    let same = |row: usize| match (rows.get(row), now.get(row)) {
        (Some(old), Some(new)) => {
            let cut_short = kept.memo.cut_short(old.source) || fresh.memo.cut_short(new.source);
            old == new || (cut_short && without_colours(old) == without_colours(new))
        }
        (old, new) => old.is_none() && new.is_none(),
    };
    let asks = |cache: &RowCache| (cache.wants.clone(), cache.emote_wants.clone());
    (0..rows.len().max(now.len()))
        .find(|&row| !same(row))
        .or_else(|| (asks(kept) != asks(&fresh)).then_some(rows.len()))
}

/// `row` with what it says in one piece: colours divide a line of code, and change nothing else of it.
#[cfg(any(test, feature = "fuzzing"))]
fn without_colours(row: &Row) -> Row {
    let mut plain = row.clone();
    plain.line.spans = vec![Span::raw(row.line.to_string())];
    plain
}

/// The rows that are kept, as a test compares them.
#[cfg(test)]
pub(crate) fn kept_rows(app: &App) -> Vec<String> {
    let rows = app.row_cache.iter().flat_map(|cache| &cache.rows);
    rows.map(|row| format!("{:?} {:?} {:?}", row.line, row.image, row.big))
        .collect()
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
    just_drawn,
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
    direct,
    dates,
    big,
});

#[cfg(test)]
mod tests;
