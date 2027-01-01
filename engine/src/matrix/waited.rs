//! What still waited in the send queue when a session ended for good, and the drafts it had.
//! The login after that gets stores of its own, and the old ones are set aside with their
//! queue, which nobody sends any more. So the texts in it come back as drafts, each in its room
//! or thread, and what cannot be a draft is counted: the app says it once ([`Waited`]).
//!
//! The drafts of the old store come back with them, each below what waited in its place, for the
//! user wrote it last; of them nothing is said, as after any other start. But only of a store
//! whose session this build saw end ([`session::LeftQueue::gives_drafts`]): it has the last of
//! them all then ([`super::drafts::last::put`]). In one that an older build left there are
//! drafts that were sent or deleted since, and the app had its own of the others. Of that only
//! those come back that it had taken over itself ([`Note::places`]). And a build that knows
//! nothing of these drafts may take what waited, and leave them: then they are still to come
//! ([`session::LeftQueue::only_drafts`]).
//!
//! The app has let go of the drafts it knows to be here ([`comes_back`],
//! [`MatrixEvent::DraftsKept`]), so what is not brought back is told, or stays for the next
//! start; where the rooms could not all be asked in time, that goes on where it ended
//! ([`Note::rest`]).
//!
//! At no moment is a text without a place, and none is here that no note knows of. The old store
//! keeps what it has. First the note in the new store ([`Note`]) says where drafts are to be written
//! ([`Note::about_to_write`]), then they are; then the note names the old store as taken, and only
//! once that is written the old one is marked; only then the next one is opened. A start that ends
//! in between, or cannot write one of them, leaves that store to the next start, which does all of
//! it again: what a draft holds already does not come a second time ([`with_above`]), and a store
//! the note names is not read again, should the mark be all that is missing. Should the old store
//! be gone by then, the next start says all the same where drafts came back.
//!
//! Version 1.9.7 and those before it wrote the note only after the drafts. Where a start of theirs
//! was cut short, no note knows of them. This one finds them as it looks into the old store
//! again; and as long as it cannot do that to the end, they may be anywhere ([`ANYWHERE`]). Only if
//! that store is gone, or can never be read, nobody hears of them: to say "anywhere" of it at
//! every start, for good, would cost more than it is worth.
//!
//! The app may have kept drafts for the same places, or the drafts file: they were written
//! before anybody knew of these. So it is told that there is something new
//! ([`MatrixEvent::DraftsCameBack`]) before it hears of the session.
//!
//! Of an old store only the state store is opened, never a client on it, which would send.
//! One that does not open is left as it is, without a mark, and does not stop the session.
//!
//! A text can also be in the queue and in a draft of one session: see [`twice`].
//!
//! A logout deletes the stores, and what waits in them with them, and so does leaving a room with
//! what waits there: whether something does, the app asks before ([`Queued`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, RoomMessageEventContent};
use matrix_sdk::ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedTransactionId, RoomId, TransactionId,
};
use matrix_sdk::{Client, RoomState};
use matrix_sdk_base::store::{
    DependentQueuedRequest, DependentQueuedRequestKind, DynStateStore, QueuedRequest,
    QueuedRequestKind, SerializableEventContent,
};
use serde::{Deserialize, Serialize};

use super::answer::answer;
use super::drafts::list::{self, Ask, List, Listed, There};
use super::drafts::{holds, read_in, write_in};
use super::{MatrixEvent, MatrixEventTx, left, session};
use crate::format::written_again;
use crate::logsafe;
use crate::model::MsgKind;
use crate::paths::Paths;
use crate::rt;
use crate::time::Instant;

mod twice;
mod which;
pub(super) use twice::taken_out;
pub(super) use which::Which;

/// Where the [`Note`] is kept in the store of the session that took the texts.
const NOTE: &[u8] = b"matrix-rat.waited";
/// The most of the note that is written and read: more than it can hold, even if every byte of the
/// ids (255 at most) is one that JSON writes as six. A place has two of them, which makes 3 KiB.
/// It is there up to 2,500 times: [`MAX_NOTED`] places, as many whose draft was not told yet, and
/// [`MAX_PLACES`] whose texts were not. The names of stores ([`MAX_TAKEN`]) and of rooms beside
/// them are less than another 0.5 MiB.
/// (A build before 1.9.5 reads 4 MiB, which no ids of a real server come near.)
const MAX_NOTE_BYTES: usize = 10 * 1024 * 1024;
/// The most text of an old store that comes back into one draft, in bytes: no message can be
/// longer than this. Texts past it are counted.
const MAX_DRAFT: usize = 64 * 1024;
/// The longest a draft becomes by what comes back, with what was there already.
const MAX_WHOLE: usize = 4 * MAX_DRAFT;
/// The longest draft that comes back whatever waited above it.
const MAX_SURE: usize = MAX_WHOLE - MAX_DRAFT - 2;
/// The most rooms and threads of an old store whose texts come back, and the most whose drafts do.
/// Each has a limit of its own, so that neither keeps the other out: the app relies on the drafts
/// ([`comes_back`]). What is for others is counted.
const MAX_PLACES: usize = 500;
/// The most places in the note, of all old stores together: all of one, whatever it has.
const MAX_NOTED: usize = 2 * MAX_PLACES;
/// The most names of old stores in the note, two for each. Not half of them can be there at once
/// (`storage::ASIDE_MOST`, `record::PREVIOUS_MOST`): the oldest names are of no more use.
const MAX_TAKEN: usize = 100;
/// So long the start of a session waits for one old store, and for all of them: a keyring may
/// be waiting for its password. Those left are read at the next start.
const ONE_STORE: Duration = Duration::from_secs(8);
const ALL_STORES: Duration = Duration::from_secs(20);
/// So long before that the rooms are not asked for drafts any more that no list names. With
/// very many of them these must not keep back what waited.
const ROOMS_ASKED: Duration = Duration::from_secs(3);

/// So long the app waits at most to hear whether something is in the queue, and where there are
/// drafts. (It asks again after five.)
const LOOK: Duration = Duration::from_secs(4);
/// So much of that is for the rooms that no list of drafts names, which are asked once: the
/// next look goes on with them.
const LOOK_INTO_ROOMS: Duration = Duration::from_secs(1);

/// A room, and in it the thread that starts at that event.
pub(crate) type Place = (String, Option<String>);

/// Whether `text`, stored as the draft of `place` in a session that has ended, is a draft in the
/// next one for certain, by what is `listed` in its store. (That store is looked into before any
/// older one, and the places on its list before any others.)
pub(super) fn comes_back(listed: &List, place: &Place, text: &str) -> bool {
    text.len() <= MAX_SURE && listed.names(place) && listed.len() <= MAX_PLACES
}

/// What the user is told of what waited, after [`MatrixEvent::CaughtUp`]. The app says it and
/// answers with [`super::MatrixCmd::WaitedTold`]; until then every start tells it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Waited {
    /// The rooms where texts are back as drafts, and how many in each.
    pub rooms: Vec<(String, usize)>,
    /// How many texts came back in rooms the account is not in any more.
    pub gone: usize,
    pub unsent: Unsent,
    /// The session they were written in did not end just now: a build that did not look into
    /// the queue set its store aside.
    pub earlier: bool,
}

impl Waited {
    /// Only drafts came back, as after any other start: there is nothing to say.
    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty() && self.gone == 0 && self.unsent.is_empty()
    }
}

/// Hand-written: neither the rooms nor how much it was.
impl std::fmt::Debug for Waited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waited").finish_non_exhaustive()
    }
}

/// How much waited that did not come back: what an old store has of it, and what the app had as the
/// session ended ([`super::MatrixCmd::KeepDrafts`]).
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unsent {
    pub voice: usize,
    pub files: usize,
    pub changes: usize,
    pub deletions: usize,
    pub reactions: usize,
    pub votes: usize,
    pub polls: usize,
    pub stickers: usize,
    pub others: usize,
    /// Texts there was no more room for ([`MAX_DRAFT`], [`MAX_WHOLE`], [`MAX_PLACES`],
    /// [`MAX_NOTED`]). Their old store has them still.
    pub texts: usize,
}

impl Unsent {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn count(&mut self, kind: Kind) {
        let count = match kind {
            Kind::File => &mut self.files,
            Kind::Change => &mut self.changes,
            Kind::Deletion => &mut self.deletions,
            Kind::Reaction => &mut self.reactions,
            Kind::Vote => &mut self.votes,
            Kind::Poll => &mut self.polls,
            Kind::Sticker => &mut self.stickers,
            Kind::Other => &mut self.others,
            Kind::Text => &mut self.texts,
        };
        *count = count.saturating_add(1);
    }

    pub(crate) fn add(&mut self, other: &Self) {
        for (count, more) in [
            (&mut self.voice, other.voice),
            (&mut self.files, other.files),
            (&mut self.changes, other.changes),
            (&mut self.deletions, other.deletions),
            (&mut self.reactions, other.reactions),
            (&mut self.votes, other.votes),
            (&mut self.polls, other.polls),
            (&mut self.stickers, other.stickers),
            (&mut self.others, other.others),
            (&mut self.texts, other.texts),
        ] {
            *count = count.saturating_add(more);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Change,
    Deletion,
    Reaction,
    Vote,
    Poll,
    Sticker,
    Other,
    Text,
}

/// What the store of a session says of the texts it took from older ones.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Note {
    /// The stores whose texts are here ([`session::LeftQueue::name`]), the newest first.
    pub(crate) taken: Vec<String>,
    /// Where they are. Should this session end for good as well, those still unsent go on to
    /// the next one from here.
    pub(crate) places: Vec<Place>,
    /// What the app has not said yet.
    pub(crate) untold: Option<Untold>,
    /// Of these stores, though they are among `taken`, the rooms after that one could not be
    /// asked in time whether they have a draft ([`list::Ask::After`]): they get no mark yet.
    pub(crate) rest: BTreeMap<String, String>,
    /// Another one whenever something came here from an older store ([`by_chance`]), and only then:
    /// where a look into the rest of one has found nothing, what the app has heard is no news.
    pub(crate) number: u64,
}

impl Note {
    fn takes(&mut self, names: impl Iterator<Item = String>) {
        for name in names {
            if !self.taken.contains(&name) {
                self.taken.push(name);
            }
        }
        self.taken.truncate(MAX_TAKEN);
        self.rest.retain(|name, _| self.taken.contains(name));
    }

    /// This note while the drafts of `places` are being written, and `next` is the one after that:
    /// it says where they are, and does not name their old store yet. So every later start says that
    /// something came back there, also if this one is cut short, and that store gone by then. (Or
    /// says it of a place where nothing was written in the end, which does no harm.)
    fn about_to_write(&self, next: &Self, places: &[&Place]) -> Self {
        let mut note = self.clone();
        note.places.clone_from(&next.places);
        note.number = next.number;
        let untold = note.untold.get_or_insert_default();
        // (Without those that were sent or deleted since, or there may be no room for these.)
        untold.drafts.retain(|place| note.places.contains(place));
        for place in places {
            untold.only_a_draft(place);
        }
        note
    }

    /// Forgets the places whose draft was sent or deleted since.
    async fn forget_empty(&mut self, stores: &impl Stores) -> Result<()> {
        for place in std::mem::take(&mut self.places) {
            if !stores.draft(&place).await?.trim().is_empty() {
                self.places.push(place);
            }
        }
        if let Some(untold) = &mut self.untold {
            untold.drafts.retain(|place| self.places.contains(place));
        }
        Ok(())
    }
}

/// [`Waited`] before it is known which rooms the account is in.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Untold {
    /// Where texts came back, and how many. (Past [`MAX_PLACES`] the last one counts the rest.)
    texts: Vec<(Place, usize)>,
    unsent: Unsent,
    earlier: bool,
    /// Where only a draft came back. Nobody is told of that; but the app has to know it before
    /// it goes by a drafts file that knows nothing of it ([`MatrixEvent::DraftsCameBack`]). So
    /// here too every start says it until the app has answered.
    drafts: Vec<Place>,
}

impl Untold {
    fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.unsent.is_empty() && self.drafts.is_empty()
    }

    /// (All of them are among [`Note::places`].)
    fn only_a_draft(&mut self, place: &Place) {
        let known = self.texts.iter().any(|(other, _)| other == place);
        if !known && !self.drafts.contains(place) && self.drafts.len() < MAX_NOTED {
            self.drafts.push(place.clone());
        }
    }

    fn count(&mut self, place: Place, more: usize) {
        if let Some((_, texts)) = self.texts.iter_mut().find(|(other, _)| *other == place) {
            *texts = texts.saturating_add(more);
        } else if self.texts.len() < MAX_PLACES {
            self.drafts.retain(|other| *other != place);
            self.texts.push((place, more));
        } else if let Some((_, rest)) = self.texts.last_mut() {
            *rest = rest.saturating_add(more);
            // (That something came back there the app has to know all the same.)
            self.only_a_draft(&place);
        }
    }

    /// What was to go into the draft of `place` has no room there.
    fn has_no_room(&mut self, place: &Place) {
        self.drafts.retain(|other| other != place);
        let at = self.texts.iter().position(|(other, _)| other == place);
        let texts = at.map_or(0, |at| self.texts.remove(at).1);
        // (A draft that had come back before, and was told then, is one, too.)
        self.unsent.texts = self.unsent.texts.saturating_add(texts.max(1));
    }

    fn add(&mut self, other: Self) {
        self.earlier |= other.earlier;
        self.unsent.add(&other.unsent);
        for (place, more) in other.texts {
            self.count(place, more);
        }
        for place in &other.drafts {
            self.only_a_draft(place);
        }
    }
}

/// What the start of a session works on: its own store, and those set aside before it.
pub(crate) trait Stores {
    /// One that was set aside.
    type Aside;

    /// Those nobody has looked into yet, the oldest first.
    async fn asides(&self) -> Vec<Self::Aside>;
    /// What the [`Note`] calls it.
    fn name<'a>(&self, aside: &'a Self::Aside) -> &'a str;
    /// `rest`: only for the drafts of the rooms after this one ([`Note::rest`]).
    async fn look_into(&self, aside: &Self::Aside, rest: Option<&str>) -> Look;
    /// What waited in it is in the session's store: no start looks into it again.
    async fn mark(&self, aside: &Self::Aside);

    async fn note(&self) -> Result<Note>;
    async fn write_note(&self, note: &Note) -> Result<()>;
    /// The draft of `place`; empty if there is none.
    async fn draft(&self, place: &Place) -> Result<String>;
    /// All of these are to get a draft: they go on the list of those that have one.
    async fn list(&self, places: &[&Place]) -> Result<()>;
    async fn write_draft(&self, place: &Place, text: String) -> Result<()>;

    /// Another page has the session: nothing more may be written.
    fn fenced(&self) -> bool;
}

/// What a look into a store set aside gives.
pub(crate) enum Look {
    Found(Box<Found>),
    /// It has no database (the browser removed it, say).
    Gone,
    Unreadable,
    /// It may open the next time: a keyring was waiting for its password, say.
    TookTooLong,
}

/// Where the store of a session has drafts that nobody knows of
/// ([`MatrixEvent::DraftsCameBack`]).
pub(crate) struct CameBack {
    /// None if that cannot be told: there may be some anywhere.
    pub(crate) places: Option<Vec<Place>>,
    /// [`Note::number`] of the note that names all of these, if one does.
    pub(crate) note: Option<u64>,
}

/// What is there may be a draft of the app's own, or one that came back.
const ANYWHERE: CameBack = CameBack {
    places: None,
    note: None,
};

/// What the start of a session has brought back.
pub(crate) struct Taken {
    /// What the note had of it already, if anything, and then what came from each old store now:
    /// each by itself, so that the app, which may have heard of the one, takes only the other
    /// for news.
    pub(crate) came_back: Vec<CameBack>,
    /// What the user is to be told ([`tell`]).
    pub(crate) untold: Option<Untold>,
}

/// Brings back what waited in the stores set aside at earlier logins of this account, as far
/// as that was not done yet. At the start of a session, before the app or the sync has anything
/// to do with its store, and before old logins are removed. Once it is `fenced`, nothing more is
/// written.
pub(super) async fn take(
    client: &Client,
    paths: &Paths,
    user_id: &str,
    fenced: &(dyn Fn() -> bool + Sync),
) -> Taken {
    let stores = OfSession {
        client,
        paths,
        user_id,
        fenced,
        began: Instant::now(),
    };
    bring_back(&stores).await
}

/// See [`take`].
pub(crate) async fn bring_back(stores: &impl Stores) -> Taken {
    let mut note = match stores.note().await {
        Ok(note) => note,
        // Without it nobody knows what was taken already, nor whether anybody saw it.
        Err(err) => {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not read the note of what waited");
            return Taken {
                came_back: vec![ANYWHERE],
                untold: None,
            };
        }
    };
    let mut came_back = Vec::new();
    // (An earlier start has put them there. It may have ended before anybody saw them.)
    if let Some(untold) = &note.untold {
        let texts = untold.texts.iter().map(|(place, _)| place);
        let places = texts.chain(&untold.drafts).cloned().collect();
        came_back.push(CameBack {
            places: Some(places),
            note: Some(note.number),
        });
    }
    // From the newest to the oldest, each above what is there: so the texts stand in the order
    // they were written, and what the user has begun since stands below them.
    for aside in stores.asides().await.into_iter().rev() {
        let name = stores.name(&aside);
        // (Else all that is missing is the mark. Or a page that ended in the middle of a login
        // has left two entries for one store.)
        let rest = note.rest.get(name).cloned();
        if rest.is_some() || !note.taken.iter().any(|taken| taken == name) {
            let found = match stores.look_into(&aside, rest.as_deref()).await {
                Look::Found(found) => *found,
                // One that can never be read must not keep the older ones from being.
                Look::Gone | Look::Unreadable => continue,
                // Its texts belong below those of the older ones: these wait with it. Some of them
                // may be here already.
                Look::TookTooLong => {
                    came_back.push(ANYWHERE);
                    break;
                }
            };
            // Until the note names it the store counts as not looked into: the next start
            // does all of it again.
            let mut came = ANYWHERE;
            let next = put_all(stores, &note, name, found, &mut came).await;
            let noted = match next {
                Ok(next) if !stores.fenced() => match stores.write_note(&next).await {
                    Ok(()) => Some(next),
                    Err(err) => {
                        tracing::warn!(why = %logsafe::kind_any(&err), "could not note what waited");
                        None
                    }
                },
                Ok(_) => None,
                Err(err) => {
                    tracing::warn!(why = %logsafe::kind_any(&err), "could not store what waited as drafts");
                    None
                }
            };
            came_back.push(came);
            let Some(next) = noted else {
                break;
            };
            note = next;
        }
        if stores.fenced() {
            break;
        }
        if !note.rest.contains_key(name) {
            stores.mark(&aside).await;
        }
    }
    let untold = note
        .untold
        .filter(|untold| !untold.is_empty() && !stores.fenced());
    for it in &mut came_back {
        if let Some(places) = &mut it.places {
            places.sort_unstable();
            places.dedup();
        }
    }
    came_back.retain(|it| it.places.as_ref().is_none_or(|places| !places.is_empty()));
    Taken { came_back, untold }
}

/// Puts what `found` has into the session's store, each text above what is there. The note as
/// it is to be then; into `came`, which says "anywhere" until all drafts here were read, goes where
/// one is written, or was by a start that did not come to its end.
async fn put_all(
    stores: &impl Stores,
    note: &Note,
    name: &str,
    mut found: Found,
    came: &mut CameBack,
) -> Result<Note> {
    let mut next = note.clone();
    // (Not of those that are done with here.)
    let rest = std::mem::take(&mut found.rest).into_iter();
    next.rest
        .extend(rest.filter(|(name, _)| !note.taken.contains(name)));
    // (Of one with very many rooms. Not a single one more in all that time: no start would come
    // any further, and each would wait for it.)
    match found.asked_to.take() {
        Some(room) if next.rest.get(name) != Some(&room) => {
            next.rest.insert(name.to_owned(), room);
        }
        _ => {
            next.rest.remove(name);
        }
    }
    let before = std::mem::take(&mut found.taken).into_iter();
    // (Should an older build find it without its mark, that marks it, and leaves the drafts,
    // which are here already.)
    let names = [name.to_owned(), only_drafts_of(name)];
    next.takes(names.into_iter().chain(before));
    let Back { texts, mut untold } = Back::of(found);
    if next.places.len() + texts.len() > MAX_NOTED {
        next.forget_empty(stores).await?;
    }
    let mut writes = Vec::new();
    for (place, text) in texts {
        let there = stores.draft(&place).await?;
        let noted = next.places.contains(&place);
        let room = noted || next.places.len() < MAX_NOTED;
        let Some(whole) = with_above(&there, &text).filter(|_| room) else {
            untold.has_no_room(&place);
            continue;
        };
        untold.only_a_draft(&place);
        if !noted {
            next.places.push(place.clone());
        }
        writes.push((place, whole, there));
    }
    let there_already = writes.iter().filter(|(_, whole, there)| whole == there);
    let there_already = there_already.map(|(place, ..)| place.clone());
    let came_back = came.places.insert(there_already.collect());
    if stores.fenced() {
        return Err(anyhow!("another page has the session"));
    }
    let places: Vec<&Place> = writes.iter().map(|(place, ..)| place).collect();
    if !places.is_empty() {
        next.number = by_chance();
        stores
            .write_note(&note.about_to_write(&next, &places))
            .await?;
        came.note = Some(next.number);
    }
    stores.list(&places).await?;
    for (place, whole, there) in writes {
        if whole != there {
            if stores.fenced() {
                return Err(anyhow!("another page has the session"));
            }
            came_back.push(place.clone());
            stores.write_draft(&place, whole).await?;
        }
    }
    if !untold.is_empty() {
        next.untold.get_or_insert_default().add(untold);
    }
    Ok(next)
}

/// A number that no other note has, in this store or in another one. (Counted up in each they would
/// be the same in two stores, and the app would take the news of the second for those it has heard.)
fn by_chance() -> u64 {
    // Random hexadecimal digits, on both platforms.
    let id = TransactionId::new();
    let digits = id.as_str().get(..16);
    digits
        .and_then(|digits| u64::from_str_radix(digits, 16).ok())
        .unwrap_or_default()
}

/// What the note calls the drafts of the store `name`, where a build that knew nothing of them
/// has taken only what waited there.
pub(super) fn only_drafts_of(name: &str) -> String {
    format!("{name}/drafts")
}

/// The store of the session that `client` has, and those set aside in `paths`.
struct OfSession<'a> {
    client: &'a Client,
    paths: &'a Paths,
    user_id: &'a str,
    fenced: &'a (dyn Fn() -> bool + Sync),
    began: Instant,
}

impl Stores for OfSession<'_> {
    type Aside = session::LeftQueue;

    async fn asides(&self) -> Vec<session::LeftQueue> {
        session::left_queues(self.paths, self.user_id).await
    }

    fn name<'a>(&self, aside: &'a session::LeftQueue) -> &'a str {
        &aside.name
    }

    async fn look_into(&self, aside: &session::LeftQueue, rest: Option<&str>) -> Look {
        let Some(time) = ALL_STORES.checked_sub(self.began.elapsed()) else {
            return Look::TookTooLong;
        };
        let time = ONE_STORE.min(time);
        let until = Instant::now() + time.saturating_sub(ROOMS_ASKED);
        match rt::timeout(time, read_left(aside, rest, until)).await {
            Ok(Ok(Some(found))) => Look::Found(Box::new(found)),
            Ok(Ok(None)) => Look::Gone,
            Ok(Err(err)) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "could not look into a store set aside");
                Look::Unreadable
            }
            Err(_) => {
                tracing::warn!(why = %logsafe::TIMED_OUT, "could not look into a store set aside");
                Look::TookTooLong
            }
        }
    }

    async fn mark(&self, aside: &session::LeftQueue) {
        if !session::mark_queue_taken(aside).await {
            tracing::warn!("could not mark a store set aside as looked into");
        }
    }

    async fn note(&self) -> Result<Note> {
        read_note(self.client.state_store()).await
    }

    async fn write_note(&self, note: &Note) -> Result<()> {
        write_note(self.client.state_store(), note).await
    }

    async fn draft(&self, place: &Place) -> Result<String> {
        read_in(self.client.state_store(), place).await
    }

    async fn list(&self, places: &[&Place]) -> Result<()> {
        let store = self.client.state_store();
        let mut list = List::read(store).await?;
        let mut more = false;
        for place in places {
            more |= list.add(place);
        }
        if more {
            list.write(store).await?;
        }
        Ok(())
    }

    async fn write_draft(&self, place: &Place, text: String) -> Result<()> {
        write_in(self.client.state_store(), place, text).await
    }

    fn fenced(&self) -> bool {
        (self.fenced)()
    }
}

/// Whether this worker, or the whole page, may not write any more.
pub(super) fn fenced(fence: &AtomicBool) -> bool {
    fence.load(Ordering::SeqCst) || super::is_browser_write_fenced_any()
}

/// The session whose `store` this is has ended, and so much of what the app had is `unsent`: the
/// next one tells it with what waited in the queue. Whether that is noted now.
pub(super) async fn note_unsent(
    store: &DynStateStore,
    unsent: &Unsent,
    fenced: impl Fn() -> bool,
) -> Result<bool> {
    if unsent.is_empty() {
        return Ok(false);
    }
    let mut note = read_note(store).await?;
    note.untold.get_or_insert_default().unsent.add(unsent);
    if fenced() {
        return Ok(false);
    }
    write_note(store, &note).await?;
    Ok(true)
}

#[cfg(test)]
pub(super) async fn unsent_in(store: &DynStateStore) -> Unsent {
    let note = read_note(store).await.unwrap();
    note.untold.unwrap_or_default().unsent
}

/// The app has said it: no start says it again. Which stores were taken stays in the note.
pub(super) async fn told(client: &Client, fence: &AtomicBool) {
    let store = client.state_store();
    let written = async {
        let mut note = read_note(store).await?;
        if note.untold.take().is_none() || fenced(fence) {
            return Ok(());
        }
        write_note(store, &note).await
    };
    if let Err(err) = written.await {
        tracing::warn!(why = %logsafe::kind_any(&err), "could not note that what waited was told");
    }
}

/// Once the first answer of the server is in: tells the app what waited, by one of `tasks`, or that
/// nothing did.
pub(super) fn tell_in(
    tasks: &mut rt::JoinSet<()>,
    client: &Client,
    untold: Option<Untold>,
    events: &MatrixEventTx,
) {
    match untold {
        Some(untold) => {
            tasks.spawn(tell(client.clone(), untold, events.clone()));
        }
        None => {
            let _ = events.send(MatrixEvent::NothingWaited);
        }
    }
}

/// Tells the app what waited. The room list may still be coming: of a room that is not in it, the
/// server is asked.
async fn tell(client: Client, untold: Untold, events: MatrixEventTx) {
    let joined = |room: &str| {
        left::known_room(&client, room).is_ok_and(|room| room.state() == RoomState::Joined)
    };
    let mut rooms: BTreeMap<String, usize> = BTreeMap::new();
    for ((room, _), texts) in untold.texts {
        let there = rooms.entry(room).or_default();
        *there = there.saturating_add(texts);
    }
    let listed = match rooms.keys().all(|room| joined(room)) {
        true => None,
        false => left::server_joined(&client).await,
    };
    let mut waited = Waited {
        unsent: untold.unsent,
        earlier: untold.earlier,
        ..Waited::default()
    };
    for (room, texts) in rooms {
        // Without an answer nothing is said of having left it.
        let gone = !joined(&room)
            && listed
                .as_ref()
                .is_some_and(|listed| !RoomId::parse(&room).is_ok_and(|id| listed.contains(&id)));
        match gone {
            true => waited.gone = waited.gone.saturating_add(texts),
            false => waited.rooms.push((room, texts)),
        }
    }
    let _ = events.send(MatrixEvent::Waited(waited));
}

/// What the user sent and what still waits in the send queue, in all rooms or in some ([`Which`]):
/// a logout, or leaving them, would lose it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Queued {
    /// Nobody has looked yet, or the store cannot be read.
    #[default]
    Unknown,
    Nothing,
    /// So many messages; a file is one, with its preview and its caption. None of them, if only
    /// something else waits (a reaction, a change, a deletion), or if nobody has counted.
    Something(usize),
}

/// Does `look` ([`Queued::of_session`]) and tells the app for its `request`: the question whether
/// to leave stands until it knows. `before`: something waits for its turn before the send queue.
/// If the look panics, nobody knows.
pub(super) fn tell_queued(
    events: MatrixEventTx,
    request: u64,
    before: bool,
    look: impl Future<Output = (Queued, Vec<Place>)>,
) -> impl Future<Output = ()> {
    answer(
        "session::ask_queued",
        events,
        move |(queued, drafts): (Queued, _)| MatrixEvent::Queued {
            request: Some(request),
            queued: queued.or_before(before),
            drafts,
        },
        (Queued::Unknown, Vec::new()),
        look,
    )
}

/// Hand-written: how many there are is not told.
impl std::fmt::Debug for Queued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Nothing => "Nothing",
            Self::Something(_) => "Something",
        })
    }
}

impl Queued {
    async fn of(store: &DynStateStore, which: &Which) -> Result<Self> {
        let (mut something, mut messages) = (false, 0);
        let rooms = match which {
            Which::All => store.load_rooms_with_unsent_requests().await?,
            Which::These(rooms) => rooms.clone(),
        };
        for room in rooms {
            let requests = store.load_send_queue_requests(&room).await?;
            let dependents = store.load_dependent_queued_requests(&room).await?;
            let (is_some, so_many) = Self::found(requests, dependents);
            something |= is_some;
            messages += so_many;
        }
        Ok(match something {
            true => Self::Something(messages),
            false => Self::Nothing,
        })
    }

    /// Whether something of a room waits, and how many messages. The two are read one after the
    /// other: what goes out meanwhile can leave what the user did to it alone.
    fn found(
        requests: Vec<QueuedRequest>,
        dependents: Vec<DependentQueuedRequest>,
    ) -> (bool, usize) {
        // (Also where the user has deleted all of it since: it may be on its way.)
        let something = !requests.is_empty() || !dependents.is_empty();
        let all = waiting(requests, dependents);
        (something, all.iter().filter(|one| one.is_message()).count())
    }

    /// With what waits for its turn before it comes into the send queue, if anything does
    /// (`before`). In no number, as what the app knows itself (`App::unsent`).
    pub(super) fn or_before(self, before: bool) -> Self {
        match before {
            true => Self::Something(0),
            false => self,
        }
    }

    /// What the running session has in `which` rooms, and those of them and of their threads that
    /// have a draft, by what is `listed` there. If one of the two cannot be read nobody knows what
    /// waits: a draft is a message that is not sent, too.
    pub(super) async fn of_session(
        client: &Client,
        listed: &Listed,
        which: &Which,
    ) -> (Self, Vec<Place>) {
        let look = async {
            let store = client.state_store();
            let queued = Self::of(store, which).await?;
            // (A build that kept no list brought drafts back for these.)
            let also = read_note(store).await?.places;
            let until = Instant::now() + LOOK_INTO_ROOMS;
            let drafts = match which {
                Which::All => listed.places(client, also, until).await?,
                Which::These(rooms) => listed.places_in(store, rooms, also).await?,
            };
            Ok((queued, drafts))
        };
        Self::in_time(look).await
    }

    /// The same of a session that waits for a login again: it has no client. A tab that may
    /// not write (`fenced`) opens no store, and does not know.
    pub(super) async fn of_ended(
        paths: &Paths,
        passphrase: &str,
        fenced: bool,
    ) -> (Self, Vec<Place>) {
        if fenced {
            return (Self::Unknown, Vec::new());
        }
        let look = async {
            let Some(store) = session::open_state_store(paths, passphrase).await? else {
                let (places, all) = (Vec::new(), true);
                return Ok((Self::Nothing, There { places, all }));
            };
            let found = async {
                let queued = Self::of(&store, &Which::All).await?;
                let also = read_note(&store).await?.places;
                let until = Instant::now() + LOOK_INTO_ROOMS;
                let found = list::all_in(&store, also, Ask::Once, until).await?;
                let all = found.asked_to.is_none();
                let places = twice::only_drafts(&store, found.drafts).await?;
                Ok((queued, There { places, all }))
            };
            let found = found.await;
            let _ = store.close().await;
            found
        };
        Self::in_time(look).await
    }

    /// Tells the app that, for "Log out" on the form of that login.
    pub(super) async fn tell_of_ended(
        paths: &Paths,
        passphrase: &str,
        fence: &AtomicBool,
        events: &MatrixEventTx,
    ) {
        let (queued, drafts) = Self::of_ended(paths, passphrase, fenced(fence)).await;
        let _ = events.send(MatrixEvent::Queued {
            request: None,
            queued,
            drafts,
        });
    }

    /// Where not every room could be asked nobody knows what waits either.
    async fn in_time(look: impl Future<Output = Result<(Self, There)>>) -> (Self, Vec<Place>) {
        match rt::timeout(LOOK, look).await {
            Ok(Ok((queued, There { places, all: true }))) => return (queued, places),
            Ok(Ok((_, There { places, all: false }))) => return (Self::Unknown, places),
            Ok(Err(err)) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "could not look for what is not sent");
            }
            Err(_) => {
                tracing::warn!(why = %logsafe::TIMED_OUT, "could not look for what is not sent");
            }
        }
        (Self::Unknown, Vec::new())
    }
}

async fn read_note(store: &DynStateStore) -> Result<Note> {
    let Some(bytes) = store.get_custom_value(NOTE).await? else {
        return Ok(Note::default());
    };
    if bytes.len() > MAX_NOTE_BYTES {
        return Err(anyhow!("the note is too long"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn write_note(store: &DynStateStore, note: &Note) -> Result<()> {
    let bytes = serde_json::to_vec(note)?;
    // (It could not be read again.)
    if bytes.len() > MAX_NOTE_BYTES {
        return Err(anyhow!("the note is too long"));
    }
    store.set_custom_value_no_read(NOTE, bytes).await?;
    Ok(())
}

/// `there`, the draft of a place, with `text` above it. If it is in there already (a start
/// before this one ended half way), nothing changes. `None` if that is too long.
fn with_above(there: &str, text: &str) -> Option<String> {
    if there.trim().is_empty() {
        return Some(text.to_owned());
    }
    if holds(there, text) {
        return Some(there.to_owned());
    }
    let whole = format!("{text}\n\n{}", not_first(there));
    (whole.len() <= MAX_WHOLE).then_some(whole)
}

/// What an old store has.
#[derive(Default)]
pub(crate) struct Found {
    /// The texts that waited, as they were written, in that order.
    pub(crate) texts: Vec<(Place, String)>,
    pub(crate) unsent: Unsent,
    /// Its drafts, one for each place: those it had taken over itself, or all.
    pub(crate) drafts: Vec<(Place, String)>,
    /// What was not said of those.
    pub(crate) untold: Option<Untold>,
    /// The stores it had taken them from.
    pub(crate) taken: Vec<String>,
    /// See [`Waited::earlier`].
    pub(crate) earlier: bool,
    /// `texts` are here already: they are named only to tell them from the drafts.
    pub(crate) only_drafts: bool,
    /// See [`Note::rest`].
    pub(crate) asked_to: Option<String>,
    /// Those it had itself not come to the end of.
    pub(crate) rest: BTreeMap<String, String>,
}

/// `text` as it is written below another one: `//` stands for a `/` only where a message
/// begins.
fn not_first(text: &str) -> &str {
    match text.starts_with("//") {
        true => &text[1..],
        false => text,
    }
}

/// What comes back of an old store. The same each time it is read: nothing changes that store
/// any more.
#[derive(Default)]
struct Back {
    /// For each place, what goes into its draft.
    texts: Vec<(Place, String)>,
    untold: Untold,
}

impl Back {
    fn of(found: Found) -> Self {
        let mut back = Self {
            texts: Vec::new(),
            untold: found.untold.unwrap_or_default(),
        };
        // (Where they are now is seen as they are put there.)
        back.untold.drafts.clear();
        back.untold.earlier |= found.earlier;
        back.untold.unsent.add(&found.unsent);
        let mut waited: Vec<(Place, String)> = Vec::new();
        for (place, text) in found.texts {
            let room = back.texts.len() < MAX_PLACES;
            match back.put_below(&place, &text, room, MAX_DRAFT) {
                true => {
                    back.untold.count(place.clone(), 1);
                    waited.push((place, text));
                }
                false => back.untold.unsent.count(Kind::Text),
            }
        }
        if found.only_drafts {
            back = Self::default();
        }
        // A draft is what the user goes on with: below what they had sent already.
        let mut drafts = 0;
        for (place, text) in found.drafts {
            let text = without_waiting(&waited, &place, &text);
            if text.trim().is_empty() {
                continue;
            }
            match back.put_below(&place, text, drafts < MAX_PLACES, MAX_WHOLE) {
                true => drafts += 1,
                false => back.untold.unsent.count(Kind::Text),
            }
        }
        back
    }

    /// Puts `text` below what `place` has, as long as that is not longer than `most` then; if it
    /// has nothing yet, only where there is `room` for another place. False if it does not fit.
    fn put_below(&mut self, place: &Place, text: &str, room: bool, most: usize) -> bool {
        match self.texts.iter_mut().find(|(other, _)| other == place) {
            Some((_, above)) => {
                let text = not_first(text);
                if above.len() + 2 + text.len() > most {
                    return false;
                }
                above.push_str("\n\n");
                above.push_str(text);
            }
            None if !room || text.len() > most => return false,
            None => self.texts.push((place.clone(), text.to_owned())),
        }
        true
    }
}

/// `draft` without what of `waited` is in it as well, at its top: a message is taken out of its
/// draft only once the queue has it, and the session may end in between.
fn without_waiting<'a>(waited: &[(Place, String)], place: &Place, draft: &'a str) -> &'a str {
    let its: Vec<&str> = waited
        .iter()
        .filter(|(other, _)| other == place)
        .map(|(_, text)| text.as_str())
        .collect();
    // The longest end of them that it begins with, written as they stand in a draft.
    for (at, first) in its.iter().enumerate() {
        let below =
            |draft: &'a str, text: &&str| draft.strip_prefix("\n\n")?.strip_prefix(not_first(text));
        let rest = draft.strip_prefix(first);
        let rest = rest.and_then(|rest| its[at + 1..].iter().try_fold(rest, below));
        if let Some(rest) = rest
            && (rest.trim().is_empty() || rest.starts_with("\n\n"))
        {
            return rest.trim_start_matches('\n');
        }
    }
    draft
}

/// What the old store has; `None` if it is not there. `rest` and `until`: see [`Ask::After`] and
/// [`list::all_in`].
async fn read_left(
    left: &session::LeftQueue,
    rest: Option<&str>,
    until: Instant,
) -> Result<Option<Found>> {
    let Some(store) = session::open_queue(left).await? else {
        return Ok(None);
    };
    let ask = rest.map_or(Ask::All, Ask::After);
    let read = read(&store, left.gives_drafts.then_some(ask), until).await;
    // What fails to close goes with the last handle on it, here.
    let _ = store.close().await;
    let found = read?;
    Ok(Some(match left.only_drafts || rest.is_some() {
        true => Found {
            texts: found.texts,
            drafts: found.drafts,
            asked_to: found.asked_to,
            only_drafts: true,
            ..Found::default()
        },
        false => Found {
            earlier: !left.ended_here,
            ..found
        },
    }))
}

/// What waits in the send queue of `store`: the texts, and how much else there is.
async fn queue_in(store: &DynStateStore) -> Result<Found> {
    let mut found = Found::default();
    for room in store.load_rooms_with_unsent_requests().await? {
        let requests = store.load_send_queue_requests(&room).await?;
        let dependents = store.load_dependent_queued_requests(&room).await?;
        for one in waiting(requests, dependents) {
            one.goes_into(room.as_str(), &mut found);
        }
    }
    Ok(found)
}

/// `ask`: for all its drafts. Else only those it had taken over itself are read.
async fn read(store: &Arc<DynStateStore>, ask: Option<Ask<'_>>, until: Instant) -> Result<Found> {
    let mut found = queue_in(store).await?;
    // (Of the browser: no start of this session tells them any more.)
    let uploads = super::big_upload::notes::left::left_in(store).await?;
    found.unsent.files = found.unsent.files.saturating_add(uploads);
    let note = read_note(store).await?;
    match ask {
        Some(ask) => {
            let all = list::all_in(store, note.places, ask, until).await?;
            (found.drafts, found.asked_to) = (all.drafts, all.asked_to);
        }
        None => found.drafts = list::those_of(store, note.places).await?,
    }
    found.untold = note.untold;
    found.taken = note.taken;
    found.rest = note.rest;
    Ok(found)
}

/// One thing the user did that waited, with everything they did to it since.
struct Waiting {
    /// What its message is known by in the queue; of a file, not that of its uploads.
    id: OwnedTransactionId,
    at: MilliSecondsSinceUnixEpoch,
    what: What,
    /// The thread it is in, where that is kept beside its message ([`thread_beside`]).
    thread: Option<String>,
    reactions: usize,
}

enum What {
    Message(Box<RoomMessageEventContent>),
    Counted(Kind),
}

impl What {
    fn of(content: &SerializableEventContent) -> Self {
        let kind = match content.deserialize() {
            Ok(AnyMessageLikeEventContent::RoomMessage(message)) => match message.relates_to {
                Some(Relation::Replacement(_)) => Kind::Change,
                _ => return Self::Message(Box::new(message)),
            },
            _ => match content.raw().1 {
                "m.reaction" => Kind::Reaction,
                "m.sticker" => Kind::Sticker,
                "m.poll.start" | "org.matrix.msc3381.poll.start" => Kind::Poll,
                "m.poll.response" | "org.matrix.msc3381.poll.response" => Kind::Vote,
                _ => Kind::Other,
            },
        };
        Self::Counted(kind)
    }
}

impl Waiting {
    /// Whether it is a message of its own, and not something done to one.
    fn is_message(&self) -> bool {
        match self.what {
            What::Message(_) => true,
            What::Counted(kind) => matches!(kind, Kind::File | Kind::Sticker | Kind::Poll),
        }
    }

    /// `content` is what the user made of it.
    fn change(&mut self, content: &SerializableEventContent) {
        let What::Message(before) = &mut self.what else {
            return;
        };
        if let Ok(AnyMessageLikeEventContent::RoomMessage(after)) = content.deserialize() {
            before.msgtype = after.msgtype;
        }
    }

    fn goes_into(self, room: &str, found: &mut Found) {
        for _ in 0..self.reactions {
            found.unsent.count(Kind::Reaction);
        }
        let message = match self.what {
            What::Message(message) => message,
            What::Counted(kind) => return found.unsent.count(kind),
        };
        let (file, text) = match &message.msgtype {
            MessageType::Text(text) => (false, written_again(MsgKind::Text, &text.body)),
            MessageType::Notice(text) => (false, written_again(MsgKind::Notice, &text.body)),
            MessageType::Emote(text) => (false, written_again(MsgKind::Emote, &text.body)),
            MessageType::Image(file) => (true, caption(file.caption())),
            MessageType::File(file) => (true, caption(file.caption())),
            MessageType::Video(file) => (true, caption(file.caption())),
            MessageType::Audio(file) => (true, caption(file.caption())),
            MessageType::Location(_)
            | MessageType::ServerNotice(_)
            | MessageType::VerificationRequest(_)
            | _ => return found.unsent.count(Kind::Other),
        };
        if file {
            found.unsent.count(Kind::File);
        }
        if let Some(text) = text {
            let thread = match &message.relates_to {
                Some(Relation::Thread(thread)) => Some(thread.event_id.to_string()),
                _ => self.thread,
            };
            found.texts.push(((room.to_owned(), thread), text));
        }
    }
}

/// The thread of a file: the queue keeps what a file belongs to beside its message (`beside`, the
/// SDK's `extra_content`), and puts both together as they are sent. See `rooms::to_send::relation`.
fn thread_beside(beside: Option<&serde_json::Map<String, serde_json::Value>>) -> Option<String> {
    let place = beside?.get("m.relates_to")?;
    let thread = place.get("event_id")?.as_str()?;
    let known = place.get("rel_type")? == "m.thread" && <&EventId>::try_from(thread).is_ok();
    known.then(|| thread.to_owned())
}

fn caption(text: Option<&str>) -> Option<String> {
    written_again(MsgKind::Text, text?)
}

/// What waited in a room, in the order it was written. A file is several requests in the
/// queue (its preview, itself, its message), and what the user did to something that was
/// being sent is one of its own, beside it.
fn waiting(requests: Vec<QueuedRequest>, dependents: Vec<DependentQueuedRequest>) -> Vec<Waiting> {
    let mut all: Vec<Waiting> = Vec::new();
    let add = |all: &mut Vec<Waiting>, id: OwnedTransactionId, at, what| {
        all.push(Waiting {
            id,
            at,
            what,
            thread: None,
            reactions: 0,
        });
    };
    for request in requests {
        let at = request.created_at;
        match request.kind {
            QueuedRequestKind::Event {
                content,
                extra_content,
            } => all.push(Waiting {
                id: request.transaction_id,
                at,
                what: What::of(&content),
                thread: thread_beside(extra_content.as_ref()),
                reactions: 0,
            }),
            QueuedRequestKind::MediaUpload { related_to, .. } => {
                if !all.iter().any(|one| one.id == related_to) {
                    add(&mut all, related_to, at, What::Counted(Kind::File));
                }
            }
            QueuedRequestKind::Redaction { .. } => {
                let what = What::Counted(Kind::Deletion);
                add(&mut all, request.transaction_id, at, what);
            }
        }
    }
    for dependent in dependents {
        let at = dependent.created_at;
        let own = OwnedTransactionId::from(&*dependent.own_transaction_id);
        let parent = dependent.parent_transaction_id;
        let its =
            |all: &[Waiting], id: &OwnedTransactionId| all.iter().position(|one| one.id == *id);
        match dependent.kind {
            DependentQueuedRequestKind::FinishUpload {
                local_echo,
                extra_content,
                ..
            } => {
                let file = its(&all, &own).unwrap_or_else(|| {
                    // Its uploads are done.
                    add(&mut all, own, at, What::Counted(Kind::File));
                    all.len() - 1
                });
                all[file].what = What::Message(local_echo);
                all[file].thread = thread_beside(extra_content.as_ref());
            }
            DependentQueuedRequestKind::UploadFileOrThumbnail { related_to, .. } => {
                if its(&all, &related_to).is_none() {
                    add(&mut all, related_to, at, What::Counted(Kind::File));
                }
            }
            DependentQueuedRequestKind::EditEvent { new_content, .. } => {
                match its(&all, &parent) {
                    Some(changed) => all[changed].change(&new_content),
                    // What is changed was sent.
                    None => add(&mut all, own, at, What::Counted(Kind::Change)),
                }
            }
            DependentQueuedRequestKind::RedactEventWithReason { .. } => {
                match its(&all, &parent) {
                    // Deleted before it went: it is as if it had not been written.
                    Some(deleted) => drop(all.remove(deleted)),
                    None => add(&mut all, own, at, What::Counted(Kind::Deletion)),
                }
            }
            DependentQueuedRequestKind::ReactEvent { .. } => match its(&all, &parent) {
                Some(to) => all[to].reactions += 1,
                None => add(&mut all, own, at, What::Counted(Kind::Reaction)),
            },
        }
    }
    // The queue gives a message whose file is up before all others.
    all.sort_by_key(|one| one.at);
    all
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
