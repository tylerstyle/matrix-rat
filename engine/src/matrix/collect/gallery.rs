//! The gallery's walk back through a room's history (see `crate::gallery`): page by
//! page with `room.messages(MessagesOptions::backward())`, as an archive pages for
//! days or everything. Like an archive, and unlike the summaries, it opens no live
//! timeline of the room: that would put every page into the open room's timeline
//! (see the notes at the top of `archive`), thousands of events for a list of a few
//! pictures. What it finds is handed to the app page by page.
//!
//! Walking back, an edit or a deletion comes before the message it is about: it is
//! newer. The walk keeps the edits it has seen by the message they change, and what
//! was deleted, so a message found later is listed as it is now. Its edits are applied
//! as an archive applies them (`archive::messages_from`: checked, the newest valid one
//! wins, newest by its place in the room); a deleted one is left out, and one the
//! server deleted already (no content left) too. A deletion also drops at once an
//! entry the app holds of it.
//!
//! One walk looks at about [`super::ARCHIVE_EVENTS`] events as an archive counts them
//! and ends with the server's place, where the next walk can go on, and with what it
//! learned on the way ([`WalkMemory`]): the next walk needs the edits and deletions of
//! messages it has yet to reach. Messages that could not be decrypted while paging are
//! tried once more at the end, one attempt per key (`archive`'s grouped retry), when
//! keys asked for by then may have come.
//!
//! A walk always ends: at the room's first message, at its bound, after so many pages
//! whatever they bring, or when the server is stuck (it names the same place again,
//! or its pages bring nothing new for a while).
//!
//! Here is the walk itself, page by page ([`walk`]), and where it ends ([`GalleryEnd`]). Below it:
//!
//! | File | Holds |
//! |---|---|
//! | `gallery/walker.rs` | what becomes of the events of a page: entries, their edits, what was deleted |
//! | `gallery/role.rs` | what an event is to the walk |
//! | `gallery/memory.rs` | what a walk has learned and hands on to the next one, and how much of it is kept |

mod memory;
mod role;
mod walker;

use std::fmt;

use jiff::ZonedDateTime;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::{OwnedUserId, UInt};
use tokio::sync::watch;
use walker::{Sorted, Walker};

use super::super::safety::IgnoredSet;
use super::PAGE_TIMEOUT;
use super::archive::{
    self, MAX_EMPTY_PAGES, MAX_RAW_EVENTS, PAGE_LIMIT, Profiles, YIELD_CHECK_STRIDE, Yielder,
};
use crate::collect::Cut;
use crate::gallery::Item;
use crate::logsafe;
use crate::model::Message;
use crate::rt;
use crate::time::Zone;

pub use memory::WalkMemory;

/// Pages one walk asks for at most, whatever they bring (full pages reach
/// `MAX_RAW_EVENTS` first): a server that hands out a new place with every page and
/// next to nothing on it still ends the walk.
pub(super) const MAX_PAGES: usize = 500;

/// Where a walk ended.
#[derive(Clone, PartialEq, Eq)]
pub struct GalleryEnd {
    /// Why before the room's first message; `None`: there.
    pub cut: Option<Cut>,
    /// Where the next walk goes on: the server's place in the history, or `None` for
    /// the newest message (when the first page could not be loaded).
    pub from: Option<String>,
}

/// Hand-written: the server's place in the history stays out of logs.
impl fmt::Debug for GalleryEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GalleryEnd")
            .field("cut", &self.cut)
            .field("from", &self.from.is_some())
            .finish()
    }
}

/// Walks back through `room` from `from` (`None`: the newest message) over about
/// `most` events, knowing what `memory` says the walk before learned, and tells
/// `tell` what each page brings: the entries found, the events of entries that are
/// none any more (deleted, or edited into a text), and how many events were looked
/// at by then. Returns where it ended and what the next walk needs to know.
pub(super) async fn walk_room(
    room: &Room,
    from: Option<String>,
    most: usize,
    memory: Option<WalkMemory>,
    ignored: &watch::Receiver<IgnoredSet>,
    tell: impl FnMut(Vec<Item>, Vec<String>, usize),
) -> (GalleryEnd, WalkMemory) {
    let rules = room.clone_info().room_version_rules_or_default();
    let zone = Zone::Local;
    let mut source = RoomSource {
        room,
        rules: rules.clone(),
        own: room.own_user_id().to_owned(),
        ignored: ignored.borrow().clone(),
        now: zone.now(),
        profiles: Profiles::default(),
    };
    walk(&mut source, rules, from, most, memory, &zone, tell).await
}

/// One page of the history, newest event first, and where the next older one starts
/// (`None`: this one reaches the room's first message).
pub(super) struct Page {
    pub(super) chunk: Vec<TimelineEvent>,
    pub(super) end: Option<String>,
}

/// Where a walk gets its pages and makes its messages: the room, or a test's.
pub(super) trait Source {
    /// The page before `from`; `None` if it could not be loaded.
    async fn page(&mut self, from: Option<String>) -> Option<Page>;
    /// The messages that chronological `raw` events make (see `archive::messages_from`).
    async fn messages(&mut self, raw: Vec<TimelineEvent>, yielder: &mut Yielder) -> Vec<Message>;
    /// Decrypts what it can of chronological `events` in place: one attempt per key
    /// first, the rest of that key's events only if it came.
    async fn retry(&mut self, events: &mut [TimelineEvent], yielder: &mut Yielder);
}

struct RoomSource<'a> {
    room: &'a Room,
    rules: RoomVersionRules,
    own: OwnedUserId,
    ignored: IgnoredSet,
    now: ZonedDateTime,
    /// The senders' room profiles, each looked up once a walk.
    profiles: Profiles,
}

impl Source for RoomSource<'_> {
    async fn page(&mut self, from: Option<String>) -> Option<Page> {
        let mut options = MessagesOptions::backward();
        options.limit = UInt::from(PAGE_LIMIT);
        options.from = from;
        match rt::timeout(PAGE_TIMEOUT, self.room.messages(options)).await {
            Ok(Ok(page)) => Some(Page {
                chunk: page.chunk,
                end: page.end,
            }),
            Ok(Err(err)) => {
                tracing::debug!(why = %logsafe::kind(&err), "gallery: could not load older messages");
                None
            }
            Err(_) => {
                tracing::debug!("gallery: loading older messages timed out");
                None
            }
        }
    }

    async fn messages(&mut self, raw: Vec<TimelineEvent>, yielder: &mut Yielder) -> Vec<Message> {
        archive::messages_from(
            raw,
            &self.rules,
            Some(self.room),
            &self.own,
            &self.ignored,
            &self.now,
            &mut self.profiles,
            yielder,
        )
        .await
    }

    async fn retry(&mut self, events: &mut [TimelineEvent], yielder: &mut Yielder) {
        let all = (0..events.len()).collect();
        archive::decrypt_utd_indices(self.room, events, all, yielder).await;
    }
}

/// [`walk_room`] on any [`Source`], with the dates in `zone`.
pub(super) async fn walk(
    source: &mut impl Source,
    rules: RoomVersionRules,
    from: Option<String>,
    most: usize,
    memory: Option<WalkMemory>,
    zone: &Zone,
    mut tell: impl FnMut(Vec<Item>, Vec<String>, usize),
) -> (GalleryEnd, WalkMemory) {
    let mut walker = Walker::new(rules, memory);
    let mut yielder = Yielder::new();
    let mut from = from;
    // Pages in a row that brought no event not seen before.
    let mut empty_pages = 0usize;
    let mut pages = 0usize;
    let end = loop {
        let Some(page) = source.page(from.clone()).await else {
            break GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from,
            };
        };
        yielder.reset();
        pages += 1;
        let mut sorted = Sorted::default();
        let mut new = 0usize;
        // A page with nothing on it leaves the one looked at last as it was: the next
        // walk's first page may still bring its events again.
        if !page.chunk.is_empty() {
            walker.last_page.clear();
        }
        for (at, event) in page.chunk.into_iter().enumerate() {
            if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            if walker.take(event, &mut sorted) {
                new += 1;
            }
        }
        empty_pages = if new == 0 { empty_pages + 1 } else { 0 };
        let (found, gone) = walker.entries(source, sorted, zone, &mut yielder).await;
        tell(found, gone, walker.counted);
        walker.tidy();
        let Some(end) = page.end else {
            break GalleryEnd {
                cut: None,
                from: None,
            };
        };
        // A server that names the same place again, or whose pages bring nothing new
        // (the same events over and over, places going round), is stuck, not done:
        // the walk ends where it was.
        if from.as_deref() == Some(end.as_str()) || empty_pages >= MAX_EMPTY_PAGES {
            break GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from,
            };
        }
        if walker.counted >= most || walker.raw >= MAX_RAW_EVENTS || pages >= MAX_PAGES {
            break GalleryEnd {
                cut: Some(Cut::Limit),
                from: Some(end),
            };
        }
        from = Some(end);
    };
    // Keys asked for while paging may have come by now.
    let still_locked = walker
        .retry_locked(source, zone, &mut yielder, &mut tell)
        .await;
    (end, walker.memory(&still_locked))
}

#[cfg(test)]
mod tests;
