//! Unsent text that survives a restart. It is kept in the SDK's state store (which is
//! encrypted like the rest of the session), one draft per room and one per thread.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::{EventId, OwnedEventId};
use matrix_sdk::{Client, ComposerDraft, ComposerDraftType, Room};
use matrix_sdk_base::StateStoreDataKey;
use tokio::sync::OnceCell;

use super::{SdkResult, threads};
use crate::logsafe;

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

/// What a session knows of the stored draft of one conversation.
#[derive(Default)]
struct Conversation {
    /// The UI was told what is stored, or is about to be.
    told: bool,
    /// What the store held before the session wrote anything there, read once: for the
    /// UI, or for the first draft that goes below it, whichever comes first. Never after
    /// that draft: the UI would be told its own text as one from before.
    first: Arc<OnceCell<String>>,
    /// How often it could not be read as a draft was to go below it.
    unread: u8,
}

impl Conversation {
    /// `text` below what is `stored`, unless that could not be read: then `text` waits (the
    /// UI tries again), for it may be read the next time.
    fn below(&mut self, stored: Result<&String>, text: String) -> Result<String> {
        match stored {
            Ok(stored) => Ok(below_stored(stored, &text)),
            Err(err) if self.unread < READS => {
                self.unread += 1;
                Err(err)
            }
            Err(err) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "a stored draft that cannot be read is replaced");
                // Nothing to go below from now on: what is read next is the user's own text.
                let _ = self.first.set(String::new());
                Ok(text)
            }
        }
    }
}

/// The stored drafts of a session's rooms and threads (named as by [`threads::key`]).
#[derive(Default)]
pub struct StoredDrafts(HashMap<String, Conversation>);

impl StoredDrafts {
    /// Where to read ([`first`]) what the UI is to be told of a conversation. `None` if it
    /// was told already.
    pub fn tell(&mut self, room_id: &str, thread: Option<&str>) -> Option<Arc<OnceCell<String>>> {
        let conversation = self.0.entry(threads::key(room_id, thread)).or_default();
        (!std::mem::replace(&mut conversation.told, true)).then(|| conversation.first.clone())
    }

    /// Stores `text` as [`save`] does. `below`: the UI does not know yet what is stored
    /// there ([`below_stored`]).
    pub async fn save(
        &mut self,
        room: &Room,
        thread: Option<&str>,
        text: String,
        below: bool,
    ) -> Result<()> {
        let key = threads::key(room.room_id().as_str(), thread);
        let conversation = self.0.entry(key).or_default();
        if !below {
            // The UI knows better from here on.
            conversation.first = Arc::default();
            return save(room, thread, text).await;
        }
        let stored = conversation.first.clone();
        let text = conversation.below(first(&stored, room, thread).await, text)?;
        save(room, thread, text).await
    }

    /// The room is gone: what is stored for it is told again, should it come back.
    pub fn forget_room(&mut self, room_id: &str) {
        let in_room = threads::key(room_id, Some(""));
        self.0
            .retain(|key, _| key != room_id && !key.starts_with(&in_room));
    }
}

/// What the store held for a conversation before the session wrote there: read now, or
/// what was read then (`first` is the conversation's).
pub async fn first<'a>(
    first: &'a OnceCell<String>,
    room: &Room,
    thread: Option<&str>,
) -> Result<&'a String> {
    first.get_or_try_init(|| load(room, thread)).await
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
        // Always a new message: an edit is never stored, and of a reply only the text
        // is (the UI does not restore what it answered).
        let draft = ComposerDraft {
            plain_text: text,
            html_text: None,
            draft_type: ComposerDraftType::NewMessage,
            attachments: Vec::new(),
        };
        room.save_composer_draft(draft, root.as_deref())
            .await
            .sdk()?;
    }
    Ok(())
}

/// The stored draft; empty if there is none.
pub async fn load(room: &Room, thread: Option<&str>) -> Result<String> {
    let root = thread_root(thread)?;
    let draft = room.load_composer_draft(root.as_deref()).await.sdk()?;
    Ok(draft
        // We never store an edit; one would not be text for a new message.
        .filter(|draft| !matches!(draft.draft_type, ComposerDraftType::Edit { .. }))
        .map(|draft| draft.plain_text)
        .unwrap_or_default())
}

/// Removes the stored drafts of a room and of these threads. Forgetting a room does
/// not remove them, and afterwards the client has no room to ask; so this goes to
/// the store itself, and works before and after.
pub async fn forget(client: &Client, room_id: &str, threads: &[String]) -> Result<()> {
    let room_id = RoomId::parse(room_id).map_err(|_| anyhow!("invalid room id"))?;
    let store = client.state_store();
    store
        .remove_kv_data(StateStoreDataKey::ComposerDraft(&room_id, None))
        .await?;
    for thread in threads {
        // One that is no event id was never stored.
        if let Some(root) = thread_root(Some(thread)).ok().flatten() {
            store
                .remove_kv_data(StateStoreDataKey::ComposerDraft(&room_id, Some(&root)))
                .await?;
        }
    }
    Ok(())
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

    /// Whatever is written while the UI does not know what is stored goes below that, each
    /// time anew; the UI is told what was there before, whenever that is read; and once it
    /// knows, what it writes replaces everything. In a room as in a thread.
    #[tokio::test(flavor = "multi_thread")]
    async fn drafts_written_before_the_ui_was_told_stay_below_the_stored_one() {
        const ROOM: &str = "!drafts:localhost";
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
            let told = first(&to_tell, &room, thread).await;
            assert_eq!(told.expect("it can be read"), "old");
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

    /// A stored draft that cannot be read is not written over at once: the next try may
    /// read it. It does not keep what the user writes out of the store for good.
    #[test]
    fn a_stored_draft_that_cannot_be_read_is_given_up_after_a_few_tries() {
        let mut conversation = Conversation::default();
        for _ in 0..READS {
            let below = conversation.below(Err(anyhow!("busy")), "new".to_owned());
            assert!(below.is_err());
        }
        assert!(conversation.first.get().is_none(), "it may be read yet");
        let old = "old".to_owned();
        let read = conversation.below(Ok(&old), "new".to_owned());
        assert_eq!(read.expect("it was read"), "old\n\nnew");
        let given_up = conversation.below(Err(anyhow!("busy")), "new".to_owned());
        assert_eq!(given_up.expect("it is given up"), "new");
        // What is stored now is what was written: it is not read as one from before.
        assert_eq!(conversation.first.get().map(String::as_str), Some(""));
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
