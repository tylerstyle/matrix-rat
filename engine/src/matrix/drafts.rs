//! Unsent text that survives a restart. It is kept in the SDK's state store (which is
//! encrypted like the rest of the session), one draft per room and one per thread, and beside
//! them the list of where there are any ([`list`]). What is written there once the server has
//! ended the session is in [`last`].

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
use super::{SdkResult, threads};
use crate::logsafe;

pub(super) mod last;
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
    } else if written.trim().is_empty() || above_written(stored, written).is_some() {
        stored.to_owned()
    } else {
        format!("{stored}\n\n{written}")
    }
}

/// What is in `stored` without `written` at its end. (If two older stores had that, it is there
/// twice.)
pub fn without_written<'a>(mut stored: &'a str, written: &str) -> &'a str {
    while let Some(above) = above_written(stored, written) {
        stored = above;
    }
    stored
}

/// What stands above `written` in `stored`, if that ends with it.
fn above_written<'a>(stored: &'a str, written: &str) -> Option<&'a str> {
    if written.trim().is_empty() {
        None
    } else if stored.trim() == written.trim() {
        Some("")
    } else {
        stored.strip_suffix(written)?.strip_suffix("\n\n")
    }
}

/// Whether `draft` is one of the texts `text` was put together from (a blank line between them), or it all.
/// Blanks at the ends of either make no difference. (Who has written the same words twice has them
/// once by this: nobody can tell that from a draft that is there already.)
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
    /// The UI has written something below it.
    below: bool,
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
                below: false,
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
            Ok(stored) => {
                // (An older session had put the text there already, and the UI did not hear so:
                // what it writes next takes the place of that as well.)
                let before = match std::mem::replace(&mut conversation.below, true) {
                    false => without_written(stored, &text),
                    true => stored,
                };
                if before != stored {
                    let before = First {
                        text: OnceCell::new_with(Some(before.to_owned())),
                        ..First::default()
                    };
                    // (In one step: who is about to tell the UI the other one does, or this is told.)
                    if first.told.swap(true, Ordering::Relaxed) {
                        before.is_over();
                    }
                    conversation.replace(before);
                }
                below_stored(before, &text)
            }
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
    /// session that ends has both, and nobody else can tell them apart ([`last::put`]).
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
    if text.trim().is_empty() {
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
    if text.trim().is_empty() {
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

    /// What begins with the words that the stored one ends with may go on from it, and may be a
    /// message of its own. Nobody can tell here, so neither loses anything: once it is changed or
    /// taken back, what nobody has seen is still whole, and is told so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stored_draft_stays_whole_above_what_begins_with_the_same_words() {
        let server = Server {
            joined: vec![ROOM],
            ..Server::default()
        };
        let client = server.client().await;
        let room = client
            .get_room(&RoomId::parse(ROOM).expect("a room id"))
            .expect("the account is in the room");
        let ways = [
            (
                "Meeting at 3pm\n\nThanks",
                "Thanks\n\nCan we move it to 4pm?",
            ),
            ("Hi,", "Hi,\n\na question"),
        ];
        for thread in [None, Some("$root:localhost")] {
            for (there, written) in ways {
                save(&room, thread, there.to_owned()).await.expect("saved");
                let mut drafts = StoredDrafts::default();
                let _ = drafts.tell(ROOM, thread).expect("not told yet");
                for text in [written, "something else", ""] {
                    let saved = drafts.save(&room, thread, text.to_owned(), true).await;
                    saved.expect("saved");
                    let stored = load(&room, thread).await.expect("it can be read");
                    let both = match text {
                        "" => there.to_owned(),
                        text => format!("{there}\n\n{text}"),
                    };
                    assert_eq!(stored, both);
                }
                assert_eq!(drafts.to_tell(ROOM, thread).as_deref(), Some(there));
            }
        }
    }

    /// The store of a session that ended has what the UI wrote, which did not hear so, and keeps
    /// it: it is the first that the next session is given. What becomes of it there takes the place
    /// of that, and only what stands above it is told as from before. What merely reads the same
    /// while the user types is no such thing.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_an_older_session_has_put_there_is_not_there_twice_once_it_is_changed() {
        let server = Server {
            joined: vec![ROOM],
            ..Server::default()
        };
        let client = server.client().await;
        let room = client
            .get_room(&RoomId::parse(ROOM).expect("a room id"))
            .expect("the account is in the room");
        for thread in [None, Some("$root:localhost")] {
            let twice = ("old\n\nnew\n\nnew", "old");
            for (there, above) in [("old\n\nnew", "old"), ("new", ""), twice] {
                save(&room, thread, there.to_owned()).await.expect("saved");
                let mut drafts = StoredDrafts::default();
                let overtaken = drafts.tell(ROOM, thread).expect("not told yet");
                for text in ["new", "newer"] {
                    let saved = drafts.save(&room, thread, text.to_owned(), true).await;
                    saved.expect("saved");
                    let stored = load(&room, thread).await.expect("it can be read");
                    assert_eq!(stored, below_stored(above, text));
                }
                assert_eq!(overtaken.to_tell(), None);
                assert_eq!(drafts.to_tell(ROOM, thread).as_deref(), Some(above));
                assert_eq!(drafts.to_tell(ROOM, thread), None, "told once");
            }

            save(&room, thread, "old".to_owned()).await.expect("saved");
            let mut drafts = StoredDrafts::default();
            for text in ["ol", "old", "older"] {
                let saved = drafts.save(&room, thread, text.to_owned(), true).await;
                saved.expect("saved");
            }
            let stored = load(&room, thread).await.expect("it can be read");
            assert_eq!(stored, "old\n\nolder");
        }
    }

    /// Blanks alone are no draft for whoever looks for one, so none is stored.
    #[tokio::test(flavor = "multi_thread")]
    async fn blanks_are_not_stored_as_a_draft() {
        const ROOM: &str = "!room:localhost";
        let server = Server {
            joined: vec![ROOM],
            ..Server::default()
        };
        let client = server.client().await;
        let store = client.state_store();
        let place = (ROOM.to_owned(), None);
        let room = RoomId::parse(ROOM).unwrap();
        let there = async || {
            let key = StateStoreDataKey::ComposerDraft(&room, None);
            store.get_kv_data(key).await.unwrap().is_some()
        };
        let joined = client.get_room(&room).unwrap();
        for through_the_room in [false, true] {
            write_in(store, &place, "begun".to_owned()).await.unwrap();
            assert!(there().await);
            let blanks = " \n".to_owned();
            match through_the_room {
                true => save(&joined, None, blanks).await.unwrap(),
                false => write_in(store, &place, blanks).await.unwrap(),
            }
            assert!(!there().await, "{through_the_room}");
        }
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
            save: 1,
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
            save: 1,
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
