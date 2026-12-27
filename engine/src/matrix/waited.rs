//! What still waited in the send queue when a session ended for good. The login after that
//! gets stores of its own, and the old ones are set aside with their queue, which nobody sends
//! any more. So the texts in it come back as drafts, each in its room or thread, and what
//! cannot be a draft is counted: the app says it once ([`Waited`]).
//!
//! At no moment is a text without a place. The old store keeps what it has. Its drafts are
//! written into the new store first, then the note there ([`Note`]), which names it as taken,
//! and it is marked last; only then the next one is opened. A start that ends in between does
//! that store again: what a draft holds already does not come a second time ([`put`]), and a
//! store the note names is not read again, should the mark be all that is missing.
//!
//! Of an old store only the state store is opened, never a client on it, which would send.
//! One that does not open is left as it is, without a mark, and does not stop the session.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, RoomMessageEventContent};
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedTransactionId, RoomId};
use matrix_sdk::{Client, ComposerDraft, ComposerDraftType, RoomState};
use matrix_sdk_base::store::{
    DependentQueuedRequest, DependentQueuedRequestKind, DynStateStore, QueuedRequest,
    QueuedRequestKind, SerializableEventContent,
};
use matrix_sdk_base::{StateStoreDataKey, StateStoreDataValue};
use serde::{Deserialize, Serialize};

use super::drafts::holds;
use super::{MatrixEvent, MatrixEventTx, left, session};
use crate::format::written_again;
use crate::logsafe;
use crate::model::MsgKind;
use crate::paths::Paths;
use crate::rt;

/// Where the [`Note`] is kept in the store of the session that took the texts.
const NOTE: &[u8] = b"matrix-rat.waited";
/// The most of the note that is read back: far more than it can hold.
const MAX_NOTE_BYTES: usize = 1024 * 1024;
/// The most text of an old store that comes back into one draft, in bytes: no message can be
/// longer than this. Texts past it are counted.
const MAX_DRAFT: usize = 64 * 1024;
/// The most rooms and threads that get a draft of an old store. Texts for others are counted.
const MAX_PLACES: usize = 500;
/// So long the start of a session waits for one old store, and for all of them: a keyring may
/// be waiting for its password. Those left are read at the next start.
const ONE_STORE: Duration = Duration::from_secs(8);
const ALL_STORES: Duration = Duration::from_secs(20);

/// A room, and in it the thread that starts at that event.
type Place = (String, Option<String>);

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

/// Hand-written: neither the rooms nor how much it was.
impl std::fmt::Debug for Waited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waited").finish_non_exhaustive()
    }
}

/// How much waited that did not come back.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unsent {
    pub files: usize,
    pub changes: usize,
    pub deletions: usize,
    pub reactions: usize,
    pub votes: usize,
    pub polls: usize,
    pub stickers: usize,
    pub others: usize,
    /// Texts there was no more room for ([`MAX_DRAFT`]).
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

    fn add(&mut self, other: &Self) {
        for (count, more) in [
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
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Note {
    /// The stores whose texts are here ([`session::LeftQueue::name`]).
    taken: Vec<String>,
    /// Where they are. Should this session end for good as well, those still unsent go on to
    /// the next one from here.
    places: Vec<Place>,
    /// What the app has not said yet.
    untold: Option<Untold>,
}

/// [`Waited`] before it is known which rooms the account is in.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Untold {
    /// Where texts came back, and how many.
    texts: Vec<(Place, usize)>,
    unsent: Unsent,
    earlier: bool,
}

impl Untold {
    fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.unsent.is_empty()
    }

    fn count(&mut self, place: Place, more: usize) {
        match self.texts.iter_mut().find(|(other, _)| *other == place) {
            Some((_, texts)) => *texts = texts.saturating_add(more),
            None => self.texts.push((place, more)),
        }
    }

    fn add(&mut self, other: Self) {
        self.earlier |= other.earlier;
        self.unsent.add(&other.unsent);
        for (place, more) in other.texts {
            self.count(place, more);
        }
    }
}

/// Brings back what waited in the stores set aside at earlier logins of this account, as far
/// as that was not done yet, and says what the user is to be told ([`tell`]). At the start of
/// a session, before the app or the sync has anything to do with its store, and before old
/// logins are removed. Once it is `fenced`, nothing more is written.
pub(super) async fn take(
    client: &Client,
    paths: &Paths,
    user_id: &str,
    fenced: &(dyn Fn() -> bool + Sync),
) -> Option<Untold> {
    let store = client.state_store();
    let mut note = match read_note(store).await {
        Ok(note) => note,
        // Without it nobody knows what was taken already.
        Err(err) => {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not read the note of what waited");
            return None;
        }
    };
    let began = crate::time::Instant::now();
    // From the newest to the oldest, each above what is there: so the texts stand in the order
    // they were written, and what the user has begun since stands below them, also if one of
    // the stores can only be read at a later start.
    for left in session::left_queues(paths, user_id).await.into_iter().rev() {
        // (A page that ended in the middle of a login leaves two entries for one store.)
        if note.taken.contains(&left.name) {
            mark(&left, fenced).await;
            continue;
        }
        let Some(rest) = ALL_STORES.checked_sub(began.elapsed()) else {
            break;
        };
        let mut found = match rt::timeout(ONE_STORE.min(rest), read_left(&left)).await {
            Ok(Ok(Some(found))) => found,
            // It has no database (the browser removed it, say).
            Ok(Ok(None)) => continue,
            Ok(Err(err)) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "could not look into a store set aside");
                continue;
            }
            Err(_) => {
                tracing::warn!(why = %logsafe::TIMED_OUT, "could not look into a store set aside");
                continue;
            }
        };
        // One of those may have no mark.
        let taken = std::mem::take(&mut found.taken);
        let back = Back::of(found);
        // The next start does all of this store again.
        if let Err(err) = put_all(store, &back, fenced).await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not store what waited as drafts");
            break;
        }
        note.taken.push(left.name.clone());
        note.taken.extend(taken);
        for (place, _) in back.texts {
            if !note.places.contains(&place) {
                note.places.push(place);
            }
        }
        if !back.untold.is_empty() {
            note.untold.get_or_insert_default().add(back.untold);
        }
        if fenced() {
            break;
        }
        // Without the note the user is told in this run only; the drafts are there.
        if let Err(err) = write_note(store, &note).await {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not note what waited");
        }
        mark(&left, fenced).await;
    }
    note.untold
}

async fn put_all(
    store: &DynStateStore,
    back: &Back,
    fenced: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    for (place, text) in &back.texts {
        if fenced() {
            return Err(anyhow!("another page has the session"));
        }
        put(store, place, text).await?;
    }
    Ok(())
}

async fn mark(left: &session::LeftQueue, fenced: &(dyn Fn() -> bool + Sync)) {
    if !fenced() && !session::mark_queue_taken(left).await {
        tracing::warn!("could not mark a store set aside as looked into");
    }
}

/// Whether this worker, or the whole page, may not write any more.
pub(super) fn fenced(fence: &AtomicBool) -> bool {
    fence.load(Ordering::SeqCst) || super::is_browser_write_fenced_any()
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

/// Tells the app what waited, once the first answer of the server is in. The room list may
/// still be coming then: of a room that is not in it, the server is asked.
pub(super) async fn tell(client: Client, untold: Untold, events: MatrixEventTx) {
    let joined = |room: &str| {
        RoomId::parse(room)
            .ok()
            .and_then(|id| client.get_room(&id))
            .is_some_and(|room| room.state() == RoomState::Joined)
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
    store.set_custom_value_no_read(NOTE, bytes).await?;
    Ok(())
}

/// Puts `text` into the store as the draft of `place`, above what is there. If it is in there
/// already (a start before this one ended half way), nothing changes.
async fn put(store: &DynStateStore, place: &Place, text: &str) -> Result<()> {
    let room = RoomId::parse(&place.0).map_err(|_| anyhow!("invalid room id"))?;
    let root = match &place.1 {
        Some(root) => Some(EventId::parse(root).map_err(|_| anyhow!("invalid event id"))?),
        None => None,
    };
    let key = || StateStoreDataKey::ComposerDraft(&room, root.as_deref());
    let there = store.get_kv_data(key()).await?;
    let there = there
        .and_then(StateStoreDataValue::into_composer_draft)
        .map(|draft| draft.plain_text)
        .unwrap_or_default();
    let text = match there.trim().is_empty() {
        true => text.to_owned(),
        false if holds(&there, text) => return Ok(()),
        false => format!("{text}\n\n{}", not_first(&there)),
    };
    let draft = ComposerDraft {
        plain_text: text,
        html_text: None,
        draft_type: ComposerDraftType::NewMessage,
        attachments: Vec::new(),
    };
    store
        .set_kv_data(key(), StateStoreDataValue::ComposerDraft(draft))
        .await?;
    Ok(())
}

/// What an old store has.
#[derive(Default)]
struct Found {
    /// The texts that waited, as they were written, in that order.
    texts: Vec<(Place, String)>,
    unsent: Unsent,
    /// The drafts it had taken over itself and that were still there, one for each place.
    drafts: Vec<(Place, String)>,
    /// What was not said of those.
    untold: Option<Untold>,
    /// The stores it had taken them from.
    taken: Vec<String>,
    /// See [`Waited::earlier`].
    earlier: bool,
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
        back.untold.earlier |= found.earlier;
        back.untold.unsent.add(&found.unsent);
        for (place, text) in found.texts {
            match back.put_below(&place, &text) {
                true => back.untold.count(place, 1),
                false => back.untold.unsent.count(Kind::Text),
            }
        }
        // A draft is what the user goes on with: below what they had sent already.
        for (place, text) in found.drafts {
            if !back.put_below(&place, &text) {
                back.untold.unsent.count(Kind::Text);
            }
        }
        back
    }

    /// False if there is no room for it.
    fn put_below(&mut self, place: &Place, text: &str) -> bool {
        let places = self.texts.len();
        match self.texts.iter_mut().find(|(other, _)| other == place) {
            Some((_, above)) => {
                let text = not_first(text);
                if above.len() + 2 + text.len() > MAX_DRAFT {
                    return false;
                }
                above.push_str("\n\n");
                above.push_str(text);
            }
            None if places >= MAX_PLACES || text.len() > MAX_DRAFT => return false,
            None => self.texts.push((place.clone(), text.to_owned())),
        }
        true
    }
}

/// What the old store has; `None` if it is not there.
async fn read_left(left: &session::LeftQueue) -> Result<Option<Found>> {
    let Some(store) = session::open_queue(left).await? else {
        return Ok(None);
    };
    let read = read(&store).await;
    // What fails to close goes with the last handle on it, here.
    let _ = store.close().await;
    let mut found = read?;
    found.earlier = !left.ended_here;
    Ok(Some(found))
}

async fn read(store: &Arc<DynStateStore>) -> Result<Found> {
    let mut found = Found::default();
    for room in store.load_rooms_with_unsent_requests().await? {
        let requests = store.load_send_queue_requests(&room).await?;
        let dependents = store.load_dependent_queued_requests(&room).await?;
        for one in waiting(requests, dependents) {
            one.goes_into(room.as_str(), &mut found);
        }
    }
    let note = read_note(store).await?;
    for (room, thread) in note.places {
        let Ok(id) = RoomId::parse(&room) else {
            continue;
        };
        let root = thread.as_deref().and_then(|root| EventId::parse(root).ok());
        if thread.is_some() && root.is_none() {
            continue;
        }
        let key = StateStoreDataKey::ComposerDraft(&id, root.as_deref());
        let draft = store.get_kv_data(key).await?;
        let draft = draft.and_then(StateStoreDataValue::into_composer_draft);
        if let Some(draft) = draft.filter(|draft| !draft.plain_text.trim().is_empty()) {
            found.drafts.push(((room, thread), draft.plain_text));
        }
    }
    found.untold = note.untold;
    found.taken = note.taken;
    Ok(found)
}

/// One thing the user did that waited, with everything they did to it since.
struct Waiting {
    /// What its message is known by in the queue; of a file, not that of its uploads.
    id: OwnedTransactionId,
    at: MilliSecondsSinceUnixEpoch,
    what: What,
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
                _ => None,
            };
            found.texts.push(((room.to_owned(), thread), text));
        }
    }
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
            reactions: 0,
        });
    };
    for request in requests {
        let at = request.created_at;
        match request.kind {
            QueuedRequestKind::Event { content, .. } => {
                add(&mut all, request.transaction_id, at, What::of(&content));
            }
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
            DependentQueuedRequestKind::FinishUpload { local_echo, .. } => {
                match its(&all, &own) {
                    Some(file) => all[file].what = What::Message(local_echo),
                    // Its uploads are done.
                    None => add(&mut all, own, at, What::Message(local_echo)),
                }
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
