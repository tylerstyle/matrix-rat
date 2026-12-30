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
        let made = source.messages(raw, yielder).await;
        let mut found: Vec<Item> = made
            .iter()
            .rev()
            .filter_map(|message| Item::of(message, zone))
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
mod tests;
