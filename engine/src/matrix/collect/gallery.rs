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

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use jiff::ZonedDateTime;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, SyncRoomMessageEvent};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId, UInt};
use tokio::sync::watch;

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

/// Pages one walk asks for at most, whatever they bring (full pages reach
/// `MAX_RAW_EVENTS` first): a server that hands out a new place with every page and
/// next to nothing on it still ends the walk.
pub(super) const MAX_PAGES: usize = 500;
/// Deletions of events not reached yet that a walk keeps, at most. Beyond them, an
/// entry the app holds still goes at once, and a server leaves no file in a message
/// it deleted, so only a server that does not delete what it was asked to would show
/// such a message.
const KEPT_DELETED: usize = 2_000;
/// Edits of one message kept, at most: the newest. An older one counts only if all
/// newer ones are not valid (another sender's, say).
const EDITS_PER_MESSAGE: usize = 8;
/// Messages whose edits a walk keeps, at most; those that waited longest go first,
/// the most likely to be of a message long gone, or of none.
const WALK_EDITED: usize = 256;
/// Of them, those of messages not reached yet that a walk hands on to the next one.
const KEPT_EDITED: usize = 32;
/// Events a walk reached as the server deleted them, kept, at most: the last
/// reached. Their relation went with their content, so an edit among them is not
/// known as one, and its message, not reached yet, may still hold it.
const KEPT_REDACTED: usize = 256;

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

/// What a walk learned that the next one, going on where it stopped, needs: the
/// events of its last page (the next one's first page may bring them again), the
/// edits of messages it has not reached yet (an edit is newer than its message, so it
/// comes first), what was deleted, and how far it came.
///
/// It is small: a page of event IDs, at most [`KEPT_DELETED`] deletions and
/// [`KEPT_REDACTED`] events the server deleted, and the edits of at most
/// [`KEPT_EDITED`] messages, [`EDITS_PER_MESSAGE`] each, whose events are shared, not
/// copied. The app keeps it with the gallery, so it goes when the gallery goes, and
/// hands it to the walk that goes on.
/// That walk learns on a copy of its own: one stopped half-way (another collection
/// took the worker) leaves it as it was, right for going on from the same place again.
#[derive(Clone, Default)]
pub struct WalkMemory(Arc<Learned>);

/// Hand-written: only how many.
impl fmt::Debug for WalkMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WalkMemory")
            .field("seen", &self.0.seen.len())
            .field("edited", &self.0.edits.len())
            .field("deleted", &(self.0.deleted_count() + self.0.redacted.len()))
            .finish()
    }
}

#[cfg(test)]
impl WalkMemory {
    /// Whether both are the same memory, not two copies.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What a walk knows of the room so far, and what [`WalkMemory`] holds of it.
#[derive(Clone, Default)]
struct Learned {
    /// Events looked at, for one that two pages bring: in a walk all of its events,
    /// in a memory those of the last page.
    seen: HashSet<OwnedEventId>,
    /// Edits by the message they change.
    edits: HashMap<OwnedEventId, Vec<KeptEdit>>,
    /// The message each edit of `edits` changes, by the edit.
    edit_of: HashMap<OwnedEventId, OwnedEventId>,
    /// Events deleted that were not reached yet.
    deleted: HashSet<OwnedEventId>,
    /// Edits deleted, by the edit, of the message they changed, until it is passed: a
    /// server may still hold such an edit among the message's relations.
    deleted_edits: HashMap<OwnedEventId, OwnedEventId>,
    /// Events deleted that were reached as the server deleted them, with nothing left
    /// to tell an edit by (nor its message): the last [`KEPT_REDACTED`], for a
    /// message that still holds one of them among its relations.
    redacted: VecDeque<OwnedEventId>,
    /// The place of the next event looked at: counts up going back through the room,
    /// from one walk to the next.
    next_place: u64,
}

/// An edit kept for the message it changes, with its place in the room.
#[derive(Clone)]
struct KeptEdit {
    place: u64,
    id: OwnedEventId,
    event: Arc<TimelineEvent>,
}

impl Learned {
    fn deleted_count(&self) -> usize {
        self.deleted.len() + self.deleted_edits.len()
    }

    /// Keeps edit `edit` of message `of`, and of that message's edits the newest
    /// [`EDITS_PER_MESSAGE`].
    fn keep_edit(&mut self, of: OwnedEventId, edit: KeptEdit) {
        self.edit_of.insert(edit.id.clone(), of.clone());
        let kept = self.edits.entry(of).or_default();
        kept.push(edit);
        if kept.len() > EDITS_PER_MESSAGE
            && let Some(oldest) = kept
                .iter()
                .enumerate()
                .max_by_key(|(_, edit)| edit.place)
                .map(|(at, _)| at)
        {
            let gone = kept.swap_remove(oldest);
            self.edit_of.remove(&gone.id);
        }
    }

    /// Event `id`, deleted, was reached as the server deleted it: kept among the last
    /// [`KEPT_REDACTED`] such, in case it was an edit.
    fn keep_redacted(&mut self, id: OwnedEventId) {
        if self.redacted.contains(&id) {
            return;
        }
        if self.redacted.len() >= KEPT_REDACTED {
            self.redacted.pop_front();
        }
        self.redacted.push_back(id);
    }

    /// Whether edit `id` is known as deleted.
    fn edit_deleted(&self, id: &OwnedEventId) -> bool {
        self.deleted_edits.contains_key(id)
            || self.deleted.contains(id)
            || self.redacted.contains(id)
    }

    /// The edits of message `of` go.
    fn drop_edits(&mut self, of: &OwnedEventId) {
        if let Some(kept) = self.edits.remove(of) {
            for edit in kept {
                self.edit_of.remove(&edit.id);
            }
        }
    }

    /// Keeps the edits of the `most` messages whose newest edit came last, and those
    /// of the messages `needed` says are needed still (passed, but listed or not
    /// decrypted yet: an edit, or the message, may still be decrypted at the end of
    /// the walk), however many, besides the `most`.
    fn cap_edited(&mut self, most: usize, needed: impl Fn(&OwnedEventId) -> bool) {
        if self.edits.len() <= most {
            return;
        }
        let mut waiting: Vec<(u64, OwnedEventId)> = self
            .edits
            .iter()
            .filter(|(of, _)| !needed(of))
            .map(|(of, kept)| {
                let newest = kept.iter().map(|edit| edit.place).min().unwrap_or(0);
                (newest, of.clone())
            })
            .collect();
        // The longest waiting have the lowest places: they were seen first.
        waiting.sort_unstable_by_key(|(place, _)| *place);
        // Those needed do not count towards `most`: however many there are, the edits
        // of `most` messages not reached yet are kept besides theirs.
        let over = waiting.len().saturating_sub(most);
        for (_, of) in waiting.into_iter().take(over) {
            self.drop_edits(&of);
        }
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
    /// Now, for the dates of the entries.
    fn now(&self) -> ZonedDateTime;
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

    fn now(&self) -> ZonedDateTime {
        self.now.clone()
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

/// What an event is to the walk.
enum Role {
    /// A message that may be an entry: one with a picture, a video or a file, or one
    /// whose edits may have given it one.
    Message {
        id: OwnedEventId,
        media: bool,
    },
    /// A message the server deleted already, encrypted or not: nothing of it is left.
    Deleted {
        id: OwnedEventId,
    },
    /// An edit of message `of`.
    Edit {
        id: OwnedEventId,
        of: OwnedEventId,
    },
    /// The deletion of event `of`.
    Deletion {
        of: OwnedEventId,
    },
    /// Not decrypted (yet).
    Locked,
    Other,
}

fn role(event: &TimelineEvent, rules: &RoomVersionRules) -> Role {
    if event.kind.is_utd() {
        return Role::Locked;
    }
    let Ok(parsed) = event.kind.raw().deserialize() else {
        return Role::Other;
    };
    if let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(deletion)) =
        &parsed
    {
        return match deletion.redacts(&rules.redaction) {
            Some(of) => Role::Deletion { of: of.to_owned() },
            None => Role::Other,
        };
    }
    // In an encrypted room, what the server deleted is left as an encrypted event
    // with nothing in it: no ciphertext to decrypt, and no telling what it was.
    if let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(
        SyncMessageLikeEvent::Redacted(deleted),
    )) = &parsed
    {
        return Role::Deleted {
            id: deleted.event_id.clone(),
        };
    }
    let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(message)) = parsed
    else {
        return Role::Other;
    };
    let message = match message {
        SyncRoomMessageEvent::Original(message) => message,
        SyncRoomMessageEvent::Redacted(deleted) => {
            return Role::Deleted {
                id: deleted.event_id,
            };
        }
    };
    let id = message.event_id;
    if let Some(Relation::Replacement(replacement)) = message.content.relates_to {
        return Role::Edit {
            id,
            of: replacement.event_id,
        };
    }
    // Or the edit a server holds among its relations, which may make a text a file:
    // checked with the others when the messages are made.
    let bundled = message
        .unsigned
        .relations
        .replace
        .as_deref()
        .and_then(|edit| {
            let Some(Relation::Replacement(replacement)) = &edit.content.relates_to else {
                return None;
            };
            Some(&replacement.new_content.msgtype)
        });
    let media = is_media(&message.content.msgtype) || bundled.is_some_and(is_media);
    Role::Message { id, media }
}

/// Whether a message of this type may be an entry: a picture, a video, a file or
/// a sound file. A voice message is talk, not something shared.
fn is_media(msgtype: &MessageType) -> bool {
    matches!(
        msgtype,
        MessageType::Image(_) | MessageType::Video(_) | MessageType::File(_)
    ) || matches!(msgtype, MessageType::Audio(audio) if audio.voice.is_none())
}

/// What a page (or the late decryption) brought: messages to list, by their event,
/// newest first, and events of messages that are no entries.
#[derive(Default)]
struct Sorted {
    messages: Vec<OwnedEventId>,
    listed: HashSet<OwnedEventId>,
    gone: Vec<String>,
}

impl Sorted {
    fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.gone.is_empty()
    }

    fn list(&mut self, id: OwnedEventId) {
        if self.listed.insert(id.clone()) {
            self.messages.push(id);
        }
    }

    /// `id` is no entry: listed on this page, it is not any more.
    fn unlist(&mut self, id: &OwnedEventId) {
        if self.listed.remove(id) {
            self.messages.retain(|listed| listed != id);
        }
        self.gone.push(id.to_string());
    }
}

/// What a walk knows so far.
struct Walker {
    rules: RoomVersionRules,
    /// Events of this walk that count towards its bound, as an archive counts them.
    counted: usize,
    /// Every event this walk was handed, also one handed twice.
    raw: usize,
    /// What this walk and the walks before it learned.
    learned: Learned,
    /// The events of the page looked at last.
    last_page: Vec<OwnedEventId>,
    /// The messages this walk listed, kept for an edit that is decrypted late.
    messages: HashMap<OwnedEventId, TimelineEvent>,
    /// Not decrypted while paging, with their places: tried once more at the end.
    locked: Vec<(u64, TimelineEvent)>,
    /// The events of `locked`.
    locked_ids: HashSet<OwnedEventId>,
}

impl Walker {
    /// A walk that goes on with what `memory` says, on a copy of its own.
    fn new(rules: RoomVersionRules, memory: Option<WalkMemory>) -> Self {
        let learned: Learned = memory
            .map(|memory| Arc::unwrap_or_clone(memory.0))
            .unwrap_or_default();
        Self {
            rules,
            counted: 0,
            raw: 0,
            // Until a page comes, the page looked at last is the last walk's: a walk
            // whose first page cannot be loaded hands it on as it was.
            last_page: learned.seen.iter().cloned().collect(),
            learned,
            messages: HashMap::new(),
            locked: Vec::new(),
            locked_ids: HashSet::new(),
        }
    }

    /// Takes an event of a page, once however often pages bring it. True if it was
    /// not seen before.
    fn take(&mut self, event: TimelineEvent, sorted: &mut Sorted) -> bool {
        self.raw += 1;
        let id = event.event_id().map(ToOwned::to_owned);
        if let Some(id) = &id {
            self.last_page.push(id.clone());
            if !self.learned.seen.insert(id.clone()) {
                return false;
            }
        }
        if archive::is_counted_event(&event, &self.rules) {
            self.counted += 1;
        }
        let place = self.learned.next_place;
        self.learned.next_place += 1;
        self.sort(place, id, event, sorted);
        true
    }

    /// Files `event`, the one at `place`, by what it is to the gallery.
    fn sort(
        &mut self,
        place: u64,
        id: Option<OwnedEventId>,
        event: TimelineEvent,
        sorted: &mut Sorted,
    ) {
        match role(&event, &self.rules) {
            Role::Locked => {
                self.locked_ids.extend(id);
                self.locked.push((place, event));
            }
            Role::Deletion { of } => self.delete(of, sorted),
            Role::Deleted { id } => {
                self.learned.deleted.remove(&id);
                // It may be an edit whose message is not reached yet, and that may
                // still hold it: whether its deletion came first, comes later (a
                // server's pages in another order) or is not reached at all.
                self.learned.keep_redacted(id.clone());
                self.drop_deleted(&id, sorted);
            }
            Role::Edit { id, of } => {
                if self.learned.deleted.remove(&id) {
                    // Known as deleted until its message is passed: the message may
                    // hold it among its relations.
                    self.learned.deleted_edits.insert(id, of);
                    return;
                }
                if self.learned.deleted.contains(&of) {
                    return;
                }
                let event = Arc::new(event);
                self.learned
                    .keep_edit(of.clone(), KeptEdit { place, id, event });
                // Only a late decryption brings an edit after its message.
                if self.messages.contains_key(&of) {
                    sorted.list(of);
                }
            }
            Role::Message { id, media } => {
                if self.learned.deleted.remove(&id) {
                    self.forget(&id);
                    sorted.unlist(&id);
                } else if media || self.learned.edits.contains_key(&id) {
                    self.messages.insert(id.clone(), event);
                    sorted.list(id);
                }
            }
            Role::Other => {
                // Passed: a deletion of it is of no use any more.
                if let Some(id) = id {
                    self.learned.deleted.remove(&id);
                }
            }
        }
    }

    /// The deletion of event `of`: an entry of it goes at once, also one the app
    /// holds; a message of it found later is left out.
    fn delete(&mut self, of: OwnedEventId, sorted: &mut Sorted) {
        let message = self.drop_deleted(&of, sorted);
        if self.learned.deleted_count() >= KEPT_DELETED {
            return;
        }
        match message {
            Some(message) => {
                self.learned.deleted_edits.insert(of, message);
            }
            // Passed already (a deletion that comes after its event): it is not
            // reached again, unless it is tried once more at the end, not decrypted
            // yet.
            None if self.learned.seen.contains(&of) && !self.locked_ids.contains(&of) => {}
            None => {
                self.learned.deleted.insert(of);
            }
        }
    }

    /// Event `id` was deleted. An entry of it goes, also one the app holds; an edit
    /// of it no longer changes its message, which is listed again if it was. Returns
    /// that message for an edit.
    fn drop_deleted(&mut self, id: &OwnedEventId, sorted: &mut Sorted) -> Option<OwnedEventId> {
        let Some(message) = self.learned.edit_of.remove(id) else {
            self.forget(id);
            sorted.unlist(id);
            return None;
        };
        if let Some(edits) = self.learned.edits.get_mut(&message) {
            edits.retain(|edit| edit.id != *id);
            if edits.is_empty() {
                self.learned.edits.remove(&message);
            }
        }
        if self.messages.contains_key(&message) {
            sorted.list(message.clone());
        }
        Some(message)
    }

    /// Message `id` is no entry any more: what was kept for it goes.
    fn forget(&mut self, id: &OwnedEventId) {
        self.messages.remove(id);
        self.learned.drop_edits(id);
    }

    /// After a page: what is of no more use goes. A message listed by now needs to
    /// be kept only while an edit of it may still be decrypted, and the edits of a
    /// message passed only for one that is kept or still locked.
    fn tidy(&mut self) {
        if self.locked.is_empty() {
            // An edit is newer than its message, so came before it: none of a message
            // listed by now can be decrypted late.
            self.messages.clear();
        }
        let passed: Vec<OwnedEventId> = self
            .learned
            .edits
            .keys()
            .filter(|of| {
                self.learned.seen.contains(*of)
                    && !self.messages.contains_key(*of)
                    && !self.locked_ids.contains(*of)
            })
            .cloned()
            .collect();
        for of in &passed {
            self.learned.drop_edits(of);
        }
        // Those of a message passed are left now only while it is listed or not
        // decrypted yet: they are needed when what is locked is tried again.
        let (messages, locked_ids) = (&self.messages, &self.locked_ids);
        self.learned.cap_edited(WALK_EDITED, |of| {
            messages.contains_key(of) || locked_ids.contains(of)
        });
        let Learned {
            seen,
            deleted_edits,
            ..
        } = &mut self.learned;
        deleted_edits.retain(|_, of| {
            !seen.contains(of) || messages.contains_key(of) || locked_ids.contains(of)
        });
    }

    /// The entries that the messages `sorted` lists make, newest first, and the
    /// events of those that make none.
    async fn entries(
        &self,
        source: &mut impl Source,
        sorted: Sorted,
        zone: &Zone,
        yielder: &mut Yielder,
    ) -> (Vec<Item>, Vec<String>) {
        let Sorted {
            messages, mut gone, ..
        } = sorted;
        if messages.is_empty() {
            return (Vec::new(), gone);
        }
        // Oldest first, each message followed by its edits in the order they were
        // made, which is by their place in the room, not by when they were decrypted.
        let mut raw = Vec::new();
        for id in messages.iter().rev() {
            let Some(message) = self.messages.get(id) else {
                continue;
            };
            if let Some(deletion) = self.deleted_bundled_edit(message) {
                raw.push(deletion);
            }
            raw.push(message.clone());
            if let Some(edits) = self.learned.edits.get(id) {
                let mut edits: Vec<&KeptEdit> = edits.iter().collect();
                edits.sort_unstable_by_key(|edit| std::cmp::Reverse(edit.place));
                raw.extend(edits.into_iter().map(|edit| (*edit.event).clone()));
            }
        }
        let now = source.now();
        let made = source.messages(raw, yielder).await;
        let mut found: Vec<Item> = made
            .iter()
            .rev()
            .filter_map(|message| Item::of(message, zone, &now))
            .collect();
        found.dedup_by(|a, b| a.id == b.id);
        let listed: HashSet<&str> = found.iter().map(|item| item.id.as_str()).collect();
        for id in &messages {
            if !listed.contains(id.as_str()) {
                gone.push(id.to_string());
            }
        }
        (found, gone)
    }

    /// For a message that holds among its relations an edit that was deleted (a
    /// server may leave it there): that edit's deletion, for the messages to be made
    /// without it.
    fn deleted_bundled_edit(&self, message: &TimelineEvent) -> Option<TimelineEvent> {
        #[derive(serde::Deserialize)]
        struct Unsigned {
            #[serde(rename = "m.relations")]
            relations: Option<Relations>,
        }
        #[derive(serde::Deserialize)]
        struct Relations {
            #[serde(rename = "m.replace")]
            replace: Option<Replace>,
        }
        #[derive(serde::Deserialize)]
        struct Replace {
            event_id: OwnedEventId,
        }
        let unsigned: Unsigned = message.kind.raw().get_field("unsigned").ok()??;
        let edit = unsigned.relations?.replace?.event_id;
        if !self.learned.edit_deleted(&edit) {
            return None;
        }
        let sender = message
            .kind
            .raw()
            .get_field::<OwnedUserId>("sender")
            .ok()??;
        let deletion = serde_json::json!({
            "type": "m.room.redaction",
            // An event of its own, as an event's ID is written.
            "event_id": format!("$deleted.{}", edit.as_str().trim_start_matches('$')),
            "sender": sender,
            "origin_server_ts": 0,
            "redacts": edit,
            "content": { "redacts": edit },
        });
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(deletion).ok()?;
        Some(TimelineEvent::from_plaintext(raw))
    }

    /// Tries the events that could not be decrypted while paging once more, one
    /// attempt per key, and tells what those that could be now bring. Returns those
    /// that still cannot be.
    async fn retry_locked(
        &mut self,
        source: &mut impl Source,
        zone: &Zone,
        yielder: &mut Yielder,
        tell: &mut impl FnMut(Vec<Item>, Vec<String>, usize),
    ) -> HashSet<OwnedEventId> {
        let locked = std::mem::take(&mut self.locked);
        if locked.is_empty() {
            return HashSet::new();
        }
        // Oldest first, as the retry wants them: its first try of a key is with the
        // newest event of it.
        let (places, mut events): (Vec<u64>, Vec<TimelineEvent>) = locked.into_iter().rev().unzip();
        source.retry(&mut events, yielder).await;
        let mut sorted = Sorted::default();
        let mut still = HashSet::new();
        for (at, (place, event)) in places.into_iter().zip(events).rev().enumerate() {
            if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            let id = event.event_id().map(ToOwned::to_owned);
            if event.kind.is_utd() {
                still.extend(id);
            } else {
                self.sort(place, id, event, &mut sorted);
            }
        }
        // Not before: a deletion decrypted here still counts for an event of them
        // decrypted after it.
        self.locked_ids.clear();
        if !sorted.is_empty() {
            let (found, gone) = self.entries(source, sorted, zone, yielder).await;
            tell(found, gone, self.counted);
        }
        still
    }

    /// What the next walk needs: the last page's events (but those still locked: the
    /// next walk may see them decrypted), the edits of messages not passed by now (the
    /// next walk looks at older events only), of up to [`KEPT_EDITED`] messages, and
    /// the deletions of events not passed.
    fn memory(self, still_locked: &HashSet<OwnedEventId>) -> WalkMemory {
        let mut learned = self.learned;
        let passed: Vec<OwnedEventId> = learned
            .edits
            .keys()
            .filter(|of| learned.seen.contains(*of))
            .cloned()
            .collect();
        for of in &passed {
            learned.drop_edits(of);
        }
        learned.cap_edited(KEPT_EDITED, |_| false);
        let Learned {
            seen,
            deleted_edits,
            ..
        } = &mut learned;
        deleted_edits.retain(|_, of| !seen.contains(of));
        learned.seen = self
            .last_page
            .into_iter()
            .filter(|id| !still_locked.contains(id))
            .collect();
        WalkMemory(Arc::new(learned))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use matrix_sdk::deserialized_responses::{UnableToDecryptInfo, UnableToDecryptReason};
    use matrix_sdk::ruma::events::AnySyncTimelineEvent;
    use matrix_sdk::ruma::serde::Raw;
    use matrix_sdk::ruma::{RoomVersionId, user_id};
    use serde_json::{Value, json};

    use super::*;
    use crate::gallery::Kind;

    const AT: u64 = 1_796_731_200_000;
    const ERIN: &str = "@erin:example.org";

    fn rules() -> RoomVersionRules {
        RoomVersionId::V11.rules().unwrap()
    }

    fn event(value: Value) -> TimelineEvent {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(value).unwrap();
        TimelineEvent::from_plaintext(raw)
    }

    fn media(id: &str, at: u64, msgtype: &str, name: &str) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {
                "msgtype": msgtype,
                "body": name,
                "url": format!("mxc://example.org/{name}"),
            }
        }))
    }

    fn text(id: &str, at: u64) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": { "msgtype": "m.text", "body": "hello" }
        }))
    }

    fn edit(id: &str, at: u64, of: &str, name: &str) -> TimelineEvent {
        event(edit_json(id, at, of, name, ERIN))
    }

    fn edit_json(id: &str, at: u64, of: &str, name: &str, sender: &str) -> Value {
        json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": sender,
            "origin_server_ts": at,
            "content": {
                "msgtype": "m.file",
                "body": format!("* {name}"),
                "url": format!("mxc://example.org/{name}"),
                "m.new_content": {
                    "msgtype": "m.file",
                    "body": name,
                    "url": format!("mxc://example.org/{name}"),
                },
                "m.relates_to": { "rel_type": "m.replace", "event_id": of }
            }
        })
    }

    fn deletion(id: &str, at: u64, of: &str) -> TimelineEvent {
        event(deletion_json(id, at, of))
    }

    fn deletion_json(id: &str, at: u64, of: &str) -> Value {
        json!({
            "type": "m.room.redaction",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "redacts": of,
            "content": { "redacts": of }
        })
    }

    /// A message the server deleted already, by deletion `by`: nothing of it is left.
    fn deleted_message(id: &str, at: u64, by: &str) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {},
            "unsigned": { "redacted_because": deletion_json(by, at + 1, id) }
        }))
    }

    /// An encrypted message the server deleted already, by deletion `by`: an
    /// encrypted event with nothing in it.
    fn deleted_encrypted(id: &str, at: u64, by: &str) -> TimelineEvent {
        event(json!({
            "type": "m.room.encrypted",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {},
            "unsigned": { "redacted_because": deletion_json(by, at + 1, id) }
        }))
    }

    /// File message `id` ("first.pdf") as a server hands it out holding its edit
    /// `edit` ("renamed.pdf") among its relations.
    fn bundling(id: &str, at: u64, edit: &str) -> TimelineEvent {
        let mut message = json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {
                "msgtype": "m.file",
                "body": "first.pdf",
                "url": "mxc://example.org/first.pdf",
            },
        });
        message["unsigned"] = json!({
            "m.relations": { "m.replace": edit_json(edit, at + 1, id, "renamed.pdf", ERIN) }
        });
        event(message)
    }

    /// A message that could not be decrypted, of key `session`.
    fn locked(id: &str, at: u64, session: &str) -> TimelineEvent {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "key",
                "device_id": "DEV",
                "session_id": session
            }
        }))
        .unwrap();
        TimelineEvent::from_utd(
            raw,
            UnableToDecryptInfo {
                session_id: Some(session.to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        )
    }

    fn voice(id: &str, at: u64) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {
                "msgtype": "m.audio",
                "body": "Voice message",
                "url": "mxc://example.org/voice.ogg",
                "org.matrix.msc3245.voice": {}
            }
        }))
    }

    fn sticker(id: &str, at: u64) -> TimelineEvent {
        event(json!({
            "type": "m.sticker",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": { "body": "wave", "url": "mxc://example.org/wave", "info": {} }
        }))
    }

    /// Pages as a test lays them out, newest first; `None` for one that fails.
    struct Pages {
        pages: VecDeque<Option<Page>>,
        asked: Vec<Option<String>>,
        /// What the locked events decrypt to, by event, once their key is here.
        keys: HashMap<String, TimelineEvent>,
        /// Decryption attempts made.
        tries: usize,
    }

    /// Decrypts with [`Pages::keys`], counting the attempts.
    struct Keys<'a> {
        keys: &'a HashMap<String, TimelineEvent>,
        tries: &'a mut usize,
    }

    impl archive::UtdDecrypter for Keys<'_> {
        async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent> {
            *self.tries += 1;
            self.keys.get(event.event_id()?.as_str()).cloned()
        }
    }

    impl Pages {
        fn new(pages: Vec<(Vec<TimelineEvent>, Option<&str>)>) -> Self {
            Self {
                pages: pages
                    .into_iter()
                    .map(|(chunk, end)| {
                        Some(Page {
                            chunk,
                            end: end.map(str::to_owned),
                        })
                    })
                    .collect(),
                asked: Vec::new(),
                keys: HashMap::new(),
                tries: 0,
            }
        }
    }

    impl Source for Pages {
        async fn page(&mut self, from: Option<String>) -> Option<Page> {
            self.asked.push(from);
            self.pages.pop_front().flatten()
        }

        async fn messages(
            &mut self,
            raw: Vec<TimelineEvent>,
            yielder: &mut Yielder,
        ) -> Vec<Message> {
            let now = self.now();
            archive::messages_from(
                raw,
                &rules(),
                None,
                user_id!("@me:example.org"),
                &HashSet::new(),
                &now,
                &mut Profiles::default(),
                yielder,
            )
            .await
        }

        async fn retry(&mut self, events: &mut [TimelineEvent], yielder: &mut Yielder) {
            let all = (0..events.len()).collect();
            let mut keys = Keys {
                keys: &self.keys,
                tries: &mut self.tries,
            };
            archive::decrypt_utd_indices_with(events, all, yielder, &mut keys).await;
        }

        fn now(&self) -> ZonedDateTime {
            Zone::UTC.at_millis(AT).unwrap()
        }
    }

    /// What every page told, where the walk ended, and what it learned.
    struct Told {
        found: Vec<Vec<(String, Kind, String)>>,
        gone: Vec<String>,
        looked: Vec<usize>,
        end: GalleryEnd,
        memory: WalkMemory,
    }

    async fn walked(source: &mut Pages, most: usize) -> Told {
        walked_on(source, most, None, None).await
    }

    /// A walk that goes on from `from` with what `memory` says.
    async fn walked_on(
        source: &mut Pages,
        most: usize,
        from: Option<&str>,
        memory: Option<WalkMemory>,
    ) -> Told {
        let mut found = Vec::new();
        let mut gone = Vec::new();
        let mut looked = Vec::new();
        let (end, memory) = walk(
            source,
            rules(),
            from.map(str::to_owned),
            most,
            memory,
            &Zone::UTC,
            |items, lost, count| {
                found.push(
                    items
                        .into_iter()
                        .map(|item| (item.id, item.kind, item.name))
                        .collect(),
                );
                gone.extend(lost);
                looked.push(count);
            },
        )
        .await;
        Told {
            found,
            gone,
            looked,
            end,
            memory,
        }
    }

    fn ids(told: &Told) -> Vec<Vec<&str>> {
        told.found
            .iter()
            .map(|page| page.iter().map(|(id, _, _)| id.as_str()).collect())
            .collect()
    }

    #[tokio::test]
    async fn pictures_videos_and_files_are_found_page_by_page_newest_first() {
        let mut source = Pages::new(vec![
            (
                vec![
                    media("$f", AT - 1, "m.file", "doc.pdf"),
                    text("$t", AT - 2),
                    media("$v", AT - 3, "m.video", "clip.mp4"),
                ],
                Some("t1"),
            ),
            (
                vec![
                    sticker("$s", AT - 4),
                    media("$a", AT - 5, "m.audio", "song.ogg"),
                    media("$p", AT - 6, "m.image", "cat.png"),
                ],
                None,
            ),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$f", "$v"], vec!["$a", "$p"]]);
        let kinds: Vec<Kind> = told
            .found
            .concat()
            .iter()
            .map(|(_, kind, _)| *kind)
            .collect();
        assert_eq!(kinds, [Kind::File, Kind::Video, Kind::File, Kind::Picture]);
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: None,
                from: None
            },
            "the room's start"
        );
        assert_eq!(source.asked, [None, Some("t1".to_owned())]);
        assert_eq!(told.looked, [3, 6]);
    }

    #[tokio::test]
    async fn a_message_is_listed_with_its_newest_edit() {
        let mut source = Pages::new(vec![
            (
                vec![
                    edit("$e2", AT - 1, "$f", "third.pdf"),
                    edit("$e1", AT - 2, "$f", "second.pdf"),
                ],
                Some("t1"),
            ),
            (vec![media("$f", AT - 3, "m.file", "first.pdf")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found[1],
            [("$f".to_owned(), Kind::File, "third.pdf".to_owned())]
        );
        // The edits count as an archive counts them: not at all.
        assert_eq!(told.looked, [0, 1]);
    }

    #[tokio::test]
    async fn a_deleted_message_and_a_deleted_edit_drop_out() {
        let mut source = Pages::new(vec![
            (
                vec![
                    deletion("$d1", AT - 1, "$p"),
                    deletion("$d2", AT - 2, "$e"),
                    edit("$e", AT - 3, "$f", "renamed.pdf"),
                ],
                Some("t1"),
            ),
            (
                vec![
                    media("$p", AT - 4, "m.image", "gone.png"),
                    media("$f", AT - 5, "m.file", "kept.pdf"),
                ],
                None,
            ),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found[1],
            [("$f".to_owned(), Kind::File, "kept.pdf".to_owned())]
        );
        // A held copy of it drops out too, at once.
        assert_eq!(told.gone.first().map(String::as_str), Some("$p"));
    }

    /// The first walk stops between an edit and its message; the one that goes on
    /// lists the message as edited, and the edit is not kept beyond that.
    #[tokio::test]
    async fn a_walk_that_goes_on_knows_the_edits_the_walk_before_saw() {
        let mut first = Pages::new(vec![(
            vec![edit("$e", AT - 1, "$f", "renamed.pdf"), text("$t", AT - 2)],
            Some("t1"),
        )]);
        let told = walked(&mut first, 1).await;
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::Limit),
                from: Some("t1".to_owned())
            }
        );
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 2, edited: 1, deleted: 0 }"
        );
        let second = || {
            Pages::new(vec![(
                vec![media("$f", AT - 3, "m.file", "first.pdf")],
                None,
            )])
        };
        let mut source = second();
        let on = walked_on(&mut source, 1, Some("t1"), Some(told.memory.clone())).await;
        assert_eq!(source.asked, [Some("t1".to_owned())]);
        assert_eq!(
            on.found,
            [vec![(
                "$f".to_owned(),
                Kind::File,
                "renamed.pdf".to_owned()
            )]]
        );
        assert_eq!(
            format!("{:?}", on.memory),
            "WalkMemory { seen: 1, edited: 0, deleted: 0 }",
            "the last page's events; the edit of a message passed is of no use any more"
        );
        // What it went on with is as it was: a walk stopped half-way and asked again
        // from the same place learns it all again.
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 2, edited: 1, deleted: 0 }"
        );
        // Without it, the message would be listed as it was first sent.
        let fresh = walked_on(&mut second(), 1, Some("t1"), None).await;
        assert_eq!(
            fresh.found,
            [vec![("$f".to_owned(), Kind::File, "first.pdf".to_owned())]]
        );
    }

    /// A deletion seen before the pause hides its message after it, for a server
    /// that still hands out the message as it was.
    #[tokio::test]
    async fn a_walk_that_goes_on_knows_what_the_walk_before_saw_deleted() {
        let mut first = Pages::new(vec![(
            vec![deletion("$d", AT - 1, "$p"), text("$t", AT - 2)],
            Some("t1"),
        )]);
        let told = walked(&mut first, 1).await;
        assert_eq!(told.end.cut, Some(Cut::Limit));
        let mut second = Pages::new(vec![(
            vec![
                media("$p", AT - 3, "m.image", "gone.png"),
                media("$q", AT - 4, "m.image", "kept.png"),
            ],
            None,
        )]);
        let on = walked_on(&mut second, 1, Some("t1"), Some(told.memory)).await;
        assert_eq!(ids(&on), [vec!["$q"]]);
        assert_eq!(on.gone, ["$p"]);
    }

    #[tokio::test]
    async fn an_event_that_two_pages_bring_is_listed_once() {
        let mut source = Pages::new(vec![
            (
                vec![
                    media("$b", AT - 1, "m.image", "b.png"),
                    media("$a", AT - 2, "m.image", "a.png"),
                ],
                Some("t1"),
            ),
            (vec![media("$a", AT - 2, "m.image", "a.png")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$b", "$a"], vec![]]);
        assert_eq!(told.looked, [2, 2]);
    }

    #[tokio::test]
    async fn a_walk_stops_at_its_bound_where_the_next_one_goes_on() {
        let page = |from: u64| -> Vec<TimelineEvent> {
            (0..4)
                .map(|n| text(&format!("$t{}", from + n), AT - from - n))
                .collect()
        };
        let mut source = Pages::new(vec![
            (page(0), Some("t1")),
            (page(4), Some("t2")),
            (page(8), Some("t3")),
        ]);
        let told = walked(&mut source, 6).await;
        assert_eq!(told.looked, [4, 8], "whole pages, up to the bound");
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::Limit),
                from: Some("t2".to_owned())
            }
        );
    }

    #[tokio::test]
    async fn a_page_that_cannot_be_loaded_ends_the_walk_where_it_was() {
        let mut source = Pages::new(vec![(
            vec![media("$p", AT - 1, "m.image", "cat.png")],
            Some("t1"),
        )]);
        source.pages.push_back(None);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$p"]]);
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from: Some("t1".to_owned())
            }
        );
    }

    #[tokio::test]
    async fn a_server_that_names_the_same_place_again_is_stuck() {
        let mut source = Pages::new(vec![
            (vec![text("$a", AT - 1)], Some("t1")),
            (vec![text("$b", AT - 2)], Some("t1")),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(told.end.cut, Some(Cut::LoadFailed));
    }

    /// A server whose pages bring the same events again and again, each with a new
    /// place, ends the walk where it was.
    #[tokio::test]
    async fn pages_that_bring_nothing_new_end_the_walk_where_it_was() {
        let same = || {
            vec![
                media("$p", AT - 1, "m.image", "cat.png"),
                text("$t", AT - 2),
            ]
        };
        let mut pages = vec![(same(), Some("t0".to_owned()))];
        for n in 1..=MAX_EMPTY_PAGES + 5 {
            pages.push((same(), Some(format!("t{n}"))));
        }
        let mut source = Pages::new(
            pages
                .iter()
                .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
                .collect(),
        );
        let told = walked(&mut source, 5_000).await;
        assert_eq!(source.asked.len(), 1 + MAX_EMPTY_PAGES);
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from: Some(format!("t{}", MAX_EMPTY_PAGES - 1)),
            },
            "where the last page was asked for"
        );
        assert_eq!(ids(&told)[0], ["$p"]);
        assert!(told.found[1..].iter().all(Vec::is_empty));
    }

    /// Places that go round (t1, t2, t1, ...) end the walk too.
    #[tokio::test]
    async fn places_that_go_round_end_the_walk() {
        let first = || vec![media("$a", AT - 1, "m.image", "a.png")];
        let second = || vec![media("$b", AT - 2, "m.image", "b.png")];
        let mut pages = Vec::new();
        for _ in 0..MAX_EMPTY_PAGES {
            pages.push((first(), Some("t1")));
            pages.push((second(), Some("t2")));
        }
        let mut source = Pages::new(pages);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(told.end.cut, Some(Cut::LoadFailed));
        assert_eq!(source.asked.len(), 2 + MAX_EMPTY_PAGES);
        assert_eq!(ids(&told).concat(), ["$a", "$b"]);
    }

    #[tokio::test]
    async fn empty_pages_end_the_walk() {
        let pages: Vec<(Vec<TimelineEvent>, Option<String>)> = (0..MAX_EMPTY_PAGES + 5)
            .map(|n| (Vec::new(), Some(format!("t{n}"))))
            .collect();
        let mut source = Pages::new(
            pages
                .iter()
                .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
                .collect(),
        );
        let told = walked(&mut source, 5_000).await;
        assert_eq!(source.asked.len(), MAX_EMPTY_PAGES);
        assert_eq!(told.end.cut, Some(Cut::LoadFailed));
    }

    /// Pages that each bring something new but nothing that counts (here edits of
    /// messages that never come) end the walk after [`MAX_PAGES`], where it can go on.
    #[tokio::test]
    async fn a_walk_asks_for_so_many_pages_at_most() {
        let pages: Vec<(Vec<TimelineEvent>, Option<String>)> = (0..MAX_PAGES + 5)
            .map(|n| {
                let edit = edit(&format!("$e{n}"), AT - 1, &format!("$none{n}"), "x.pdf");
                (vec![edit], Some(format!("t{n}")))
            })
            .collect();
        let mut source = Pages::new(
            pages
                .iter()
                .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
                .collect(),
        );
        let told = walked(&mut source, 5_000).await;
        assert_eq!(source.asked.len(), MAX_PAGES);
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::Limit),
                from: Some(format!("t{}", MAX_PAGES - 1)),
            }
        );
        assert_eq!(told.looked.last(), Some(&0));
        // Edits of messages that never come (or forged ones) are kept for so many
        // messages at most, fewer still for the next walk.
        assert_eq!(
            format!("{:?}", told.memory),
            format!("WalkMemory {{ seen: 1, edited: {KEPT_EDITED}, deleted: 0 }}")
        );
    }

    /// Events handed out again and again without an ID are new each time: the walk
    /// ends after [`MAX_RAW_EVENTS`] of them all the same.
    #[tokio::test]
    async fn a_walk_looks_at_so_many_events_at_most() {
        let nameless = event(json!({
            "type": "m.room.message",
            "sender": ERIN,
            "origin_server_ts": AT,
            "content": { "msgtype": "m.text", "body": "hello" }
        }));
        let per_page = 1_000;
        let pages: Vec<(Vec<TimelineEvent>, Option<String>)> = (0..MAX_RAW_EVENTS / per_page + 5)
            .map(|n| (vec![nameless.clone(); per_page], Some(format!("t{n}"))))
            .collect();
        let mut source = Pages::new(
            pages
                .iter()
                .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
                .collect(),
        );
        let told = walked(&mut source, 5_000_000).await;
        assert_eq!(source.asked.len(), MAX_RAW_EVENTS / per_page);
        assert_eq!(told.end.cut, Some(Cut::Limit));
    }

    /// A message the server deleted already comes without content: an entry the app
    /// holds of it goes, and so do the edits waiting for it. It is kept as one the
    /// server deleted: nothing tells it from an edit.
    #[tokio::test]
    async fn a_message_the_server_deleted_drops_out() {
        let mut source = Pages::new(vec![
            (vec![edit("$e", AT - 1, "$p", "renamed.png")], Some("t1")),
            (vec![deleted_message("$p", AT - 3, "$d")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(told.gone, ["$p"]);
        assert!(told.found.concat().is_empty());
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 1, edited: 0, deleted: 1 }"
        );
    }

    /// A deletion that comes after its message (decrypted late, or a server's pages in
    /// another order) still drops the entry, at once.
    #[tokio::test]
    async fn a_deletion_after_its_message_drops_the_entry() {
        let mut source = Pages::new(vec![
            (vec![media("$p", AT - 2, "m.image", "cat.png")], Some("t1")),
            (vec![deletion("$d", AT - 1, "$p")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$p"], vec![]]);
        assert_eq!(told.gone, ["$p"]);
    }

    /// The newest edit wins by its place in the room, also when it is decrypted only
    /// at the end of the walk, after an older one.
    #[tokio::test]
    async fn an_edit_decrypted_late_still_wins_over_an_older_one() {
        let mut source = Pages::new(vec![
            (
                vec![
                    locked("$e2", AT - 1, "s1"),
                    edit("$e1", AT - 2, "$f", "second.pdf"),
                ],
                Some("t1"),
            ),
            (vec![media("$f", AT - 3, "m.file", "first.pdf")], None),
        ]);
        source
            .keys
            .insert("$e2".to_owned(), edit("$e2", AT - 1, "$f", "third.pdf"));
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found[1],
            [("$f".to_owned(), Kind::File, "second.pdf".to_owned())],
            "while paging"
        );
        assert_eq!(
            told.found.last().unwrap(),
            &[("$f".to_owned(), Kind::File, "third.pdf".to_owned())],
            "after the late decryption"
        );
    }

    /// What could not be decrypted is tried once more at the end, one attempt per key
    /// first: the rest of a key's events only if it came.
    #[tokio::test]
    async fn locked_messages_are_tried_again_once_per_key() {
        let mut source = Pages::new(vec![(
            vec![
                locked("$a3", AT - 1, "here"),
                locked("$b2", AT - 2, "missing"),
                locked("$a2", AT - 3, "here"),
                locked("$b1", AT - 4, "missing"),
                locked("$a1", AT - 5, "here"),
            ],
            None,
        )]);
        for (id, name) in [("$a1", "one.png"), ("$a2", "two.png"), ("$a3", "three.png")] {
            source
                .keys
                .insert(id.to_owned(), media(id, AT, "m.image", name));
        }
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            source.tries,
            3 + 1,
            "the key that came: all; the other: once"
        );
        assert_eq!(ids(&told), [vec![], vec!["$a3", "$a2", "$a1"]]);
    }

    /// An event that stays locked on the last page is not in the memory: the next
    /// walk, whose first page may bring it again, lists it if it can be read by then.
    #[tokio::test]
    async fn an_event_that_stays_locked_is_looked_at_again() {
        let mut first = Pages::new(vec![(
            vec![text("$t", AT - 1), locked("$p", AT - 2, "s1")],
            Some("t1"),
        )]);
        let told = walked(&mut first, 1).await;
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 1, edited: 0, deleted: 0 }"
        );
        let mut second = Pages::new(vec![(
            vec![media("$p", AT - 2, "m.image", "cat.png")],
            None,
        )]);
        let on = walked_on(&mut second, 5_000, Some("t1"), Some(told.memory)).await;
        assert_eq!(ids(&on), [vec!["$p"]]);
    }

    /// Another sender cannot rename someone's file by editing it.
    #[tokio::test]
    async fn an_edit_by_someone_else_is_left_out() {
        let mut source = Pages::new(vec![
            (
                vec![event(edit_json(
                    "$e",
                    AT - 1,
                    "$f",
                    "forged.pdf",
                    "@mallory:example.org",
                ))],
                Some("t1"),
            ),
            (vec![media("$f", AT - 3, "m.file", "real.pdf")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found[1],
            [("$f".to_owned(), Kind::File, "real.pdf".to_owned())]
        );
    }

    /// A voice message is talk, not something shared; other sound files are files.
    #[tokio::test]
    async fn voice_messages_are_left_out() {
        let mut source = Pages::new(vec![(
            vec![
                voice("$v", AT - 1),
                media("$s", AT - 2, "m.audio", "song.ogg"),
            ],
            None,
        )]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$s"]]);
    }

    /// A server may still hold an edit that was deleted among its message's
    /// relations: the message is listed without it.
    #[tokio::test]
    async fn a_deleted_edit_the_server_still_bundles_is_left_out() {
        let bundled = |deleted: bool| {
            let mut pages = Vec::new();
            if deleted {
                pages.push((vec![deletion("$d", AT - 1, "$e")], Some("t1")));
            }
            let mut message = json!({
                "type": "m.room.message",
                "event_id": "$f",
                "sender": ERIN,
                "origin_server_ts": AT - 3,
                "content": {
                    "msgtype": "m.file",
                    "body": "first.pdf",
                    "url": "mxc://example.org/first.pdf",
                },
            });
            message["unsigned"] = json!({
                "m.relations": { "m.replace": edit_json("$e", AT - 2, "$f", "renamed.pdf", ERIN) }
            });
            pages.push((vec![event(message)], None));
            Pages::new(pages)
        };
        let names = |told: &Told| -> Vec<String> {
            told.found
                .concat()
                .into_iter()
                .map(|(_, _, name)| name)
                .collect()
        };
        let kept = walked(&mut bundled(false), 5_000).await;
        assert_eq!(names(&kept), ["renamed.pdf"], "a bundled edit counts");
        let deleted = walked(&mut bundled(true), 5_000).await;
        assert_eq!(names(&deleted), ["first.pdf"]);
    }

    /// A text that the edit a server holds among its relations made a file is
    /// listed as that file.
    #[tokio::test]
    async fn a_text_a_bundled_edit_made_a_file_is_listed() {
        let mut message = json!({
            "type": "m.room.message",
            "event_id": "$t",
            "sender": ERIN,
            "origin_server_ts": AT - 3,
            "content": { "msgtype": "m.text", "body": "the report follows" },
        });
        message["unsigned"] = json!({
            "m.relations": { "m.replace": edit_json("$e", AT - 2, "$t", "report.pdf", ERIN) }
        });
        let mut source = Pages::new(vec![(vec![event(message), text("$u", AT - 4)], None)]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found,
            [vec![("$t".to_owned(), Kind::File, "report.pdf".to_owned())]]
        );
    }

    /// Of one message's many edits, the newest are kept; deletions of events never
    /// reached are kept up to a bound.
    #[tokio::test]
    async fn a_walk_keeps_so_much_at_most() {
        let mut chunk: Vec<TimelineEvent> = (0..EDITS_PER_MESSAGE * 3)
            .map(|n| {
                let name = format!("v{n}.pdf");
                edit(&format!("$e{n}"), AT - 1, "$f", &name)
            })
            .collect();
        chunk.extend(
            (0..KEPT_DELETED + 10)
                .map(|n| deletion(&format!("$d{n}"), AT - 2, &format!("$old{n}"))),
        );
        let mut source = Pages::new(vec![
            (chunk, Some("t1")),
            (vec![text("$t", AT - 3)], Some("t2")),
        ]);
        let told = walked(&mut source, 1).await;
        assert_eq!(
            format!("{:?}", told.memory),
            format!("WalkMemory {{ seen: 1, edited: 1, deleted: {KEPT_DELETED} }}")
        );
        let mut on = Pages::new(vec![(
            vec![media("$f", AT - 4, "m.file", "first.pdf")],
            None,
        )]);
        let on = walked_on(&mut on, 5_000, Some("t2"), Some(told.memory)).await;
        assert_eq!(
            on.found,
            [vec![("$f".to_owned(), Kind::File, "v0.pdf".to_owned())]],
            "the newest edit"
        );
    }

    /// In an encrypted room, a message the server deleted already is an encrypted
    /// event with nothing in it: an entry the app holds of it goes all the same, and
    /// so do the edits waiting for it. It is kept as one the server deleted.
    #[tokio::test]
    async fn an_encrypted_message_the_server_deleted_drops_out() {
        let mut source = Pages::new(vec![
            (vec![edit("$e", AT - 1, "$p", "renamed.png")], Some("t1")),
            (vec![deleted_encrypted("$p", AT - 3, "$d")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(told.gone, ["$p"]);
        assert!(told.found.concat().is_empty());
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 1, edited: 0, deleted: 1 }"
        );
    }

    /// A walk that goes on and cannot load its first page hands on what it was
    /// handed: the next one, from the same place, still knows the events of the last
    /// page seen, which its first page may bring again.
    #[tokio::test]
    async fn a_walk_whose_first_page_fails_keeps_what_it_knew() {
        let mut first = Pages::new(vec![(
            vec![
                media("$p", AT - 1, "m.image", "cat.png"),
                text("$t", AT - 2),
            ],
            Some("t1"),
        )]);
        let told = walked(&mut first, 1).await;
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
        );
        let mut failing = Pages::new(Vec::new());
        let failed = walked_on(&mut failing, 5_000, Some("t1"), Some(told.memory)).await;
        assert_eq!(
            failed.end,
            GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from: Some("t1".to_owned())
            }
        );
        assert_eq!(
            format!("{:?}", failed.memory),
            "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
        );
        // The page it then gets brings the last one's picture again: it is not
        // listed twice.
        let mut again = Pages::new(vec![(
            vec![
                media("$p", AT - 1, "m.image", "cat.png"),
                media("$q", AT - 3, "m.image", "dog.png"),
            ],
            None,
        )]);
        let on = walked_on(&mut again, 5_000, Some("t1"), Some(failed.memory)).await;
        assert_eq!(ids(&on), [vec!["$q"]]);
    }

    /// An edit the server deleted comes without content, and with it went what it
    /// was the edit of. Its message, further back, may still hold it among its
    /// relations: the message is listed without it.
    #[tokio::test]
    async fn a_deleted_edit_the_server_emptied_and_still_bundles_is_left_out() {
        let mut message = json!({
            "type": "m.room.message",
            "event_id": "$f",
            "sender": ERIN,
            "origin_server_ts": AT - 3,
            "content": {
                "msgtype": "m.file",
                "body": "first.pdf",
                "url": "mxc://example.org/first.pdf",
            },
        });
        message["unsigned"] = json!({
            "m.relations": { "m.replace": edit_json("$e", AT - 2, "$f", "renamed.pdf", ERIN) }
        });
        let mut source = Pages::new(vec![
            (vec![deletion("$d", AT - 1, "$e")], Some("t1")),
            (vec![deleted_message("$e", AT - 2, "$d")], Some("t2")),
            (vec![event(message)], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found.concat(),
            [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
        );
    }

    /// The deletion of an edit that came before it (a server's pages in another
    /// order) leaves nothing kept for its message: a text of it found later is no
    /// entry, and nothing is said about it.
    #[tokio::test]
    async fn an_edit_deleted_after_it_came_leaves_nothing_kept() {
        let mut source = Pages::new(vec![
            (vec![edit("$e", AT - 2, "$f", "renamed.pdf")], Some("t1")),
            (
                vec![deletion("$d", AT - 1, "$e"), text("$t", AT - 3)],
                Some("t2"),
            ),
        ]);
        let told = walked(&mut source, 1).await;
        assert_eq!(told.end.cut, Some(Cut::Limit));
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 2, edited: 0, deleted: 1 }"
        );
        let mut on = Pages::new(vec![(vec![text("$f", AT - 4)], None)]);
        let on = walked_on(&mut on, 5_000, Some("t2"), Some(told.memory)).await;
        assert!(on.found.concat().is_empty());
        assert!(on.gone.is_empty(), "{:?}", on.gone);
    }

    /// A deletion that comes after its message drops the entry, and is not kept: the
    /// message is not reached again. One of a message not decrypted yet still
    /// counts when it is.
    #[tokio::test]
    async fn a_deletion_after_its_message_is_kept_only_for_one_still_locked() {
        let mut source = Pages::new(vec![
            (vec![media("$p", AT - 2, "m.image", "cat.png")], Some("t1")),
            (
                vec![deletion("$d", AT - 1, "$p"), text("$t", AT - 3)],
                Some("t2"),
            ),
        ]);
        let told = walked(&mut source, 2).await;
        assert_eq!(told.end.cut, Some(Cut::Limit));
        assert_eq!(told.gone, ["$p"]);
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
        );

        let mut source = Pages::new(vec![
            (vec![locked("$p", AT - 2, "s1")], Some("t1")),
            (vec![deletion("$d", AT - 1, "$p")], None),
        ]);
        source
            .keys
            .insert("$p".to_owned(), media("$p", AT - 2, "m.image", "cat.png"));
        let told = walked(&mut source, 5_000).await;
        assert_eq!(source.tries, 1);
        assert!(told.found.concat().is_empty(), "{:?}", ids(&told));
    }

    /// The edits of a message not decrypted yet are kept for when it is tried again,
    /// however many other messages' edits wait meanwhile.
    #[tokio::test]
    async fn the_edits_of_a_locked_message_outlast_the_bound() {
        let mut chunk = vec![edit("$e", AT - 1, "$f", "renamed.pdf")];
        chunk.extend((0..WALK_EDITED + 10).map(|n| {
            let of = format!("$none{n}");
            edit(&format!("$x{n}"), AT - 2, &of, "x.pdf")
        }));
        chunk.push(locked("$f", AT - 3, "s1"));
        let mut source = Pages::new(vec![(chunk, None)]);
        source
            .keys
            .insert("$f".to_owned(), media("$f", AT - 3, "m.file", "first.pdf"));
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found.last().map(Vec::as_slice),
            Some([("$f".to_owned(), Kind::File, "renamed.pdf".to_owned())].as_slice())
        );
    }

    /// A page with nothing on it leaves the page looked at last as it was: a walk
    /// that ends after it (the next page failing) still hands on that page's events,
    /// and the next walk, whose first page brings them again, lists them once.
    #[tokio::test]
    async fn an_empty_page_keeps_the_page_seen_last() {
        let mut first = Pages::new(vec![
            (
                vec![
                    media("$p", AT - 1, "m.image", "cat.png"),
                    text("$t", AT - 2),
                ],
                Some("t1"),
            ),
            (Vec::new(), Some("t2")),
        ]);
        let told = walked(&mut first, 5_000).await;
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from: Some("t2".to_owned())
            }
        );
        assert_eq!(
            format!("{:?}", told.memory),
            "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
        );
        let mut again = Pages::new(vec![(
            vec![
                media("$p", AT - 1, "m.image", "cat.png"),
                media("$q", AT - 3, "m.image", "dog.png"),
            ],
            None,
        )]);
        let on = walked_on(&mut again, 5_000, Some("t2"), Some(told.memory)).await;
        assert_eq!(ids(&on), [vec!["$q"]]);
    }

    /// An edit the server deleted, reached before its deletion (a server's pages in
    /// another order) or with no deletion reached at all, is known as deleted all the
    /// same: its message, further back, is listed without it where the server still
    /// bundles it.
    #[tokio::test]
    async fn a_deleted_edit_reached_before_its_deletion_is_left_out() {
        let mut source = Pages::new(vec![
            (vec![deleted_message("$e", AT - 2, "$d")], Some("t1")),
            (vec![deletion("$d", AT - 1, "$e")], Some("t2")),
            (vec![bundling("$f", AT - 3, "$e")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found.concat(),
            [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
        );
        let mut source = Pages::new(vec![
            (vec![deleted_message("$e", AT - 2, "$d")], Some("t1")),
            (vec![bundling("$f", AT - 3, "$e")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found.concat(),
            [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
        );
    }

    /// Of the events reached as the server deleted them, the last [`KEPT_REDACTED`]
    /// are kept, each once: an edit among them is still known as deleted, one reached
    /// before them is not any more, and its message is listed with it.
    #[tokio::test]
    async fn the_last_events_reached_deleted_are_kept() {
        let walk = |others: usize| {
            let mut chunk = vec![deleted_message("$e", AT - 2, "$d")];
            chunk.extend(
                (0..others).map(|n| deleted_message(&format!("$r{n}"), AT - 3, &format!("$x{n}"))),
            );
            chunk.push(bundling("$f", AT - 4, "$e"));
            Pages::new(vec![(chunk, None)])
        };
        let names = |told: &Told| -> Vec<String> {
            told.found
                .concat()
                .into_iter()
                .map(|(_, _, name)| name)
                .collect()
        };
        let kept = walked(&mut walk(KEPT_REDACTED - 1), 5_000).await;
        assert_eq!(names(&kept), ["first.pdf"]);
        assert_eq!(
            format!("{:?}", kept.memory),
            format!(
                "WalkMemory {{ seen: {}, edited: 0, deleted: {KEPT_REDACTED} }}",
                KEPT_REDACTED + 1
            )
        );
        let gone = walked(&mut walk(KEPT_REDACTED), 5_000).await;
        assert_eq!(names(&gone), ["renamed.pdf"], "the oldest went");
        assert_eq!(
            format!("{:?}", gone.memory),
            format!(
                "WalkMemory {{ seen: {}, edited: 0, deleted: {KEPT_REDACTED} }}",
                KEPT_REDACTED + 2
            )
        );

        // Once each, the oldest going first.
        let id = |n: usize| OwnedEventId::try_from(format!("$r{n}")).unwrap();
        let mut learned = Learned::default();
        for n in 0..KEPT_REDACTED {
            learned.keep_redacted(id(n));
        }
        learned.keep_redacted(id(0));
        assert_eq!(learned.redacted.len(), KEPT_REDACTED);
        learned.keep_redacted(id(KEPT_REDACTED));
        assert!(!learned.edit_deleted(&id(0)));
        assert!(learned.edit_deleted(&id(1)));
        assert!(learned.edit_deleted(&id(KEPT_REDACTED)));
    }

    /// However many messages listed or still locked hold edits, the edits of messages
    /// not reached yet are kept besides theirs, up to [`WALK_EDITED`] of them.
    #[tokio::test]
    async fn the_edits_of_a_message_not_reached_yet_outlast_those_of_locked_ones() {
        let mut chunk = vec![edit("$e", AT - 1, "$f", "renamed.pdf")];
        for n in 0..WALK_EDITED {
            let of = format!("$m{n}");
            chunk.push(edit(&format!("$x{n}"), AT - 2, &of, "x.pdf"));
            chunk.push(locked(&of, AT - 3, "s1"));
        }
        let mut source = Pages::new(vec![
            (chunk, Some("t1")),
            (vec![media("$f", AT - 4, "m.file", "first.pdf")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found.concat(),
            [("$f".to_owned(), Kind::File, "renamed.pdf".to_owned())]
        );
        assert_eq!(source.tries, 1);
    }

    #[test]
    fn the_end_hides_the_servers_place_from_logs() {
        let end = GalleryEnd {
            cut: Some(Cut::Limit),
            from: Some("s123_secret".to_owned()),
        };
        let shown = format!("{end:?}");
        assert!(!shown.contains("s123"), "{shown}");
    }
}
