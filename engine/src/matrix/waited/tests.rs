use std::sync::atomic::AtomicUsize;

use matrix_sdk::ruma::UInt;
use matrix_sdk_base::store::{ChildTransactionId, IntoStateStore};
use serde_json::{Value, json};

use super::*;
use crate::matrix::left::testing::{ME, Server};

const ROOM: &str = "!waits:localhost";
const OTHER: &str = "!other:localhost";
const ROOT: &str = "$root:localhost";
const PASSPHRASE: &str = "unit-test-secret";

/// The data folder of an account that is logged in again, with old stores beside it.
struct Folder {
    paths: Paths,
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.paths.config_dir);
    }
}

impl Folder {
    fn new(tag: &str) -> Self {
        let root = crate::matrix::test_folder(&format!("waited-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self {
            paths: Paths {
                config_dir: root.clone(),
                data_dir: root.join("data"),
                log_dir: root.join("log"),
                runtime_dir: root.join("run"),
                profile: "test".into(),
            },
        }
    }

    fn session_file(&self, n: usize) -> std::path::PathBuf {
        let folder = format!("store.previous.{n}");
        self.paths.data_dir.join(folder).join("session.json")
    }

    /// The session file of the store set aside as number `n`.
    fn session(&self, n: usize) -> Value {
        serde_json::from_slice(&std::fs::read(self.session_file(n)).unwrap()).unwrap()
    }

    /// Sets a store of `user` aside as number `n`, and opens what holds its queue.
    async fn old(&self, n: usize, user: &str) -> Queue {
        self.old_of(n, user, &format!("DEVICE{n}")).await
    }

    async fn old_of(&self, n: usize, user: &str, device: &str) -> Queue {
        let file = self.session_file(n);
        let store = file.with_file_name("store");
        std::fs::create_dir_all(&store).unwrap();
        let session = json!({
            "homeserver": "http://localhost",
            "passphrase": PASSPHRASE,
            "auth": { "kind": "ended", "target": {
                "homeserver": "http://localhost", "user_id": user,
                "device_id": device, "kind": "password",
            }},
            "of_a_later_build": 7,
        });
        std::fs::write(&file, session.to_string()).unwrap();
        let old = Paths {
            data_dir: store.with_file_name(""),
            ..self.paths.clone()
        };
        let config = crate::matrix::sqlite_store_config(&old, PASSPHRASE);
        let store = matrix_sdk::SqliteStateStore::open_with_config(&config);
        Queue {
            store: store.await.unwrap().into_state_store(),
            written: 0,
        }
    }
}

/// The send queue of an old store.
struct Queue {
    store: Arc<DynStateStore>,
    written: u32,
}

impl Queue {
    /// The next moment.
    fn at(&mut self) -> MilliSecondsSinceUnixEpoch {
        self.written += 1;
        MilliSecondsSinceUnixEpoch(UInt::from(self.written))
    }

    async fn request(&mut self, room: &str, kind: QueuedRequestKind) -> OwnedTransactionId {
        let at = self.at();
        let id = OwnedTransactionId::from(format!("txn{}", self.written));
        let room = RoomId::parse(room).unwrap();
        let saved = self
            .store
            .save_send_queue_request(&room, id.clone(), at, kind, 0);
        saved.await.unwrap();
        id
    }

    async fn event(&mut self, room: &str, kind: &str, content: Value) -> OwnedTransactionId {
        self.request(room, of(kind, content).into()).await
    }

    async fn text(&mut self, room: &str, text: &str) -> OwnedTransactionId {
        self.event(room, MESSAGE, written(text)).await
    }

    async fn dependent(&mut self, parent: &OwnedTransactionId, kind: DependentQueuedRequestKind) {
        let at = self.at();
        let own = ChildTransactionId::from(format!("txn{}", self.written));
        self.dependent_as(parent, own, at, kind).await;
    }

    async fn dependent_as(
        &mut self,
        parent: &OwnedTransactionId,
        own: ChildTransactionId,
        at: MilliSecondsSinceUnixEpoch,
        kind: DependentQueuedRequestKind,
    ) {
        let room = RoomId::parse(ROOM).unwrap();
        let store = &self.store;
        let saved = store.save_dependent_queued_request(&room, parent, own, at, kind);
        saved.await.unwrap();
    }

    /// A file as the SDK queues it: its preview first, then itself, then its message.
    async fn file(&mut self, content: Value) -> OwnedTransactionId {
        let at = self.at();
        let message = OwnedTransactionId::from(format!("txn{}", self.written));
        let cache_key = matrix_sdk::media::MediaRequestParameters {
            source: matrix_sdk::ruma::events::room::MediaSource::Plain("mxc://a/b".into()),
            format: matrix_sdk::media::MediaFormat::File,
        };
        let preview = QueuedRequestKind::MediaUpload {
            content_type: "image/png".into(),
            cache_key: cache_key.clone(),
            thumbnail_source: None,
            related_to: message.clone(),
        };
        let preview = self.request(ROOM, preview).await;
        let upload = DependentQueuedRequestKind::UploadFileOrThumbnail {
            content_type: "image/png".into(),
            cache_key,
            related_to: message.clone(),
            parent_is_thumbnail_upload: true,
        };
        self.dependent(&preview, upload).await;
        let finish = DependentQueuedRequestKind::FinishUpload {
            local_echo: Box::new(serde_json::from_value(content).unwrap()),
            file_upload: preview.clone(),
            thumbnail_info: None,
            extra_content: None,
        };
        let own = ChildTransactionId::from(message.to_string());
        self.dependent_as(&preview, own, at, finish).await;
        message
    }

    /// How much waits in it.
    async fn waits(&self) -> usize {
        let mut count = 0;
        for room in self.store.load_rooms_with_unsent_requests().await.unwrap() {
            count += self
                .store
                .load_send_queue_requests(&room)
                .await
                .unwrap()
                .len();
        }
        count
    }
}

const MESSAGE: &str = "m.room.message";

fn written(text: &str) -> Value {
    json!({ "msgtype": "m.text", "body": text })
}

fn of(kind: &str, content: Value) -> SerializableEventContent {
    let raw = serde_json::from_value(content).unwrap();
    SerializableEventContent::from_raw(raw, kind.to_owned())
}

fn changed(text: &str) -> DependentQueuedRequestKind {
    DependentQueuedRequestKind::EditEvent {
        new_content: of(MESSAGE, written(text)),
        extra_content: None,
    }
}

fn deleted() -> DependentQueuedRequestKind {
    DependentQueuedRequestKind::RedactEventWithReason { reason: None }
}

/// The session after the login, in the rooms `joined`.
async fn session_in(joined: &[&'static str]) -> Client {
    let server = Server {
        joined: joined.to_vec(),
        server_joined: joined.to_vec(),
        ..Server::default()
    };
    server.client().await
}

async fn takes(client: &Client, folder: &Folder) -> Option<Untold> {
    take(client, &folder.paths, ME, &|| false).await
}

fn place(room: &str, thread: Option<&str>) -> Place {
    (room.to_owned(), thread.map(str::to_owned))
}

async fn draft(client: &Client, room: &str, thread: Option<&str>) -> String {
    let room = RoomId::parse(room).unwrap();
    let root = thread.map(|root| EventId::parse(root).unwrap());
    let key = StateStoreDataKey::ComposerDraft(&room, root.as_deref());
    let draft = client.state_store().get_kv_data(key).await.unwrap();
    let draft = draft.and_then(StateStoreDataValue::into_composer_draft);
    draft.map(|draft| draft.plain_text).unwrap_or_default()
}

async fn keeps_draft(client: &Client, room: &str, text: &str) {
    let store = client.state_store();
    let room = RoomId::parse(room).unwrap();
    let draft = ComposerDraft {
        plain_text: text.to_owned(),
        html_text: None,
        draft_type: ComposerDraftType::NewMessage,
        attachments: Vec::new(),
    };
    let key = StateStoreDataKey::ComposerDraft(&room, None);
    let value = StateStoreDataValue::ComposerDraft(draft);
    store.set_kv_data(key, value).await.unwrap();
}

async fn sends_draft(client: &Client, room: &str) {
    let room = RoomId::parse(room).unwrap();
    let key = StateStoreDataKey::ComposerDraft(&room, None);
    client.state_store().remove_kv_data(key).await.unwrap();
}

/// What the app is told.
async fn news(client: &Client, untold: Option<Untold>) -> Waited {
    let (events, mut told) = crate::matrix::matrix_event_channel();
    tell(client.clone(), untold.expect("something to tell"), events).await;
    match told.recv().await {
        Some(MatrixEvent::Waited(waited)) => waited,
        other => panic!("{other:?}"),
    }
}

/// Every text goes into the draft of its room or thread, in the order it was written, above what
/// is there; the old store keeps its own; and it is done once.
#[tokio::test(flavor = "multi_thread")]
async fn texts_that_waited_come_back_as_drafts_once() {
    let folder = Folder::new("once");
    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "first").await;
    old.text(OTHER, "elsewhere").await;
    let action = json!({ "msgtype": "m.emote", "body": "waves" });
    old.event(ROOM, MESSAGE, action).await;
    let mut reply = written("an answer");
    reply["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": "$asked:localhost" } });
    old.event(ROOM, MESSAGE, reply).await;
    let mut in_thread = written("in the thread");
    in_thread["m.relates_to"] = json!({ "rel_type": "m.thread", "event_id": ROOT });
    old.event(ROOM, MESSAGE, in_thread).await;

    let client = session_in(&[ROOM, OTHER]).await;
    keeps_draft(&client, OTHER, "begun since").await;
    let taken = takes(&client, &folder).await;
    let texts = "first\n\n/me waves\n\nan answer";
    assert_eq!(draft(&client, ROOM, None).await, texts);
    assert_eq!(draft(&client, ROOM, Some(ROOT)).await, "in the thread");
    assert_eq!(
        draft(&client, OTHER, None).await,
        "elsewhere\n\nbegun since"
    );
    let said = news(&client, taken).await;
    assert_eq!(
        said.rooms,
        [(OTHER.to_owned(), 1), (ROOM.to_owned(), 4)],
        "by room"
    );
    assert_eq!(
        (said.gone, said.unsent.is_empty(), said.earlier),
        (0, true, true)
    );

    // Nothing was taken out of the old store, nor out of its session file.
    assert_eq!(old.waits().await, 5);
    let session = folder.session(1);
    assert_eq!(session["queue_taken"], true);
    assert_eq!(session["of_a_later_build"], 7);
    assert_eq!(session["passphrase"], PASSPHRASE);

    // Told, sent, and started again.
    told(&client, &AtomicBool::new(false)).await;
    sends_draft(&client, ROOM).await;
    assert!(takes(&client, &folder).await.is_none());
    assert_eq!(draft(&client, ROOM, None).await, "");
}

/// What the app has not said yet, every start says again: it may have been closed before.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_not_told_is_told_at_the_next_start() {
    let folder = Folder::new("untold");
    folder.old(1, ME).await.text(ROOM, "hello").await;
    let client = session_in(&[ROOM]).await;
    let first = news(&client, takes(&client, &folder).await).await;
    let second = news(&client, takes(&client, &folder).await).await;
    assert!(first == second);
    assert_eq!(draft(&client, ROOM, None).await, "hello");
}

/// Everything else is counted: a file once, whatever its parts are.
#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_a_draft_is_counted() {
    let folder = Folder::new("counted");
    let mut old = folder.old(1, ME).await;
    let picture = |caption: Option<&str>| {
        let body = caption.unwrap_or("cat.png");
        json!({
            "msgtype": "m.image", "url": "mxc://a/b", "filename": "cat.png", "body": body,
        })
    };
    old.file(picture(None)).await;
    old.file(picture(Some("look at her"))).await;
    // One that is up already: its message waits.
    old.event(ROOM, MESSAGE, picture(Some("and him"))).await;
    let mut change = written("* better");
    change["m.new_content"] = written("better");
    change["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$sent:localhost" });
    old.event(ROOM, MESSAGE, change).await;
    let deletion = QueuedRequestKind::Redaction {
        redacts: "$sent:localhost".try_into().unwrap(),
        reason: None,
    };
    old.request(ROOM, deletion).await;
    let to = json!({ "rel_type": "m.annotation", "event_id": "$sent:localhost", "key": "+1" });
    let reaction = json!({ "m.relates_to": to });
    old.event(ROOM, "m.reaction", reaction).await;
    let vote = json!({
        "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll:localhost" },
        "org.matrix.msc3381.poll.response": { "answers": ["yes"] },
    });
    old.event(ROOM, "org.matrix.msc3381.poll.response", vote)
        .await;
    old.event(ROOM, "org.matrix.msc3381.poll.start", json!({}))
        .await;
    old.event(ROOM, "m.sticker", json!({})).await;
    let place = json!({ "msgtype": "m.location", "body": "here", "geo_uri": "geo:1,2" });
    old.event(ROOM, MESSAGE, place).await;
    old.event(ROOM, "org.example.unknown", json!({})).await;

    let client = session_in(&[ROOM]).await;
    let taken = takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, "look at her\n\nand him");
    let said = news(&client, taken).await;
    assert_eq!(said.rooms, [(ROOM.to_owned(), 2)]);
    let expected = Unsent {
        files: 3,
        changes: 1,
        deletions: 1,
        reactions: 1,
        votes: 1,
        polls: 1,
        stickers: 1,
        others: 2,
        texts: 0,
    };
    assert!(said.unsent == expected);
}

/// What the user did to a message while it was on its way is in the queue beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_changed_or_deleted_while_it_waited_comes_back_so() {
    let folder = Folder::new("changed");
    let mut old = folder.old(1, ME).await;
    let mut in_thread = written("first words");
    in_thread["m.relates_to"] = json!({ "rel_type": "m.thread", "event_id": ROOT });
    let edited = old.event(ROOM, MESSAGE, in_thread).await;
    let gone = old.text(ROOM, "never mind").await;
    let kept = old.text(ROOM, "kept").await;
    let caption = |text: &str| {
        json!({
            "msgtype": "m.image", "url": "mxc://a/b", "filename": "cat.png", "body": text,
        })
    };
    let file = old.file(caption("a cat")).await;
    let deleted_file = old.file(caption("a dog")).await;
    old.dependent(&edited, changed("second words")).await;
    old.dependent(&edited, changed("last words")).await;
    old.dependent(&gone, deleted()).await;
    let smile = DependentQueuedRequestKind::ReactEvent { key: "+1".into() };
    old.dependent(&kept, smile).await;
    let new_content = of(MESSAGE, caption("a black cat"));
    let new_caption = DependentQueuedRequestKind::EditEvent {
        new_content,
        extra_content: None,
    };
    old.dependent(&file, new_caption).await;
    old.dependent(&deleted_file, deleted()).await;
    // Of messages that were sent.
    let sent = OwnedTransactionId::from("sent");
    old.dependent(&sent, changed("too late")).await;
    old.dependent(&sent, deleted()).await;

    let client = session_in(&[ROOM]).await;
    let taken = takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, "kept\n\na black cat");
    assert_eq!(draft(&client, ROOM, Some(ROOT)).await, "last words");
    let said = news(&client, taken).await;
    let expected = Unsent {
        files: 1,
        reactions: 1,
        changes: 1,
        deletions: 1,
        ..Unsent::default()
    };
    assert!(said.unsent == expected);
}

/// The start ended after the first of two rooms had its draft: the next one does it all again,
/// and what is there already does not come twice, also below what was written since.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_ended_after_the_first_of_two_rooms_is_made_good_by_the_next() {
    for since in ["", "written since"] {
        let folder = Folder::new("half");
        let mut old = folder.old(1, ME).await;
        old.text(ROOM, "one").await;
        old.text(ROOM, "two").await;
        old.text(OTHER, "three").await;
        let client = session_in(&[ROOM, OTHER]).await;
        if !since.is_empty() {
            keeps_draft(&client, ROOM, since).await;
        }
        let store = client.state_store();
        put(store, &place(ROOM, None), "one\n\ntwo").await.unwrap();
        let there = draft(&client, ROOM, None).await;
        assert!(there.starts_with("one\n\ntwo") && there.ends_with(since));

        let taken = takes(&client, &folder).await;
        assert_eq!(draft(&client, ROOM, None).await, there);
        assert_eq!(draft(&client, OTHER, None).await, "three");
        let said = news(&client, taken).await;
        assert_eq!(said.rooms.iter().map(|(_, texts)| texts).sum::<usize>(), 3);
        assert_eq!(folder.session(1)["queue_taken"], true);
    }
}

/// The old store could not be marked: the new one knows that it has the texts.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_mark_at_the_old_store_nothing_comes_or_is_said_twice() {
    let folder = Folder::new("mark");
    folder.old(1, ME).await.text(ROOM, "hello").await;
    let before = std::fs::read(folder.session_file(1)).unwrap();
    let client = session_in(&[ROOM]).await;
    assert!(takes(&client, &folder).await.is_some());
    told(&client, &AtomicBool::new(false)).await;
    sends_draft(&client, ROOM).await;
    std::fs::write(folder.session_file(1), before).unwrap();

    assert!(takes(&client, &folder).await.is_none());
    assert_eq!(draft(&client, ROOM, None).await, "");
    assert_eq!(folder.session(1)["queue_taken"], true, "it is tried again");
}

/// A store that cannot be read is left as it is, and the others are read all the same. So is one
/// that is not there: none is made in its place.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_does_not_open_stays_and_stops_nothing() {
    let folder = Folder::new("damaged");
    for n in 1..=3 {
        folder
            .old(n, ME)
            .await
            .text(ROOM, &format!("number {n}"))
            .await;
    }
    let database = |n| {
        let store = folder.session_file(n).with_file_name("store");
        store.join(matrix_sdk::STATE_STORE_DATABASE_NAME)
    };
    for n in [1, 2] {
        for more in ["", "-wal", "-shm"] {
            let file = database(n)
                .with_file_name(format!("{}{more}", matrix_sdk::STATE_STORE_DATABASE_NAME));
            let _ = std::fs::remove_file(file);
        }
    }
    std::fs::write(database(1), "no database at all").unwrap();
    let client = session_in(&[ROOM]).await;
    takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, "number 3");
    assert_eq!(folder.session(1).get("queue_taken"), None);
    assert_eq!(folder.session(2).get("queue_taken"), None);
    assert!(!database(2).exists());
    assert_eq!(folder.session(3)["queue_taken"], true);
}

/// Another account's texts are neither shown nor counted, and stay.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_of_another_account_stays_its_own() {
    let folder = Folder::new("another");
    folder
        .old(1, "@bob:localhost")
        .await
        .text(ROOM, "of bob")
        .await;
    let client = session_in(&[ROOM]).await;
    assert!(takes(&client, &folder).await.is_none());
    assert_eq!(draft(&client, ROOM, None).await, "");
    assert_eq!(folder.session(1).get("queue_taken"), None);
}

/// Hundreds of messages come back. What is too long for a draft is counted.
#[tokio::test(flavor = "multi_thread")]
async fn many_texts_come_back_and_too_long_ones_are_counted() {
    let folder = Folder::new("many");
    let mut old = folder.old(1, ME).await;
    let texts: Vec<String> = (0..400).map(|n| format!("message {n}")).collect();
    for text in &texts {
        old.text(ROOM, text).await;
    }
    for n in 0..5 {
        let long = format!("{n}{}", "x".repeat(MAX_DRAFT / 3));
        old.text(OTHER, &long).await;
    }
    let client = session_in(&[ROOM, OTHER]).await;
    let taken = takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, texts.join("\n\n"));
    let long = draft(&client, OTHER, None).await;
    assert!(long.starts_with('0') && long.len() <= MAX_DRAFT);
    let said = news(&client, taken).await;
    assert_eq!(said.rooms, [(OTHER.to_owned(), 2), (ROOM.to_owned(), 400)]);
    assert_eq!(said.unsent.texts, 3);
}

/// A session that took texts ends for good itself: those still unsent go on to the next, those
/// that were sent do not come again.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_that_came_back_go_on_to_the_session_after_the_next() {
    let folder = Folder::new("chain");
    let mut oldest = folder.old(1, ME).await;
    oldest.text(ROOM, "to one").await;
    oldest.text(OTHER, "to another").await;
    // The second session is itself set aside then.
    let mut second = folder.old(2, ME).await;
    let note = Note {
        taken: vec!["DEVICE1/store.previous.1".to_owned()],
        places: vec![place(ROOM, None), place(OTHER, None)],
        untold: None,
    };
    write_note(&second.store, &note).await.unwrap();
    put(&second.store, &note.places[0], "to one").await.unwrap();
    second.text(ROOM, "written later").await;
    // (The oldest could not be marked then.)
    let client = session_in(&[ROOM, OTHER]).await;
    let taken = takes(&client, &folder).await;
    let there = draft(&client, ROOM, None).await;
    assert_eq!(there, "written later\n\nto one");
    assert_eq!(draft(&client, OTHER, None).await, "", "it was sent");
    assert_eq!(folder.session(1)["queue_taken"], true);
    let said = news(&client, taken).await;
    assert_eq!(said.rooms, [(ROOM.to_owned(), 1)], "the other was told");
}

/// A room the account is not in any more is told as that, by the server's word. While the server
/// does not say, nothing is claimed.
#[tokio::test(flavor = "multi_thread")]
async fn of_rooms_that_were_left_it_says_so() {
    let untold = Untold {
        texts: vec![
            (place(ROOM, None), 1),
            (place(OTHER, None), 2),
            (place(OTHER, Some(ROOT)), 1),
            (place("!late:localhost", None), 1),
        ],
        ..Untold::default()
    };
    let server = Server {
        joined: vec![ROOM],
        // One of them the room list does not have yet.
        server_joined: vec![ROOM, "!late:localhost"],
        ..Server::default()
    };
    let said = news(&server.client().await, Some(untold)).await;
    assert_eq!(said.gone, 3);
    let here = [("!late:localhost".to_owned(), 1), (ROOM.to_owned(), 1)];
    assert_eq!(said.rooms, here);
}

/// Two sessions ended with texts for the same room, and the start after them ends after any one
/// of its writes (as another page takes the session, or the app is killed): the next start
/// always leaves the same. Two equal messages are two.
#[tokio::test(flavor = "multi_thread")]
async fn wherever_a_start_ends_the_next_one_leaves_the_same() {
    let mut writes = 0;
    loop {
        let folder = Folder::new("step");
        let mut older = folder.old(1, ME).await;
        for (room, text) in [(ROOM, "ok"), (ROOM, "ok"), (OTHER, "to another")] {
            older.text(room, text).await;
        }
        let mut newer = folder.old(2, ME).await;
        newer.text(ROOM, "/later").await;
        newer.text(OTHER, "and later").await;
        let client = session_in(&[ROOM, OTHER]).await;
        keeps_draft(&client, ROOM, "begun since").await;

        let asked = AtomicUsize::new(0);
        let ended = || asked.fetch_add(1, Ordering::SeqCst) >= writes;
        take(&client, &folder.paths, ME, &ended).await;
        let all = asked.load(Ordering::SeqCst) <= writes;

        let untold = takes(&client, &folder).await;
        assert_eq!(
            draft(&client, ROOM, None).await,
            "ok\n\nok\n\n/later\n\nbegun since",
            "after {writes}"
        );
        let other = draft(&client, OTHER, None).await;
        assert_eq!(other, "to another\n\nand later", "after {writes}");
        let said = news(&client, untold).await;
        let rooms = [(OTHER.to_owned(), 2), (ROOM.to_owned(), 3)];
        assert_eq!(said.rooms, rooms, "after {writes}");
        for n in [1, 2] {
            assert_eq!(folder.session(n)["queue_taken"], true, "after {writes}");
        }
        if all {
            break;
        }
        writes += 1;
    }
    // Two drafts, the note and the mark of each store.
    assert_eq!(writes, 8);
}

/// The older of two stores could not be read at first (its keyring was locked, say): its texts
/// come later, above the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_opens_only_later_has_its_texts_above() {
    let folder = Folder::new("later");
    folder.old(1, ME).await.text(ROOM, "first").await;
    folder.old(2, ME).await.text(ROOM, "second").await;
    let (file, away) = (
        folder.session_file(1),
        folder.session_file(1).with_extension("away"),
    );
    std::fs::rename(&file, &away).unwrap();
    let client = session_in(&[ROOM]).await;
    takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, "second");
    std::fs::rename(&away, &file).unwrap();
    takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, "first\n\nsecond");
}

/// A folder that is gone leaves its number to the store of a later login, which is another one
/// to the note.
#[tokio::test(flavor = "multi_thread")]
async fn a_number_used_again_is_another_store() {
    let folder = Folder::new("number");
    folder.old(1, ME).await.text(ROOM, "first").await;
    let client = session_in(&[ROOM]).await;
    takes(&client, &folder).await;
    told(&client, &AtomicBool::new(false)).await;
    sends_draft(&client, ROOM).await;
    std::fs::remove_dir_all(folder.session_file(1).parent().unwrap()).unwrap();

    folder
        .old_of(1, ME, "ANOTHER")
        .await
        .text(ROOM, "second")
        .await;
    let said = news(&client, takes(&client, &folder).await).await;
    assert_eq!(said.rooms, [(ROOM.to_owned(), 1)]);
    assert_eq!(draft(&client, ROOM, None).await, "second");
}

/// Of the rooms and the texts nothing is printed.
#[test]
fn the_debug_output_of_what_waited_says_nothing_of_it() {
    let waited = Waited {
        rooms: vec![(ROOM.to_owned(), 77)],
        gone: 88,
        ..Waited::default()
    };
    assert_eq!(format!("{waited:?}"), "Waited { .. }");
}
