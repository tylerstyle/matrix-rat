//! Unsent text that survives a restart. It is kept in the SDK's state store (which is
//! encrypted like the rest of the session), one draft per room and one per thread, and beside
//! them the list of where there are any ([`list`]).
//!
//! When the server ends a session, the app says once more what it last had ([`LastDraft`]): what
//! was typed in the last second, or sent, never reached the store. With that written into it
//! ([`put_last`]) the store has all there is, also for a page that is loaded anew, and the next
//! login brings it back ([`super::waited`]). Each text has one owner: what the store has for
//! certain, and will give, the app lets go of ([`super::MatrixEvent::DraftsKept`]).

use std::collections::HashMap;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicU8;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, anyhow};
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedRoomId, RoomId};
use matrix_sdk::{Client, ComposerDraft, ComposerDraftType, Room};
use matrix_sdk_base::store::DynStateStore;
use matrix_sdk_base::{StateStoreDataKey, StateStoreDataValue};
use tokio::sync::OnceCell;

use super::waited::Place;
use super::{SdkResult, threads, waited};
use crate::logsafe;

pub(super) mod list;

/// How often a stored draft that cannot be read keeps what is written below it out of
/// the store (the UI tries again after a pause that grows): after that it is given up.
const READS: u8 = 3;

/// The draft that `stored` and `written` are together, where the user wrote `written`
/// without having seen `stored`: below it. Nothing is there twice: `stored` may end with
/// `written` already, which was then written there before a restart of the worker.
pub fn below_stored(stored: &str, written: &str) -> String {
    if stored.trim().is_empty() {
        written.to_owned()
    } else if written.trim().is_empty()
        || stored.trim() == written.trim()
        || stored
            .strip_suffix(written)
            .is_some_and(|above| above.ends_with("\n\n"))
    {
        stored.to_owned()
    } else {
        format!("{stored}\n\n{written}")
    }
}

/// Whether `draft` is one of the texts `text` was put together from (a blank line between them), or it all.
/// Blanks at the ends of either make no difference.
pub fn holds(text: &str, draft: &str) -> bool {
    let (text, draft) = (text.trim(), draft.trim());
    if draft.is_empty() {
        return text.is_empty();
    }
    let blank = |c: char| c != '\n' && c.is_whitespace();
    text.match_indices(draft).any(|(at, _)| {
        let before = text[..at].trim_end_matches(blank);
        let after = text[at + draft.len()..].trim_start_matches(blank);
        (before.is_empty() || before.ends_with("\n\n"))
            && (after.is_empty() || after.starts_with("\n\n"))
    })
}

/// What the store held for a conversation before the session wrote anything there: for the
/// UI, and for the drafts that go below it.
#[derive(Default)]
pub struct First {
    /// Read once, by whichever of the two comes first. Never after a draft that went below
    /// it: the UI would be told its own text as one from before.
    text: OnceCell<String>,
    /// The UI was told it, or has no need to be.
    told: AtomicBool,
    /// So many reads fail before one does not.
    #[cfg(test)]
    failing: Arc<AtomicU8>,
}

impl First {
    /// Reads it, unless that was done.
    pub async fn read(&self, room: &Room, thread: Option<&str>) -> Result<&String> {
        self.text
            .get_or_try_init(|| async {
                #[cfg(test)]
                testing::fail(&self.failing)?;
                load(room, thread).await
            })
            .await
    }

    /// What was read, for the UI: once.
    pub fn to_tell(&self) -> Option<String> {
        let text = self.text.get()?;
        (!self.told.swap(true, Ordering::Relaxed)).then(|| text.clone())
    }

    /// The UI is not told this one any more, whoever still reads it: they may find there what
    /// the UI wrote since.
    fn is_over(&self) {
        self.told.store(true, Ordering::Relaxed);
    }
}

/// What a session knows of the stored draft of one conversation.
#[derive(Default)]
struct Conversation {
    first: Arc<First>,
    /// The UI has opened it, and waits to be told.
    asked: bool,
    /// How often it could not be read as a draft was to go below it.
    unread: u8,
}

impl Conversation {
    /// `first` it is from now on.
    fn replace(&mut self, first: First) {
        self.first.is_over();
        self.first = Arc::new(first);
    }
}

/// The stored drafts of a session's rooms and threads (named as by [`threads::key`]).
#[derive(Default)]
pub struct StoredDrafts {
    conversations: HashMap<String, Conversation>,
    /// Where there are any.
    pub listed: list::Listed,
    /// [`First::failing`] of all conversations.
    #[cfg(test)]
    pub failing: Arc<AtomicU8>,
}

impl StoredDrafts {
    fn conversation(&mut self, room_id: &str, thread: Option<&str>) -> &mut Conversation {
        let key = threads::key(room_id, thread);
        #[cfg(test)]
        let failing = &self.failing;
        self.conversations
            .entry(key)
            .or_insert_with(|| Conversation {
                first: Arc::new(First {
                    #[cfg(test)]
                    failing: failing.clone(),
                    ..First::default()
                }),
                asked: false,
                unread: 0,
            })
    }

    /// What the UI is to be told of a conversation: to be read ([`First::read`]) and told
    /// ([`First::to_tell`]). `None` once it was told. One that cannot be read is told the
    /// next time that is asked, or once it was read for a draft that goes below it
    /// ([`Self::to_tell`]).
    pub fn tell(&mut self, room_id: &str, thread: Option<&str>) -> Option<Arc<First>> {
        let conversation = self.conversation(room_id, thread);
        conversation.asked = true;
        let first = &conversation.first;
        (!first.told.load(Ordering::Relaxed)).then(|| first.clone())
    }

    /// What [`Self::save`] read there that the UI has asked for and was not told yet: to be
    /// told now, or the user would not know what is above their draft. (Before it has asked it
    /// may not know the room yet: a draft kept from the session before goes to the store
    /// ahead of the room list.)
    pub fn to_tell(&self, room_id: &str, thread: Option<&str>) -> Option<String> {
        let conversation = self.conversations.get(&threads::key(room_id, thread))?;
        conversation.asked.then(|| conversation.first.to_tell())?
    }

    /// Stores `text` as [`save`] does. `below`: the UI does not know yet what is stored
    /// there ([`below_stored`]). If that cannot be read, `text` waits (the UI tries again),
    /// for it may be read the next time.
    pub async fn save(
        &mut self,
        room: &Room,
        thread: Option<&str>,
        text: String,
        below: bool,
    ) -> Result<()> {
        let listed = self.listed.clone();
        let place = (room.room_id().to_string(), thread.map(str::to_owned));
        let save = async |text: String| {
            let store = room.client();
            let store = store.state_store();
            if text.trim().is_empty() {
                return listed
                    .without(store, &place, save(room, thread, text))
                    .await;
            }
            listed.with(store, &place, save(room, thread, text)).await
        };
        let conversation = self.conversation(room.room_id().as_str(), thread);
        if !below {
            // The UI knows better from here on: there is nothing to tell it.
            conversation.replace(First {
                told: true.into(),
                ..First::default()
            });
            return save(text).await;
        }
        let first = conversation.first.clone();
        let text = match first.read(room, thread).await {
            Ok(stored) => below_stored(stored, &text),
            Err(err) if conversation.unread < READS => {
                conversation.unread += 1;
                return Err(err);
            }
            Err(err) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "a stored draft that cannot be read is replaced");
                // Nothing to go below from now on: what is read next is the user's own text.
                conversation.replace(First {
                    text: OnceCell::new_with(Some(String::new())),
                    ..First::default()
                });
                text
            }
        };
        save(text).await
    }

    /// What was read for each conversation and what the UI wrote went below: the store of a
    /// session that ends has both, and nobody else can tell them apart ([`put_last`]).
    pub fn firsts(&self) -> Firsts {
        let read = self.conversations.iter();
        let read = read.filter_map(|(key, it)| Some((key.clone(), it.first.text.get()?.clone())));
        Firsts(read.collect())
    }

    /// The room is gone: what is stored for it is told again, should it come back, by a new
    /// read ([`First::is_over`]).
    pub fn forget_room(&mut self, room_id: &str) {
        let in_room = threads::key(room_id, Some(""));
        self.conversations.retain(|key, conversation| {
            let stays = key != room_id && !key.starts_with(&in_room);
            if !stays {
                conversation.first.is_over();
            }
            stays
        });
    }
}

/// See [`StoredDrafts::firsts`].
#[derive(Clone, Default)]
pub struct Firsts(HashMap<String, String>);

/// The last the app has of a draft as its session ends ([`super::MatrixCmd::KeepDrafts`]).
#[derive(Clone, PartialEq, Eq)]
pub struct LastDraft {
    pub room_id: String,
    pub thread: Option<String>,
    /// Empty if it was sent or deleted.
    pub text: String,
    /// See [`super::MatrixCmd::SaveDraft`].
    pub below_stored: bool,
}

impl LastDraft {
    /// What the store is to hold. `first`: what it held before the UI wrote anything there.
    pub fn stored(self, first: &str) -> String {
        match self.below_stored {
            true => below_stored(first, &self.text),
            false => self.text,
        }
    }
}

/// Hand-written: neither where it is nor what it says.
impl std::fmt::Debug for LastDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastDraft")
            .field("in_thread", &self.thread.is_some())
            .field("bytes", &self.text.len())
            .field("below_stored", &self.below_stored)
            .finish_non_exhaustive()
    }
}

/// Writes `drafts` into the store of the session that has ended, whose [`Firsts`] these are:
/// each takes the place of what is stored there, or goes below what the user has not seen. One
/// that cannot be written, or not be read before, does not keep the others out. Nothing is
/// written once it is `fenced`.
///
/// Into `kept` goes each place once the store is known to have its draft, and to give it to the
/// next session ([`super::waited`]): so what this has come to holds also if it is given up in the
/// middle. The app lets go of these; all others it keeps itself.
pub(super) async fn put_last(
    store: &DynStateStore,
    Firsts(firsts): &Firsts,
    drafts: Vec<LastDraft>,
    fenced: impl Fn() -> bool,
    kept: &mut Vec<Place>,
) -> Result<()> {
    let mut outcome = Ok(());
    let mut last = Vec::new();
    for draft in drafts {
        let place = (draft.room_id.clone(), draft.thread.clone());
        if ids(&place).is_err() {
            continue;
        }
        let first = firsts.get(&threads::key(&place.0, place.1.as_deref()));
        let there = read_in(store, &place).await.map_err(|err| {
            outcome = Err(err);
        });
        // (What it goes below has to be known.)
        let first = match (first, &there) {
            (Some(first), _) => first.clone(),
            (None, Ok(there)) => there.clone(),
            (None, Err(())) if draft.below_stored => continue,
            (None, Err(())) => String::new(),
        };
        last.push((place, draft.stored(&first), there.ok()));
    }
    let gone = |text: &str| text.trim().is_empty();
    // Nobody finds a thread's draft that is not listed; and the rooms are asked for theirs only
    // as long as there is time.
    let listed = async {
        let mut list = list::List::read(store).await?;
        let mut changed = false;
        for (place, ..) in last.iter().filter(|(_, text, _)| gone(text)) {
            changed |= list.remove(place);
        }
        for (place, ..) in last.iter().filter(|(_, text, _)| !gone(text)) {
            changed |= list.add(place);
        }
        if changed {
            if fenced() {
                return Err(anyhow!(FENCED));
            }
            list.write(store).await?;
        }
        anyhow::Ok(list)
    };
    let listed = listed.await.unwrap_or_else(|err| {
        outcome = Err(err);
        list::List::default()
    });
    for (place, text, there) in last {
        let comes_back = gone(&text) || waited::comes_back(&listed, &place, &text);
        if there.as_ref() != Some(&text) {
            if fenced() {
                return Err(anyhow!(FENCED));
            }
            if let Err(err) = write_in(store, &place, text).await {
                outcome = Err(err);
                continue;
            }
        }
        if comes_back {
            kept.push(place);
        }
    }
    outcome
}

const FENCED: &str = "another page has the session";

fn ids((room, thread): &Place) -> Result<(OwnedRoomId, Option<OwnedEventId>)> {
    let room = RoomId::parse(room).map_err(|_| anyhow!("invalid room id"))?;
    Ok((room, thread_root(thread.as_deref())?))
}

/// The draft of `place` in a store that has no client; empty if there is none.
pub(super) async fn read_in(store: &DynStateStore, place: &Place) -> Result<String> {
    let (room, root) = ids(place)?;
    #[cfg(test)]
    testing::asked(store, "read", &place.0).await?;
    let key = StateStoreDataKey::ComposerDraft(&room, root.as_deref());
    let draft = store.get_kv_data(key).await?;
    let draft = draft.and_then(StateStoreDataValue::into_composer_draft);
    Ok(draft.map(as_text).unwrap_or_default())
}

/// Stores `text` there as the draft of `place`, as [`save`] does.
pub(super) async fn write_in(store: &DynStateStore, place: &Place, text: String) -> Result<()> {
    let (room, root) = ids(place)?;
    #[cfg(test)]
    testing::asked(store, "write", &place.0).await?;
    let key = StateStoreDataKey::ComposerDraft(&room, root.as_deref());
    if text.is_empty() {
        store.remove_kv_data(key).await?;
    } else {
        let draft = StateStoreDataValue::ComposerDraft(of_text(text));
        store.set_kv_data(key, draft).await?;
    }
    Ok(())
}

/// Always a new message: an edit is never stored, and of a reply only the text is (the UI does
/// not restore what it answered).
fn of_text(text: String) -> ComposerDraft {
    ComposerDraft {
        plain_text: text,
        html_text: None,
        draft_type: ComposerDraftType::NewMessage,
        attachments: Vec::new(),
    }
}

/// We never store an edit; one would not be text for a new message.
fn as_text(draft: ComposerDraft) -> String {
    match draft.draft_type {
        ComposerDraftType::Edit { .. } => String::new(),
        ComposerDraftType::NewMessage | ComposerDraftType::Reply { .. } => draft.plain_text,
    }
}

fn thread_root(thread: Option<&str>) -> Result<Option<OwnedEventId>> {
    thread
        .map(|root| EventId::parse(root).map_err(|_| anyhow!("invalid event id")))
        .transpose()
}

/// Stores `text` as the draft of the room, or of the thread that starts at `thread`.
/// Empty text removes what is stored.
pub async fn save(room: &Room, thread: Option<&str>, text: String) -> Result<()> {
    let root = thread_root(thread)?;
    if text.is_empty() {
        room.clear_composer_draft(root.as_deref()).await.sdk()?;
    } else {
        room.save_composer_draft(of_text(text), root.as_deref())
            .await
            .sdk()?;
    }
    Ok(())
}

/// The stored draft; empty if there is none.
pub async fn load(room: &Room, thread: Option<&str>) -> Result<String> {
    let root = thread_root(thread)?;
    let draft = room.load_composer_draft(root.as_deref()).await.sdk()?;
    Ok(draft.map(as_text).unwrap_or_default())
}

/// Removes the stored drafts of a room and of these threads, and of those of its threads that
/// are `listed`. Forgetting a room does not remove them, and afterwards the client has no room to
/// ask; so this goes to the store itself, and works before and after.
pub async fn forget(
    client: &Client,
    listed: &list::Listed,
    room_id: &str,
    threads: &[String],
) -> Result<()> {
    let room = &RoomId::parse(room_id).map_err(|_| anyhow!("invalid room id"))?;
    let store = client.state_store();
    let remove = |also: Vec<String>| async move {
        store
            .remove_kv_data(StateStoreDataKey::ComposerDraft(room, None))
            .await?;
        for thread in threads.iter().chain(&also) {
            // One that is no event id was never stored.
            if let Some(root) = thread_root(Some(thread)).ok().flatten() {
                store
                    .remove_kv_data(StateStoreDataKey::ComposerDraft(room, Some(&root)))
                    .await?;
            }
        }
        Ok(())
    };
    listed.without_room(store, room_id, remove).await
}

#[cfg(test)]
pub(super) mod testing {
    use super::{AtomicU8, DynStateStore, Ordering, Result, anyhow};

    const REFUSES: &[u8] = b"matrix-rat.test.refuses";

    /// From now on `store` refuses what `refuses` names, each as what is done and to what:
    /// "read" or "write" a room (its threads too) or the "list". After "hang" it never answers.
    pub async fn refuse(store: &DynStateStore, refuses: &[(&str, &str)]) {
        let refuses = serde_json::to_vec(refuses).expect("a list");
        let kept = store.set_custom_value_no_read(REFUSES, refuses).await;
        kept.expect("saved");
    }

    pub async fn asked(store: &DynStateStore, does: &str, to: &str) -> Result<()> {
        let Some(refuses) = store.get_custom_value(REFUSES).await? else {
            return Ok(());
        };
        let refuses: Vec<(String, String)> = serde_json::from_slice(&refuses)?;
        let is = |does: &str| refuses.iter().any(|one| *one == (does.into(), to.into()));
        if does == "write" && is("hang") {
            std::future::pending::<()>().await;
        }
        match is(does) {
            true => Err(anyhow!("refused")),
            false => Ok(()),
        }
    }

    /// Fails as long as `failing` says so.
    pub fn fail(failing: &AtomicU8) -> Result<()> {
        let left = failing.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        match left {
            Ok(_) => Err(anyhow!("busy")),
            Err(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::matrix::left::testing::Server;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, spawn};
    use crate::paths::Paths;

    #[test]
    fn a_draft_goes_below_the_stored_one_once() {
        assert_eq!(below_stored("", "new"), "new");
        assert_eq!(below_stored("old", ""), "old");
        assert_eq!(below_stored("old", "new"), "old\n\nnew");
        // It is there already: stored before a restart, or typed again.
        assert_eq!(below_stored("old\n\nnew", "new"), "old\n\nnew");
        assert_eq!(below_stored("old", "old"), "old");
        // It is not, where the stored one only ends with the same letters.
        assert_eq!(below_stored("renew", "new"), "renew\n\nnew");
    }

    /// What is stored was still read for the opening of a conversation as the UI wrote there
    /// what replaces it, or as it was given up, or as the room went and came back: that read
    /// tells nothing any more, for it finds the UI's own text.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_that_is_overtaken_tells_nothing() {
        let server = Server {
            joined: vec![ROOM],
            ..Server::default()
        };
        let client = server.client().await;
        let room = client
            .get_room(&RoomId::parse(ROOM).expect("a room id"))
            .expect("the account is in the room");
        for thread in [None, Some("$root:localhost")] {
            // The room came back.
            save(&room, thread, "old".to_owned()).await.expect("saved");
            let mut drafts = StoredDrafts::default();
            let before = drafts.tell(ROOM, thread).expect("not told yet");
            drafts.forget_room(ROOM);
            let after = drafts.tell(ROOM, thread).expect("told again");
            let written = drafts.save(&room, thread, "new".to_owned(), true).await;
            written.expect("saved");
            let read = before.read(&room, thread).await;
            assert_eq!(read.expect("it can be read"), "old\n\nnew");
            assert_eq!(before.to_tell(), None);
            assert_eq!(after.to_tell().as_deref(), Some("old"));

            // Replaced, and given up. (Also where the room goes after that.)
            for (below, goes) in [(false, false), (false, true), (true, false), (true, true)] {
                save(&room, thread, "old".to_owned()).await.expect("saved");
                let mut drafts = StoredDrafts::default();
                let before = drafts.tell(ROOM, thread).expect("not told yet");
                if below {
                    drafts.failing.store(READS + 1, Ordering::SeqCst);
                    for _ in 0..READS {
                        let saved = drafts.save(&room, thread, "new".to_owned(), true).await;
                        assert!(saved.is_err());
                    }
                }
                let written = drafts.save(&room, thread, "new".to_owned(), below).await;
                written.expect("saved");
                if goes {
                    drafts.forget_room(ROOM);
                }
                let read = before.read(&room, thread).await;
                assert_eq!(read.expect("it can be read"), "new");
                assert_eq!(
                    before.to_tell(),
                    None,
                    "below: {below}, the room goes: {goes}"
                );
            }
        }
    }

    /// Whatever is written while the UI does not know what is stored goes below that, each
    /// time anew; the UI is told what was there before, whenever that is read; and once it
    /// knows, what it writes replaces everything. In a room as in a thread.
    #[tokio::test(flavor = "multi_thread")]
    async fn drafts_written_before_the_ui_was_told_stay_below_the_stored_one() {
        let server = Server {
            joined: vec![ROOM],
            ..Server::default()
        };
        let client = server.client().await;
        let room = client
            .get_room(&RoomId::parse(ROOM).expect("a room id"))
            .expect("the account is in the room");
        for thread in [None, Some("$root:localhost")] {
            let stored = async || load(&room, thread).await.expect("it can be read");
            save(&room, thread, "old".to_owned()).await.expect("saved");
            let mut drafts = StoredDrafts::default();
            let to_tell = drafts.tell(ROOM, thread).expect("not told yet");
            let mut write = async |text: &str, below: bool| {
                let saved = drafts.save(&room, thread, text.to_owned(), below).await;
                saved.expect("saved");
            };
            write("ne", true).await;
            assert_eq!(stored().await, "old\n\nne");
            write("new", true).await;
            assert_eq!(stored().await, "old\n\nnew");
            // Sent, or deleted again.
            write("", true).await;
            assert_eq!(stored().await, "old");
            write("new", true).await;
            to_tell.read(&room, thread).await.expect("it can be read");
            assert_eq!(to_tell.to_tell().as_deref(), Some("old"));
            assert_eq!(to_tell.to_tell(), None, "told once");
            write("mine", false).await;
            assert_eq!(stored().await, "mine");
            write("", false).await;
            assert_eq!(stored().await, "");

            assert!(drafts.tell(ROOM, thread).is_none(), "told once");
            drafts.forget_room("!other:localhost");
            assert!(drafts.tell(ROOM, thread).is_none());
            drafts.forget_room(ROOM);
            assert!(drafts.tell(ROOM, thread).is_some(), "the room came back");
        }
    }

    const ROOM: &str = "!drafts:localhost";
    const OTHER: &str = "!other:localhost";
    const ROOT: &str = "$root:localhost";

    fn place(room: &str, thread: Option<&str>) -> Place {
        (room.to_owned(), thread.map(str::to_owned))
    }

    fn last((room_id, thread): Place, text: &str, below_stored: bool) -> LastDraft {
        LastDraft {
            room_id,
            thread,
            text: text.to_owned(),
            below_stored,
        }
    }

    /// The store that a session leaves, with what its rooms had.
    async fn ended(drafts: &[(Place, &str)]) -> Client {
        let server = Server {
            joined: vec![ROOM, OTHER],
            ..Server::default()
        };
        let client = server.client().await;
        for (place, text) in drafts {
            let kept = write_in(client.state_store(), place, (*text).to_owned()).await;
            kept.expect("saved");
        }
        client
    }

    async fn stored(client: &Client, place: Place) -> String {
        let there = read_in(client.state_store(), &place).await;
        there.expect("it can be read")
    }

    /// Whether it all went well, and what the store has for certain.
    async fn put(client: &Client, firsts: &Firsts, drafts: Vec<LastDraft>) -> (bool, Vec<Place>) {
        let mut kept = Vec::new();
        let store = client.state_store();
        let put = put_last(store, firsts, drafts, || false, &mut kept).await;
        (put.is_ok(), kept)
    }

    async fn listed(client: &Client) -> Vec<Place> {
        let list = list::List::read(client.state_store()).await;
        list.expect("it can be read").places()
    }

    /// The last the app has of its drafts goes into the store of the session that has ended: in
    /// place of what is there, or below what the user has not seen, whatever the worker had
    /// stored below that before. What was sent goes, and nobody else's draft does.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_last_drafts_go_into_the_store_of_a_session_that_has_ended() {
        let room = || place(ROOM, None);
        // Nothing was written there in this session.
        let none = Firsts::default();
        let client = ended(&[(place(OTHER, None), "another")]).await;
        for (there, text, below, after) in [
            ("old", "new", true, "old\n\nnew"),
            ("old\n\nnew", "new", true, "old\n\nnew"),
            ("old", "new", false, "new"),
            ("new", "new", false, "new"),
            ("old", "", false, ""),
            ("old", "", true, "old"),
            ("", "new", true, "new"),
        ] {
            let kept = write_in(client.state_store(), &room(), there.to_owned()).await;
            kept.expect("saved");
            let said = put(&client, &none, vec![last(room(), text, below)]).await;
            assert_eq!(said, (true, vec![room()]));
            assert_eq!(stored(&client, room()).await, after);
        }

        // Something was, below what the user has not seen.
        let client = ended(&[(room(), "old")]).await;
        let its = client.get_room(&RoomId::parse(ROOM).expect("a room id"));
        let its = its.expect("the account is in the room");
        let mut drafts = StoredDrafts::default();
        let saved = drafts.save(&its, None, "ne".to_owned(), true).await;
        saved.expect("saved");
        assert_eq!(stored(&client, room()).await, "old\n\nne");
        put(&client, &drafts.firsts(), vec![last(room(), "new", true)]).await;
        assert_eq!(stored(&client, room()).await, "old\n\nnew");

        // One whose name is none keeps nobody else out.
        let thread = place(ROOM, Some(ROOT));
        let no_thread = last(place(ROOM, Some("no event id")), "lost", false);
        let in_thread = last(thread.clone(), "in the thread", false);
        let said = put(&client, &none, vec![no_thread, in_thread]).await;
        assert_eq!(said, (true, vec![thread.clone()]));
        assert_eq!(stored(&client, thread.clone()).await, "in the thread");

        // Another page has the session: nothing is written any more.
        let late = vec![last(thread.clone(), "too late", false)];
        let mut kept = Vec::new();
        let store = client.state_store();
        let put = put_last(store, &none, late, || true, &mut kept).await;
        assert!(put.is_err() && kept.is_empty());
        assert_eq!(stored(&client, thread).await, "in the thread");
    }

    /// The app lets go only of what the store has for certain: a draft that cannot be read or
    /// written there is not named, and keeps no other out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_the_store_refuses_is_not_said_to_be_kept() {
        let (room, other) = (place(ROOM, None), place(OTHER, None));
        for (does, below, refused_too) in [
            ("write", false, "old"),
            ("read", true, "old"),
            // (What it replaces need not be known.)
            ("read", false, "mine"),
        ] {
            let client = ended(&[(room.clone(), "old")]).await;
            testing::refuse(client.state_store(), &[(does, ROOM)]).await;
            let drafts = vec![
                last(room.clone(), "mine", below),
                last(other.clone(), "here", true),
            ];
            let (well, kept) = put(&client, &Firsts::default(), drafts).await;
            assert!(!well);
            let both = vec![room.clone(), other.clone()];
            let is_kept = refused_too == "mine";
            assert_eq!(kept, both[usize::from(!is_kept)..], "{does}, {below}");
            testing::refuse(client.state_store(), &[]).await;
            assert_eq!(stored(&client, other.clone()).await, "here");
            assert_eq!(stored(&client, room.clone()).await, refused_too);
        }
    }

    /// Nobody would find the draft of a thread that is not on the list, also not one that was
    /// stored just so before. And it leaves the list as it is sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_is_kept_only_where_the_list_names_it() {
        let (room, thread) = (place(ROOM, None), place(ROOM, Some(ROOT)));
        let client = ended(&[(thread.clone(), "of a thread")]).await;
        let drafts = || {
            vec![
                last(room.clone(), "of a room", false),
                last(thread.clone(), "of a thread", false),
                last(place(OTHER, None), "", false),
            ]
        };
        testing::refuse(client.state_store(), &[("write", "list")]).await;
        let (well, kept) = put(&client, &Firsts::default(), drafts()).await;
        assert!(!well);
        assert_eq!(kept, [place(OTHER, None)], "there is no draft to be found");
        testing::refuse(client.state_store(), &[]).await;
        assert_eq!(listed(&client).await, []);
        let (well, kept) = put(&client, &Firsts::default(), drafts()).await;
        assert!(well && kept.len() == 3);
        assert_eq!(listed(&client).await, [room.clone(), thread.clone()]);
        let sent = vec![last(thread.clone(), "", false)];
        assert_eq!(
            put(&client, &Firsts::default(), sent).await,
            (true, vec![thread])
        );
        assert_eq!(listed(&client).await, [room]);
    }

    /// The time was up while one was being written: nobody knows whether that came to anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_is_still_being_written_is_not_said_to_be_kept() {
        let client = ended(&[]).await;
        let store = client.state_store();
        testing::refuse(store, &[("hang", OTHER)]).await;
        let drafts = vec![
            last(place(ROOM, None), "first", false),
            last(place(OTHER, None), "second", false),
            last(place(ROOM, Some(ROOT)), "third", false),
        ];
        let mut kept = Vec::new();
        let firsts = Firsts::default();
        let writes = put_last(store, &firsts, drafts, || false, &mut kept);
        let written = tokio::time::timeout(Duration::from_millis(500), writes).await;
        assert!(written.is_err());
        assert_eq!(kept, [place(ROOM, None)]);
    }

    /// The next store may have no room for it below all that waited.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_draft_that_may_be_too_long_to_come_back_is_not_said_to_be_kept() {
        let client = ended(&[]).await;
        for (len, comes_back) in [(100_000, true), (200_000, false)] {
            let long = last(place(ROOM, None), &"x".repeat(len), false);
            let (well, kept) = put(&client, &Firsts::default(), vec![long]).await;
            assert_eq!((well, kept.len() == 1), (true, comes_back));
            assert_eq!(stored(&client, place(ROOM, None)).await.len(), len);
        }
    }

    /// A stored draft that cannot be read is not written over at once: the next try may
    /// read it. It does not keep what the user writes out of the store for good. Given up, it
    /// is told as none: the user's own text is never taken for one from before.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stored_draft_that_cannot_be_read_is_given_up_after_a_few_tries() {
        let server = Server {
            joined: vec![ROOM],
            ..Server::default()
        };
        let client = server.client().await;
        let room = client
            .get_room(&RoomId::parse(ROOM).expect("a room id"))
            .expect("the account is in the room");
        let stored = async || load(&room, None).await.expect("it can be read");
        for given_up in [false, true] {
            save(&room, None, "old".to_owned()).await.expect("saved");
            let mut drafts = StoredDrafts::default();
            let _ = drafts.tell(ROOM, None);
            drafts
                .failing
                .store(READS + u8::from(given_up), Ordering::SeqCst);
            for _ in 0..READS {
                let saved = drafts.save(&room, None, "new".to_owned(), true).await;
                assert!(saved.is_err());
                assert_eq!(stored().await, "old");
                assert_eq!(drafts.to_tell(ROOM, None), None, "it may be read yet");
            }
            for (text, read) in [("new", "old\n\nnew"), ("newer", "old\n\nnewer")] {
                let saved = drafts.save(&room, None, text.to_owned(), true).await;
                saved.expect("saved");
                assert_eq!(stored().await, if given_up { text } else { read });
            }
            let told = if given_up { "" } else { "old" };
            assert_eq!(drafts.to_tell(ROOM, None).as_deref(), Some(told));
            assert_eq!(drafts.to_tell(ROOM, None), None, "told once");
        }
    }

    /// Waits for the room list, logging in if the worker asks for it; opens the shared
    /// test room and returns its id with the draft the worker reports for it.
    async fn open_first_room(
        handle: &MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
    ) -> (String, String) {
        let wait = async {
            let mut opened: Option<String> = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedLogin { .. } => handle.send(MatrixCmd::LoginPassword {
                        homeserver: std::env::var("MATRIX_RAT_TEST_HOMESERVER")
                            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned()),
                        username: std::env::var("MATRIX_RAT_TEST_USER")
                            .expect("MATRIX_RAT_TEST_USER"),
                        password: std::env::var("MATRIX_RAT_TEST_PASSWORD")
                            .expect("MATRIX_RAT_TEST_PASSWORD")
                            .into(),
                    }),
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if opened.is_none() => {
                        let joined = rooms
                            .into_iter()
                            // Always the same room: the order of the list differs
                            // between a first and a later start.
                            .find(|room| !room.is_pending() && room.name == "Test Lounge");
                        if let Some(room) = joined {
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room.id.clone(),
                                generation: 1,
                            });
                            opened = Some(room.id);
                        }
                    }
                    MatrixEvent::Draft {
                        room_id,
                        thread: None,
                        text,
                    } if opened.as_deref() == Some(room_id.as_str()) => return (room_id, text),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the room's draft")
    }

    async fn shut_down(handle: MatrixHandle, mut events: crate::matrix::MatrixEventRx) {
        handle.send(MatrixCmd::Shutdown);
        drop(handle);
        while events.recv().await.is_some() {}
    }

    /// A draft is saved right before the client stops, is there after a restart on the
    /// same store, and is gone after it was cleared. The user must have joined a room.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn draft_survives_a_restart_and_can_be_cleared() {
        let root = std::env::temp_dir().join(format!("matrix-rat-draft-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();

        // First run: nothing stored yet. The save is the last thing before the
        // shutdown, as when the app quits.
        let (handle, mut events) = spawn(paths.clone());
        let (room_id, text) = open_first_room(&handle, &mut events).await;
        assert_eq!(text, "");
        handle.send(MatrixCmd::SaveDraft {
            room_id: room_id.clone(),
            text: "unsent words\nsecond line".to_owned(),
            below_stored: false,
            tell: false,
        });
        shut_down(handle, events).await;

        // Second run on the same store: the draft is back. Then it is cleared.
        let (handle, mut events) = spawn(paths.clone());
        let (again, text) = open_first_room(&handle, &mut events).await;
        assert_eq!(again, room_id);
        assert_eq!(text, "unsent words\nsecond line");
        handle.send(MatrixCmd::SaveDraft {
            room_id: room_id.clone(),
            text: String::new(),
            below_stored: false,
            tell: false,
        });
        shut_down(handle, events).await;

        // Third run: nothing is stored any more.
        let (handle, mut events) = spawn(paths.clone());
        let (again, text) = open_first_room(&handle, &mut events).await;
        assert_eq!(again, room_id);
        assert_eq!(text, "");
        shut_down(handle, events).await;
        let _ = std::fs::remove_dir_all(root);
    }
}
