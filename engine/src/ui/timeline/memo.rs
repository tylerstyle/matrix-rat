//! Rows kept from one layout of the open room to the next, message by message.
//!
//! Every change of the open room (a message, a reaction, a receipt, a picture that
//! arrives) has its rows laid out again, and a room holds thousands of messages. Most
//! of them are as they were: their rows are taken over from the layout before, and only
//! the others are laid out anew.
//!
//! Whether a message is as it was is told by a hash of everything its rows are made from
//! ([`hash_inputs`]): all of the message; what it takes from the messages before it (a day
//! divider, its sender's header, a gap, the dot of a further message of a run, a shield
//! said once for a run); whether its spoilers are shown; and what it looks up elsewhere:
//! its picture's place, whether custom emoji are drawn as pictures at all, whether its
//! sender is ignored, whether the room has link previews, the names of the custom emoji it
//! was reacted with, and its notes. What its rows took from the link previews and the
//! custom emoji pictures is known only once they are laid out (which links and emoji they
//! have), so it is hashed apart ([`hash_fetched`]) and looked up again, for the links and
//! emoji the kept rows have. What all messages are laid out with alike (the room, the
//! width, the theme, read markers on or off, a chat with one person or not, the style of
//! the dates and today's date: [`Shared`]) is not hashed: when any of it changes, nothing
//! is kept. One thing is not of the message nor
//! of the room: the time its code may take to be coloured. A message whose colouring was
//! cut short for lack of it is laid out again each time, until it was not.
//!
//! The hashes are keyed at random, once for each memo: what someone writes cannot be
//! made to hash like something else, which would leave a message showing what it said
//! before.
//!
//! Kept rows are moved, not copied: the memo holds no rows of its own, only where the
//! rows of each message are among the room's. A message that is at another place now
//! (others came or went before it) gets its rows numbered for that place.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::mem::discriminant;
use std::ops::Range;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::text::Line;

use super::cache::{RowCache, RowKey};
use super::flow::{Before, Flow};
use super::lay::{EmoteView, Lay, Layout, PreviewView};
use super::message::message_rows;
use super::reactions::{is_mxc_key, reaction_label};
use super::row::Row;
use super::{notes, receipts};
use crate::dates::Dates;
use crate::images::Slot;
use crate::model::{
    Attachment, AudioMeta, DeletedBy, Deletion, ImageInfo, ImageSource, ItemRef, MediaRef, Message,
    PollAnswer, PollInfo, Reaction, ReadBy, Reader, Room, RoomKind, ThreadSummary,
};
use crate::notes::{Note, NoteKind, NoteState, Notes};
use crate::previews::Preview;
use crate::ui::jumbo;

/// What all messages of a room are laid out with alike: when any of it changes, no
/// rows are kept.
#[derive(PartialEq)]
struct Shared {
    room: String,
    width: usize,
    /// Changes whenever a theme is (re)loaded.
    theme: u64,
    read_markers: bool,
    /// A chat with one person: a read marker says "read".
    direct: bool,
    /// The room continues an older one: its creation line leads back.
    way_back: bool,
    /// The style of the dates beside the times, and today: at midnight a message of
    /// today's is one of yesterday's, and its day line says so (see `crate::dates`).
    dates: Option<Dates>,
    /// Whether messages of a few emoji are drawn big.
    big: jumbo::Support,
}

/// The notes, and which of them are of their message as it is now.
pub(super) struct NoteView<'a> {
    pub notes: &'a Notes,
    pub current: &'a dyn Fn(&Message, NoteKind, &Note) -> bool,
}

/// What the rows of a room were laid out from, message by message.
pub(super) struct Memo {
    shared: Shared,
    /// The keys of the hashes, the same for the life of the memo.
    keys: RandomState,
    /// One for each message, in their order.
    laid: Vec<Laid>,
    /// How many messages kept their rows in the last layout.
    kept: usize,
}

impl Memo {
    /// Whether the colouring of some message's code was cut short.
    pub(super) fn is_cut_short(&self) -> bool {
        self.laid.iter().any(|laid| laid.cut_short)
    }

    /// Whether the message at `i` is one of those.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(super) fn cut_short(&self, i: usize) -> bool {
        self.laid.get(i).is_some_and(|laid| laid.cut_short)
    }
}

/// Hand-written: the room's id stays out of logs.
impl fmt::Debug for Memo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Memo")
            .field("messages", &self.laid.len())
            .field("kept", &self.kept)
            .finish_non_exhaustive()
    }
}

/// One message of a layout.
struct Laid {
    /// Its id, hashed: where its rows are looked for.
    id: u64,
    /// See [`hash_inputs`].
    inputs: u64,
    /// See [`hash_fetched`].
    fetched: u64,
    /// The colouring of its code was cut short for lack of time: its rows are not kept,
    /// so that the next layout colours what it can.
    cut_short: bool,
    /// Where its rows, its links and its custom emoji end among those of the room.
    rows: usize,
    wants: usize,
    emote_wants: usize,
}

/// Whether `room` is a chat with one person: a read marker says "read" there, as nobody else can have.
pub(super) fn one_person(room: &Room) -> bool {
    room.kind == RoomKind::Person
}

/// Lays out the rows of `room` as [`RowCache`] holds them, with notes and read
/// markers, keeping those of `previous` that are what they would be laid out as now.
/// `theme`: the theme's revision (see `RowKey`).
pub(super) fn lay_out(
    room: &Room,
    lay: &Lay,
    notes: &NoteView,
    theme: u64,
    read_markers: bool,
    key: RowKey,
    previous: Option<RowCache>,
) -> RowCache {
    let lay = &lay.for_room(room);
    let shared = Shared {
        room: room.id.clone(),
        width: lay.max_width,
        theme,
        read_markers,
        direct: one_person(room),
        way_back: lay.way_back,
        dates: lay.dates,
        big: lay.big,
    };
    let colour_tries = (previous.as_ref())
        .filter(|cache| cache.key.room == key.room)
        .map_or(0, |cache| cache.colour_tries);
    let (mut old, keys, mut out) = match previous {
        Some(cache) if cache.memo.shared == shared => {
            // Room for a few more rows than before: a change seldom adds many.
            let more = |len: usize| len + len / 8;
            let out = Layout {
                rows: Vec::with_capacity(more(cache.rows.len())),
                wants: Vec::with_capacity(more(cache.wants.len())),
                emote_wants: Vec::with_capacity(more(cache.emote_wants.len())),
            };
            let old = Old::new(cache.rows, cache.wants, cache.emote_wants, cache.memo.laid);
            (old, cache.memo.keys, out)
        }
        // Rows laid out otherwise are no use: they go at once. Those of the same room
        // (at another width, say) leave their room to about as many rows again.
        Some(RowCache {
            mut rows,
            mut wants,
            mut emote_wants,
            memo,
            ..
        }) if memo.shared.room == shared.room => {
            rows.clear();
            wants.clear();
            emote_wants.clear();
            let out = Layout {
                rows,
                wants,
                emote_wants,
            };
            (Old::default(), RandomState::new(), out)
        }
        Some(_) | None => (Old::default(), RandomState::new(), Layout::default()),
    };
    let messages = &room.messages;
    let mut laid = Vec::with_capacity(messages.len());
    let noted: HashSet<&str> = notes.notes.events().collect();
    let mut flow = Flow::default();
    let mut feed = Feed {
        keys: &keys,
        bytes: Vec::with_capacity(1024),
    };
    let mut kept = 0;
    for (i, message) in messages.iter().enumerate() {
        let before = flow.next(messages, i);
        let id = keys.hash_one(&message.id);
        let inputs = hash_inputs(&mut feed, message, i, before, lay, notes, &noted);
        let (wants, emote_wants) = (out.wants.len(), out.emote_wants.len());
        let found = old.find(id).filter(|&k| {
            let at = &old.laid[k];
            !old.taken[k] && !at.cut_short && at.inputs == inputs && {
                let (_, wants, emote_wants) = old.ranges(k);
                hash_fetched(&keys, lay, &old.wants[wants], &old.emote_wants[emote_wants])
                    == at.fetched
            }
        });
        let (fetched, cut_short) = match found {
            // Never one that was cut short (see the filter).
            Some(k) => {
                kept += 1;
                old.take(k, i, &mut out);
                (old.laid[k].fetched, false)
            }
            None => {
                let cut_short = fresh(i, message, before, lay, notes, &shared, &mut out);
                let fetched = hash_fetched(
                    &keys,
                    lay,
                    &out.wants[wants..],
                    &out.emote_wants[emote_wants..],
                );
                (fetched, cut_short)
            }
        };
        laid.push(Laid {
            id,
            inputs,
            fetched,
            cut_short,
            rows: out.rows.len(),
            wants: out.wants.len(),
            emote_wants: out.emote_wants.len(),
        });
    }
    // Not much more room than the rows take (as when they were fewer at this width).
    trim(&mut out.rows);
    trim(&mut out.wants);
    trim(&mut out.emote_wants);
    let memo = Memo {
        shared,
        keys,
        laid,
        kept,
    };
    RowCache {
        key,
        rows: out.rows,
        wants: out.wants,
        emote_wants: out.emote_wants,
        colour_tries: if memo.is_cut_short() { colour_tries } else { 0 },
        memo,
        anchor: None,
        just_drawn: false,
    }
}

/// Gives back the room of a list that takes less than half of it.
fn trim<T>(list: &mut Vec<T>) {
    if list.capacity() > 2 * list.len() + 16 {
        list.shrink_to_fit();
    }
}

/// Lays out the message at `i` anew, with its notes and its read marker. Whether the
/// colouring of its code was cut short for lack of time.
fn fresh(
    i: usize,
    message: &Message,
    before: Before,
    lay: &Lay,
    notes: &NoteView,
    shared: &Shared,
    out: &mut Layout,
) -> bool {
    let start = out.rows.len();
    let cut_short = message_rows(i, message, before, lay, out);
    // Transcripts and translations, under the message; a read marker then sits at the
    // end of the last of those rows.
    notes::add_under(
        &mut out.rows,
        start,
        message,
        notes.notes,
        notes.current,
        lay.max_width,
        lay.theme,
    );
    if shared.read_markers
        && let Some(last) = out.rows[start..].last_mut()
    {
        receipts::mark(
            last,
            &message.read_by,
            shared.direct,
            lay.max_width,
            lay.theme,
        );
    }
    cut_short
}

/// The last layout, its rows being taken out of it.
#[derive(Default)]
struct Old {
    rows: Vec<Row>,
    wants: Vec<(usize, String)>,
    emote_wants: Vec<(usize, String)>,
    laid: Vec<Laid>,
    /// The messages whose rows were taken already.
    taken: Vec<bool>,
    /// Where the next message is looked for first: after the last one found.
    next: usize,
    /// The messages by their id, made when first needed.
    by_id: Option<HashMap<u64, usize>>,
}

impl Old {
    fn new(
        rows: Vec<Row>,
        wants: Vec<(usize, String)>,
        emote_wants: Vec<(usize, String)>,
        laid: Vec<Laid>,
    ) -> Self {
        Self {
            rows,
            wants,
            emote_wants,
            taken: vec![false; laid.len()],
            laid,
            next: 0,
            by_id: None,
        }
    }

    /// The message with this id (hashed), if there is one: the one after the last one
    /// found, where messages are in the same order as before, else any.
    fn find(&mut self, id: u64) -> Option<usize> {
        if self.laid.is_empty() {
            return None;
        }
        let found = match self.laid.get(self.next) {
            Some(laid) if laid.id == id => Some(self.next),
            _ => {
                let laid = &self.laid;
                self.by_id
                    .get_or_insert_with(|| {
                        let mut by_id = HashMap::with_capacity(laid.len());
                        for (k, laid) in laid.iter().enumerate() {
                            by_id.entry(laid.id).or_insert(k);
                        }
                        by_id
                    })
                    .get(&id)
                    .copied()
            }
        };
        if let Some(k) = found {
            self.next = k + 1;
        }
        found
    }

    /// Where the rows, links and custom emoji of the message at `k` are.
    fn ranges(&self, k: usize) -> (Range<usize>, Range<usize>, Range<usize>) {
        let (rows, wants, emote_wants) = match k.checked_sub(1) {
            Some(before) => {
                let before = &self.laid[before];
                (before.rows, before.wants, before.emote_wants)
            }
            None => (0, 0, 0),
        };
        let end = &self.laid[k];
        (
            rows..end.rows,
            wants..end.wants,
            emote_wants..end.emote_wants,
        )
    }

    /// Moves the rows, links and custom emoji of the message at `k` to `out`, as those
    /// of the message at `to`.
    fn take(&mut self, k: usize, to: usize, out: &mut Layout) {
        self.taken[k] = true;
        let (rows, wants, emote_wants) = self.ranges(k);
        let moved = k != to;
        out.rows.extend(self.rows[rows].iter_mut().map(|row| {
            let mut row = std::mem::replace(row, Row::plain(Line::default(), None));
            if moved {
                row.renumber(to);
            }
            row
        }));
        out.wants.extend(
            self.wants[wants]
                .iter_mut()
                .map(|(_, url)| (to, std::mem::take(url))),
        );
        out.emote_wants.extend(
            self.emote_wants[emote_wants]
                .iter_mut()
                .map(|(_, url)| (to, std::mem::take(url))),
        );
    }
}

/// A hash of everything the rows of the message at `i` are made from, but for what all
/// messages are laid out with alike ([`Shared`]) and what they took from the link
/// previews and the custom emoji pictures ([`hash_fetched`]). `noted`: the events that
/// have notes.
fn hash_inputs(
    feed: &mut Feed,
    message: &Message,
    i: usize,
    before: Before,
    lay: &Lay,
    notes: &NoteView,
    noted: &HashSet<&str>,
) -> u64 {
    // Every field is named, as in `hash_message`, so that one added later is decided on
    // here.
    let Lay {
        // In `Shared`: the width, the theme (the text style is the theme's), whether
        // the room leads back to an older one, the dates, and what is drawn big.
        max_width: _,
        theme: _,
        text_style: _,
        way_back: _,
        dates: _,
        big: _,
        // The width less the indent: where a picture goes depends on it.
        body_width,
        revealed,
        images,
        previews,
        emotes,
    } = *lay;
    let EmoteView {
        catalog,
        ignored: no_emotes_from,
    } = *emotes;
    let NoteView {
        notes: by_event,
        current,
    } = *notes;
    feed.bytes.clear();
    let h = &mut *feed;
    hash_message(message, h);
    before.hash(h);
    (revealed == Some(i)).hash(h);
    // The place its picture takes, or the line that says why there is none.
    if let Some(image) = &message.image {
        hash_slot(&images.slot(image, body_width), h);
    }
    images.emote_pictures().hash(h);
    let ignored = |people: &BTreeSet<String>| {
        message
            .sender_id
            .as_deref()
            .is_some_and(|id| people.contains(id))
    };
    ignored(no_emotes_from).hash(h);
    match previews {
        Some(&PreviewView {
            // What its rows took from the previews: `hash_fetched`.
            store: _,
            mode,
            encrypted,
            ignored: no_previews_from,
        }) => {
            1u8.hash(h);
            mode.allows(encrypted).hash(h);
            ignored(no_previews_from).hash(h);
        }
        None => 0u8.hash(h),
    }
    // A reaction with a custom emoji shows its name where the image packs know it.
    for reaction in &message.reactions {
        if is_mxc_key(&reaction.key) {
            reaction_label(&reaction.key, catalog).hash(h);
        }
    }
    if let Some(event) = message.event_id().filter(|event| noted.contains(event)) {
        for (kind, note) in by_event.of(event) {
            kind.hash(h);
            note.hidden.hash(h);
            match &note.state {
                NoteState::Running => 0u8.hash(h),
                NoteState::Done(text) => {
                    1u8.hash(h);
                    text.hash(h);
                }
                NoteState::Failed(why) => {
                    2u8.hash(h);
                    why.hash(h);
                }
            }
            current(message, kind, note).hash(h);
        }
    }
    h.finish()
}

/// A keyed hash of what is written to it, as of [`RandomState`], but collected first and
/// hashed at once: SipHash takes one long slice much faster than the many small writes
/// that hashing a message makes. Numbers take as few bytes as they need (LEB128: most
/// are lengths, counts and the tags of options and enums, one byte each), so there is
/// less to hash; each is still told apart from what follows it, as the standard
/// library's writes are, so different messages give different bytes.
struct Feed<'a> {
    keys: &'a RandomState,
    bytes: Vec<u8>,
}

impl Feed<'_> {
    fn number(&mut self, mut n: u64) {
        while n >= 0x80 {
            self.bytes.push((n & 0x7f) as u8 | 0x80);
            n >>= 7;
        }
        self.bytes.push(n as u8);
    }
}

impl Hasher for Feed<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn write_u8(&mut self, i: u8) {
        self.bytes.push(i);
    }

    fn write_u16(&mut self, i: u16) {
        self.number(u64::from(i));
    }

    fn write_u32(&mut self, i: u32) {
        self.number(u64::from(i));
    }

    fn write_u64(&mut self, i: u64) {
        self.number(i);
    }

    fn write_usize(&mut self, i: usize) {
        self.number(i as u64);
    }

    fn write_i32(&mut self, i: i32) {
        self.number(u64::from(i.cast_unsigned()));
    }

    fn write_i64(&mut self, i: i64) {
        self.number(i.cast_unsigned());
    }

    fn write_isize(&mut self, i: isize) {
        self.number(i.cast_unsigned() as u64);
    }

    fn finish(&self) -> u64 {
        self.keys.hash_one(self.bytes.as_slice())
    }
}

/// A hash of what rows with these links and custom emoji (`(message, address)` each)
/// took from the link previews and the custom emoji pictures: the preview of each link
/// if there is one, and whether the picture of each emoji is there.
fn hash_fetched(
    keys: &RandomState,
    lay: &Lay,
    wants: &[(usize, String)],
    emote_wants: &[(usize, String)],
) -> u64 {
    if wants.is_empty() && emote_wants.is_empty() {
        return 0;
    }
    let mut state = keys.build_hasher();
    for (_, url) in wants {
        match lay.previews.and_then(|view| view.store.get(url)) {
            Some(Preview { title, description }) => {
                1u8.hash(&mut state);
                title.hash(&mut state);
                description.hash(&mut state);
            }
            None => 0u8.hash(&mut state),
        }
    }
    for (_, url) in emote_wants {
        lay.images.emote_ready(url).hash(&mut state);
    }
    state.finish()
}

fn hash_slot(slot: &Slot, h: &mut impl Hasher) {
    match slot {
        Slot::Off => 0u8.hash(h),
        Slot::Failed(reason) => {
            1u8.hash(h);
            reason.hash(h);
        }
        Slot::Cells(cols, rows) => {
            2u8.hash(h);
            (cols, rows).hash(h);
        }
    }
}

/// Hashes all of `message`. Every field is named, here and in what it holds, so that
/// one added later is decided on here: a field the rows are made from that was left
/// out would keep them showing what the message said before.
fn hash_message(message: &Message, h: &mut impl Hasher) {
    let Message {
        id,
        item,
        kind,
        state,
        sender,
        sender_id,
        sender_ambiguous,
        time,
        day,
        date,
        sent_at,
        // Not shown: what is, is in the times.
        seen_on: _,
        encrypted,
        body,
        own,
        edited,
        pinned,
        saved,
        html,
        reply_to,
        reply_sender,
        subject,
        reply_event,
        reactions,
        image,
        file,
        thread,
        poll,
        upload,
        send_error,
        send_lost,
        edit_error,
        delete_error,
        reaction_error,
        vote_error,
        waits,
        held,
        tried_again,
        shield,
        mentions,
        read_by,
        utd,
        deleted,
        local,
        continues,
    } = message;
    id.hash(h);
    match item {
        None => 0u8.hash(h),
        Some(ItemRef::Event(event)) => {
            1u8.hash(h);
            event.hash(h);
        }
        Some(ItemRef::Transaction(transaction)) => {
            2u8.hash(h);
            transaction.hash(h);
        }
    }
    discriminant(kind).hash(h);
    discriminant(state).hash(h);
    sender.hash(h);
    sender_id.hash(h);
    sender_ambiguous.hash(h);
    time.hash(h);
    day.hash(h);
    date.hash(h);
    sent_at.hash(h);
    (encrypted, own, edited, pinned, saved).hash(h);
    body.hash(h);
    html.hash(h);
    reply_to.hash(h);
    reply_sender.hash(h);
    subject.hash(h);
    reply_event.hash(h);
    reactions.len().hash(h);
    for Reaction {
        key,
        count,
        own,
        failed,
    } in reactions
    {
        key.hash(h);
        count.hash(h);
        own.hash(h);
        failed.hash(h);
    }
    match image {
        None => 0u8.hash(h),
        Some(image) => {
            1u8.hash(h);
            hash_image(image, h);
        }
    }
    match file {
        None => 0u8.hash(h),
        Some(file) => {
            1u8.hash(h);
            hash_file(file, h);
        }
    }
    match thread {
        None => 0u8.hash(h),
        Some(ThreadSummary {
            replies,
            latest,
            latest_sender,
            unread,
            demo_replies,
        }) => {
            1u8.hash(h);
            replies.hash(h);
            latest.hash(h);
            latest_sender.hash(h);
            unread.hash(h);
            demo_replies.len().hash(h);
            for reply in demo_replies {
                hash_message(reply, h);
            }
        }
    }
    match poll {
        None => 0u8.hash(h),
        Some(PollInfo {
            question,
            disclosed,
            max_selections,
            answers,
            total_voters,
            ended,
            editable,
        }) => {
            1u8.hash(h);
            question.hash(h);
            (disclosed, max_selections, total_voters, ended, editable).hash(h);
            answers.len().hash(h);
            for PollAnswer {
                id,
                text,
                votes,
                own,
            } in answers
            {
                id.hash(h);
                text.hash(h);
                votes.hash(h);
                own.hash(h);
            }
        }
    }
    upload.hash(h);
    send_error.hash(h);
    send_lost.hash(h);
    edit_error.hash(h);
    delete_error.hash(h);
    reaction_error.hash(h);
    vote_error.hash(h);
    waits.hash(h);
    held.hash(h);
    tried_again.hash(h);
    shield.map(|shield| discriminant(&shield)).hash(h);
    match mentions {
        None => 0u8.hash(h),
        Some(mentions) => {
            1u8.hash(h);
            mentions.user_ids.hash(h);
            mentions.room.hash(h);
        }
    }
    let ReadBy { readers, total } = read_by;
    total.hash(h);
    readers.len().hash(h);
    for Reader {
        name,
        id,
        ambiguous,
        at: _, // (The rows have it in words.)
        time,
    } in readers
    {
        name.hash(h);
        id.hash(h);
        ambiguous.hash(h);
        time.hash(h);
    }
    utd.map(|why| discriminant(&why)).hash(h);
    continues.hash(h);
    match deleted {
        None => 0u8.hash(h),
        Some(Deletion { reason, by }) => {
            1u8.hash(h);
            reason.hash(h);
            match by {
                DeletedBy::Sender => 0u8.hash(h),
                DeletedBy::Us => 1u8.hash(h),
                DeletedBy::Other { user_id, name } => {
                    2u8.hash(h);
                    user_id.hash(h);
                    name.hash(h);
                }
            }
        }
    }
    // "encrypting…" is drawn from it.
    local.hash(h);
}

fn hash_image(image: &ImageInfo, h: &mut impl Hasher) {
    let ImageInfo {
        key,
        source,
        name,
        caption,
        dimensions,
        size,
        mime,
        sticker,
        blurhash,
        animated,
    } = image;
    key.hash(h);
    mime.hash(h);
    match source {
        ImageSource::Demo => 0u8.hash(h),
        ImageSource::Matrix(media) => {
            1u8.hash(h);
            let MediaRef { full, thumbnail } = &**media;
            hash_source(full, h);
            match thumbnail {
                None => 0u8.hash(h),
                Some((thumbnail, size)) => {
                    1u8.hash(h);
                    hash_source(thumbnail, h);
                    size.hash(h);
                }
            }
        }
    }
    name.hash(h);
    caption.hash(h);
    dimensions.hash(h);
    size.hash(h);
    sticker.hash(h);
    blurhash.hash(h);
    animated.hash(h);
}

fn hash_file(file: &Attachment, h: &mut impl Hasher) {
    let Attachment {
        key,
        name,
        size,
        kind,
        source,
        audio,
        mime: _,
        gif_loop,
    } = file;
    key.hash(h);
    name.hash(h);
    size.hash(h);
    discriminant(kind).hash(h);
    hash_source(source, h);
    gif_loop.hash(h);
    match audio.as_deref() {
        None => 0u8.hash(h),
        Some(AudioMeta {
            duration,
            waveform,
            mime,
        }) => {
            1u8.hash(h);
            duration.hash(h);
            waveform.hash(h);
            mime.hash(h);
        }
    }
}

/// Where a file is fetched from (not the key of an encrypted one).
fn hash_source(source: &MediaSource, h: &mut impl Hasher) {
    match source {
        MediaSource::Plain(uri) => {
            0u8.hash(h);
            uri.as_str().hash(h);
        }
        MediaSource::Encrypted(file) => {
            1u8.hash(h);
            file.url.as_str().hash(h);
        }
    }
}

#[cfg(test)]
mod tests;
