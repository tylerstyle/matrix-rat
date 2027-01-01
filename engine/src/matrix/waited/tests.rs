use std::collections::HashSet;
use std::sync::atomic::AtomicUsize;

use matrix_sdk::ruma::UInt;
use matrix_sdk_base::store::{ChildTransactionId, IntoStateStore};
use serde_json::{Value, json};

use super::*;
use crate::matrix::left::testing::{ME, Server};

mod twice;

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

impl Folder {
    /// The end of the session of number `n` was seen by a build that says so, or by one that
    /// does not.
    fn ended(&self, n: usize, gives_drafts: bool) {
        let mut session = self.session(n);
        session["queue_taken"] = false.into();
        if gives_drafts {
            session["gives_drafts"] = true.into();
        }
        std::fs::write(self.session_file(n), session.to_string()).unwrap();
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

    /// A draft, as the worker of the old session stored it, and whether that listed it (as
    /// builds before 1.9.5 do not).
    async fn draft(&self, place: &Place, text: &str, listed: bool) {
        if listed {
            let mut list = List::read(&self.store).await.unwrap();
            list.add(place);
            list.write(&self.store).await.unwrap();
        }
        let kept = write_in(&self.store, place, text.to_owned()).await;
        kept.unwrap();
    }

    /// The account was in these rooms.
    async fn is_in(&self, rooms: &[&str]) {
        let mut changes = matrix_sdk_base::StateChanges::default();
        for room in rooms {
            let id = RoomId::parse(room).unwrap();
            changes.add_room(matrix_sdk_base::RoomInfo::new(&id, RoomState::Joined));
        }
        self.store.save_changes(&changes).await.unwrap();
    }

    /// A file as the SDK queues it: its preview first, then itself, then its message.
    async fn file(&mut self, content: Value) -> OwnedTransactionId {
        self.file_beside(content, None).await
    }

    /// [`Self::file`], with `beside` kept beside its message, as this app does with its place.
    async fn file_beside(
        &mut self,
        content: Value,
        beside: Option<serde_json::Map<String, Value>>,
    ) -> OwnedTransactionId {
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
            extra_content: beside,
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
    take(client, &folder.paths, ME, &|| false).await.untold
}

/// Everywhere where the app is told that the store has drafts nobody knows of.
fn places(taken: &Taken) -> Vec<Place> {
    let each = taken.came_back.iter();
    let each = each.flat_map(|it| it.places.clone().expect("it can say where"));
    let places: std::collections::BTreeSet<Place> = each.collect();
    places.into_iter().collect()
}

/// Puts `text` above the draft that is there, as a start does.
async fn puts(store: &DynStateStore, place: &Place, text: &str) {
    let there = read_in(store, place).await.unwrap();
    let whole = with_above(&there, text).expect("it is short");
    write_in(store, place, whole).await.unwrap();
}

type Gives = fn() -> Look;

/// The stores of a start in which something fails.
struct Failing<'a> {
    all: OfSession<'a>,
    /// So many more notes the store takes: one before the drafts of an old store, and one after.
    notes: AtomicUsize,
    /// The draft of this room cannot be written.
    draft: Option<&'static str>,
    /// Nor can that of this one be read.
    unread: Option<&'static str>,
    /// What the look into the store set aside as number so and so gives.
    looks: Vec<(usize, Gives)>,
    /// After which room it was to go on, with each look.
    after: std::sync::Mutex<Vec<Option<String>>>,
}

fn failing<'a>(client: &'a Client, folder: &'a Folder) -> Failing<'a> {
    Failing {
        all: OfSession {
            client,
            paths: &folder.paths,
            user_id: ME,
            fenced: &|| false,
            began: Instant::now(),
        },
        notes: AtomicUsize::new(usize::MAX),
        draft: None,
        unread: None,
        looks: Vec::new(),
        after: std::sync::Mutex::default(),
    }
}

impl Stores for Failing<'_> {
    type Aside = session::LeftQueue;

    async fn asides(&self) -> Vec<session::LeftQueue> {
        self.all.asides().await
    }
    fn name<'a>(&self, aside: &'a session::LeftQueue) -> &'a str {
        self.all.name(aside)
    }
    async fn look_into(&self, aside: &session::LeftQueue, rest: Option<&str>) -> Look {
        self.after.lock().unwrap().push(rest.map(str::to_owned));
        let number = |n: usize| aside.name.ends_with(&format!(".{n}"));
        match self.looks.iter().find(|(n, _)| number(*n)) {
            Some((_, look)) => look(),
            None => self.all.look_into(aside, rest).await,
        }
    }
    async fn mark(&self, aside: &session::LeftQueue) {
        self.all.mark(aside).await;
    }
    async fn note(&self) -> Result<Note> {
        self.all.note().await
    }
    async fn write_note(&self, note: &Note) -> Result<()> {
        let left = self.notes.load(Ordering::Relaxed);
        let left = left.checked_sub(1);
        self.notes
            .store(left.ok_or(anyhow!("the disk is full"))?, Ordering::Relaxed);
        self.all.write_note(note).await
    }
    async fn draft(&self, place: &Place) -> Result<String> {
        match self.unread == Some(place.0.as_str()) {
            true => Err(anyhow!("it cannot be read")),
            false => self.all.draft(place).await,
        }
    }
    async fn list(&self, places: &[&Place]) -> Result<()> {
        self.all.list(places).await
    }
    async fn write_draft(&self, place: &Place, text: String) -> Result<()> {
        match self.draft == Some(place.0.as_str()) {
            true => Err(anyhow!("the disk is full")),
            false => self.all.write_draft(place, text).await,
        }
    }
    fn fenced(&self) -> bool {
        false
    }
}

fn place(room: &str, thread: Option<&str>) -> Place {
    (room.to_owned(), thread.map(str::to_owned))
}

async fn draft(client: &Client, room: &str, thread: Option<&str>) -> String {
    let draft = read_in(client.state_store(), &place(room, thread)).await;
    draft.unwrap()
}

async fn keeps_draft(client: &Client, room: &str, text: &str) {
    let room = place(room, None);
    let kept = write_in(client.state_store(), &room, text.to_owned()).await;
    kept.unwrap();
}

async fn sends_draft(client: &Client, room: &str) {
    keeps_draft(client, room, "").await;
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

/// The app waits for the worker's part, to tell its own with it. So it hears of it where there is
/// nothing, too.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_has_nothing_to_tell_says_so() {
    let client = session_in(&[ROOM]).await;
    for (untold, words) in [(None, "NothingWaited"), (Some(Untold::default()), "Waited")] {
        let (events, mut told) = crate::matrix::matrix_event_channel();
        let mut tasks = rt::JoinSet::new();
        tell_in(&mut tasks, &client, untold, &events);
        while tasks.join_next().await.is_some() {}
        // (The task is done, so it is there by now or never.)
        let event = told.try_recv().expect("it is told");
        assert_eq!(event.describe(), words);
        assert!(told.try_recv().is_err(), "{words}: once");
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

/// Whatever was a draft in a store whose session this build saw end is one again: in rooms, in
/// the threads that are listed, and below what waited in the same place. Nothing is said of it.
/// Once; and in a store that an older build left it stays, for what was sent since is there too.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_of_a_session_that_ended_come_back_once() {
    for gives_drafts in [true, false] {
        let folder = Folder::new(&format!("drafts-{gives_drafts}"));
        let mut old = folder.old(1, ME).await;
        old.is_in(&[ROOM, OTHER]).await;
        old.text(ROOM, "it waited").await;
        let in_thread = place(ROOM, Some(ROOT));
        let unlisted = place(OTHER, Some(ROOT));
        old.draft(&place(ROOM, None), "begun", true).await;
        old.draft(&place(OTHER, None), "of an older build", false)
            .await;
        old.draft(&in_thread, "begun in the thread", true).await;
        old.draft(&unlisted, "nobody can find it", false).await;
        // (An older build had the store again after this one had asked all rooms.)
        let mut list = List::read(&old.store).await.unwrap();
        list.says_all_rooms_were_asked();
        list.write(&old.store).await.unwrap();
        folder.ended(1, gives_drafts);

        let client = session_in(&[ROOM, OTHER]).await;
        keeps_draft(&client, OTHER, "since the login").await;
        let taken = take(&client, &folder.paths, ME, &|| false).await;
        let came_back = places(&taken);
        let said = news(&client, taken.untold).await;
        assert_eq!(said.rooms, [(ROOM.to_owned(), 1)], "the message");
        let is = async |room, thread| draft(&client, room, thread).await;
        if gives_drafts {
            assert_eq!(is(ROOM, None).await, "it waited\n\nbegun");
            let other = is(OTHER, None).await;
            assert_eq!(other, "of an older build\n\nsince the login");
            assert_eq!(is(ROOM, Some(ROOT)).await, "begun in the thread");
            let all = [place(OTHER, None), place(ROOM, None), in_thread.clone()];
            assert_eq!(came_back, all);
            let listed = List::read(client.state_store()).await.unwrap();
            let again = list::those_of(client.state_store(), listed.places()).await;
            assert_eq!(again.unwrap().len(), 3, "they are listed here too");
        } else {
            assert_eq!(is(ROOM, None).await, "it waited");
            assert_eq!(is(OTHER, None).await, "since the login");
            assert_eq!(is(ROOM, Some(ROOT)).await, "");
            assert_eq!(came_back, [place(ROOM, None)]);
        }
        assert_eq!(is(OTHER, Some(ROOT)).await, "");

        // Sent, and started again.
        told(&client, &AtomicBool::new(false)).await;
        sends_draft(&client, ROOM).await;
        sends_draft(&client, OTHER).await;
        assert!(takes(&client, &folder).await.is_none());
        assert_eq!(is(ROOM, None).await, "");
        assert_eq!(is(OTHER, None).await, "");
    }
}

/// Of drafts alone nothing is said, and those of another account stay where they are.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_that_come_back_are_no_news_and_stay_with_their_account() {
    let folder = Folder::new("drafts-only");
    for (n, user, text) in [(1, ME, "mine"), (2, "@bob:localhost", "of bob")] {
        let old = folder.old(n, user).await;
        old.is_in(&[ROOM]).await;
        old.draft(&place(ROOM, None), text, true).await;
        folder.ended(n, true);
    }
    let client = session_in(&[ROOM]).await;
    // The app has to hear where it is until it has answered, or it may go by a drafts file that
    // knows nothing of it.
    for _ in 0..2 {
        let taken = take(&client, &folder.paths, ME, &|| false).await;
        assert_eq!(places(&taken), [place(ROOM, None)]);
        let said = news(&client, taken.untold).await;
        assert!(said.is_empty());
        assert_eq!(draft(&client, ROOM, None).await, "mine");
    }
    told(&client, &AtomicBool::new(false)).await;
    let taken = take(&client, &folder.paths, ME, &|| false).await;
    assert!(taken.untold.is_none() && taken.came_back.is_empty());
    assert_eq!(folder.session(1)["queue_taken"], true);
    assert_eq!(folder.session(2)["queue_taken"], false);
    assert_eq!(folder.session(2)["gives_drafts"], true);
}

/// 1.9.4 was started after the end of a session, and took what waited there: it knows nothing of
/// the drafts, and leaves them with the word that they are to come. They do, once; the message
/// does not come again, also not where it still was a draft as well.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_that_an_older_build_left_behind_still_come_back() {
    let folder = Folder::new("left-behind");
    let mut old = folder.old(1, ME).await;
    old.is_in(&[ROOM, OTHER]).await;
    old.text(ROOM, "it waited").await;
    old.text(OTHER, "this, too").await;
    old.draft(&place(ROOM, None), "it waited\n\nbegun", true)
        .await;
    old.draft(&place(OTHER, None), "this, too", true).await;
    folder.ended(1, true);
    let mut session = folder.session(1);
    session["queue_taken"] = true.into();
    std::fs::write(folder.session_file(1), session.to_string()).unwrap();

    let client = session_in(&[ROOM, OTHER]).await;
    // (As that build notes it.)
    let note = json!({ "taken": ["DEVICE1/store.previous.1"], "places": [[ROOM, null]] });
    let there = client.state_store();
    let there = there.set_custom_value_no_read(NOTE, note.to_string().into_bytes());
    there.await.unwrap();
    keeps_draft(&client, ROOM, "since the login").await;
    let said = news(&client, takes(&client, &folder).await).await;
    assert!(said.is_empty());
    let there = draft(&client, ROOM, None).await;
    assert_eq!(there, "begun\n\nsince the login");
    assert_eq!(draft(&client, OTHER, None).await, "");
    let session = folder.session(1);
    assert_eq!(session["queue_taken"], true);
    assert_eq!(session.get("gives_drafts"), None);
    assert_eq!(session["of_a_later_build"], 7);

    told(&client, &AtomicBool::new(false)).await;
    sends_draft(&client, ROOM).await;
    assert!(takes(&client, &folder).await.is_none());
    assert_eq!(draft(&client, ROOM, None).await, "");
}

/// With very many rooms there is no time to ask them all for a draft that no list names: the
/// next start goes on with them, without what is here already. The store gets its mark once they
/// were all asked, or if a start comes no further.
#[tokio::test(flavor = "multi_thread")]
async fn the_rooms_that_could_not_be_asked_in_time_are_asked_at_the_next_start() {
    const BEFORE: &str = "!before:localhost";
    for comes_further in [true, false] {
        let folder = Folder::new("rest");
        let mut old = folder.old(1, ME).await;
        old.text(ROOM, "it waited").await;
        old.is_in(&[ROOM, OTHER]).await;
        old.draft(&place(ROOM, None), "begun", true).await;
        old.draft(&place(OTHER, None), "of an older build", false)
            .await;
        folder.ended(1, true);
        let client = session_in(&[ROOM, OTHER]).await;
        let mut stores = failing(&client, &folder);
        let to_room: Gives = || {
            Look::Found(Box::new(Found {
                texts: vec![(place(ROOM, None), "it waited".to_owned())],
                drafts: vec![(place(ROOM, None), "begun".to_owned())],
                asked_to: Some(BEFORE.to_owned()),
                ..Found::default()
            }))
        };
        stores.looks = vec![(1, to_room)];
        let taken = bring_back(&stores).await;
        assert_eq!(news(&client, taken.untold).await.rooms.len(), 1);
        assert_eq!(folder.session(1)["queue_taken"], false);
        told(&client, &AtomicBool::new(false)).await;
        sends_draft(&client, ROOM).await;

        if comes_further {
            stores.looks.clear();
        }
        let taken = bring_back(&stores).await;
        let after = stores.after.lock().unwrap().clone();
        assert_eq!(after, [None, Some(BEFORE.to_owned())]);
        let there = draft(&client, OTHER, None).await;
        match comes_further {
            true => {
                assert_eq!(places(&taken), [place(OTHER, None)]);
                assert_eq!(there, "of an older build");
                assert_eq!(draft(&client, ROOM, None).await, "", "it was sent");
            }
            false => assert_eq!(there, ""),
        }
        assert_eq!(folder.session(1)["queue_taken"], true);
        assert!(
            read_note(client.state_store())
                .await
                .unwrap()
                .rest
                .is_empty()
        );
    }
}

/// A message leaves its draft once the queue has it. As the session ended just then, the store
/// has it as both: it is one text.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_was_still_a_draft_as_well_comes_back_once() {
    for (waited, kept, after) in [
        (&["hello"][..], "hello", "hello"),
        (&["one", "two"], "two\n\nbelow it", "one\n\ntwo\n\nbelow it"),
        (&["one", "two"], "one\n\ntwo", "one\n\ntwo"),
        // Below another one the first of two slashes goes, that stand for the one of a message.
        (&["one", "/two"], "//two", "one\n\n/two"),
        (
            &["one", "/two"],
            "//two\n\nbelow it",
            "one\n\n/two\n\nbelow it",
        ),
        (
            &["/one", "/two"],
            "//one\n\n/two\n\n/x",
            "//one\n\n/two\n\n/x",
        ),
        // Another text that only begins like it.
        (&["hello"], "hello there", "hello\n\nhello there"),
        (&["one", "two"], "one", "one\n\ntwo\n\none"),
    ] {
        let folder = Folder::new("as-both");
        let mut old = folder.old(1, ME).await;
        for text in waited {
            old.text(ROOM, text).await;
        }
        old.draft(&place(ROOM, None), kept, true).await;
        folder.ended(1, true);
        let client = session_in(&[ROOM]).await;
        takes(&client, &folder).await;
        assert_eq!(draft(&client, ROOM, None).await, after);
    }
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

/// A note may say that something was not told, and not what: that is no news.
#[tokio::test(flavor = "multi_thread")]
async fn of_nothing_that_was_not_told_nothing_is_said() {
    let folder = Folder::new("nothing-untold");
    let client = session_in(&[ROOM]).await;
    let store = client.state_store();
    let nothing = Note {
        untold: Some(Untold::default()),
        ..Note::default()
    };
    let nothing = serde_json::to_vec(&nothing).unwrap();
    for raw in [nothing, br#"{"untold":{}}"#.to_vec()] {
        store.set_custom_value_no_read(NOTE, raw).await.unwrap();
        assert!(read_note(store).await.unwrap().untold.is_some());
        assert!(takes(&client, &folder).await.is_none());
    }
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
    // Two that went around the queue, as big ones do in the browser.
    crate::matrix::big_upload::notes::left::leave_in(&old.store, 2).await;
    // Before a logout: the three pictures, the poll, the sticker and the place are messages.
    let queued = Queued::of(&old.store, &Which::All).await.unwrap();
    assert_eq!(queued, Queued::Something(6));

    let client = session_in(&[ROOM]).await;
    let taken = takes(&client, &folder).await;
    assert_eq!(draft(&client, ROOM, None).await, "look at her\n\nand him");
    let said = news(&client, taken).await;
    assert_eq!(said.rooms, [(ROOM.to_owned(), 2)]);
    let expected = Unsent {
        voice: 0,
        files: 5,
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
        puts(client.state_store(), &place(ROOM, None), "one\n\ntwo").await;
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

/// The session's store cannot take the note that the drafts are there: the old store counts as not
/// looked into then, for should this session end for good, nothing else knows where they are. Nor
/// is the user told of it. The next start finds them there already. If it cannot even take the one
/// before them, it gets none.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_note_the_old_store_is_not_marked() {
    for notes in [0, 1] {
        let folder = Folder::new(&format!("note-{notes}"));
        folder.old(1, ME).await.text(ROOM, "first").await;
        folder.old(2, ME).await.text(ROOM, "second").await;
        let client = session_in(&[ROOM]).await;
        let mut stores = failing(&client, &folder);
        stores.notes = AtomicUsize::new(notes);
        let taken = bring_back(&stores).await;
        assert!(taken.untold.is_none());
        let (there, text) = match notes {
            0 => (vec![], ""),
            _ => (vec![place(ROOM, None)], "second"),
        };
        assert_eq!(places(&taken), there, "the app hears of it all the same");
        assert_eq!(folder.session(2).get("queue_taken"), None);
        assert_eq!(folder.session(1).get("queue_taken"), None);
        assert_eq!(draft(&client, ROOM, None).await, text, "the next one waits");

        let taken = takes(&client, &folder).await;
        assert_eq!(draft(&client, ROOM, None).await, "first\n\nsecond");
        let said = news(&client, taken).await;
        assert_eq!(said.rooms, [(ROOM.to_owned(), 2)]);
        for n in [1, 2] {
            assert_eq!(folder.session(n)["queue_taken"], true);
        }
    }
}

/// A start is cut short once it has put the draft of one room there, and not yet that of the other.
/// Whatever becomes of the old store then, each later start says where there is something: nobody has
/// seen it, and the app would take it for what it has put there itself.
#[tokio::test(flavor = "multi_thread")]
async fn where_a_start_that_was_cut_short_has_put_drafts_is_known_to_the_next_one() {
    let looks: [Option<Gives>; 4] = [
        Some(|| Look::Gone),
        Some(|| Look::Unreadable),
        Some(|| Look::TookTooLong),
        None,
    ];
    let rooms = [place(ROOM, None), place(OTHER, None)];
    for look in looks {
        let folder = Folder::new("cut-short");
        let mut old = folder.old(1, ME).await;
        old.text(ROOM, "one").await;
        old.text(OTHER, "two").await;
        let client = session_in(&[ROOM, OTHER]).await;
        let mut stores = failing(&client, &folder);
        stores.draft = Some(ROOM);
        let taken = bring_back(&stores).await;
        assert!(taken.untold.is_none(), "the user is not told of a part");
        assert_eq!(draft(&client, OTHER, None).await, "two");
        assert_eq!(draft(&client, ROOM, None).await, "");

        // (Nor does it matter that it was the last that could read the store.)
        let mut stores = failing(&client, &folder);
        match look {
            Some(look) => stores.looks = vec![(1, look)],
            None => stores.unread = Some(OTHER),
        }
        for _ in 0..2 {
            let came_back = bring_back(&stores).await.came_back;
            let named = came_back.iter().filter(|it| it.note.is_some());
            let named: Vec<&Place> = named.flat_map(|it| it.places.iter().flatten()).collect();
            assert!(named.contains(&&rooms[1]), "{named:?}");
        }
        assert_eq!(draft(&client, OTHER, None).await, "two");

        // The one that can read it all does the rest, and nothing comes twice.
        let taken = takes(&client, &folder).await;
        let said = news(&client, taken).await;
        assert_eq!(said.rooms, [(OTHER.to_owned(), 1), (ROOM.to_owned(), 1)]);
        assert_eq!(draft(&client, ROOM, None).await, "one");
        assert_eq!(draft(&client, OTHER, None).await, "two");
    }
}

/// One of the drafts cannot be stored: the same.
#[tokio::test(flavor = "multi_thread")]
async fn without_one_of_the_drafts_the_old_store_is_not_marked() {
    let folder = Folder::new("refused");
    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "one").await;
    old.text(OTHER, "two").await;
    let client = session_in(&[ROOM, OTHER]).await;
    let mut stores = failing(&client, &folder);
    stores.draft = Some(ROOM);
    assert!(bring_back(&stores).await.untold.is_none());
    assert_eq!(folder.session(1).get("queue_taken"), None);

    let said = news(&client, takes(&client, &folder).await).await;
    assert_eq!(said.rooms, [(OTHER.to_owned(), 1), (ROOM.to_owned(), 1)]);
    assert_eq!(draft(&client, ROOM, None).await, "one");
    assert_eq!(draft(&client, OTHER, None).await, "two");
}

/// A store that took too long may open the next time, so the older ones wait with it, whose
/// texts belong above its own. One that cannot be read at all keeps none of them back.
#[tokio::test(flavor = "multi_thread")]
async fn the_older_stores_wait_for_one_that_took_too_long_and_for_no_other() {
    let looks: [(Gives, &str); 3] = [
        (|| Look::TookTooLong, ""),
        (|| Look::Unreadable, "first"),
        (|| Look::Gone, "first"),
    ];
    for (look, at_once) in looks {
        let folder = Folder::new("wait");
        folder.old(1, ME).await.text(ROOM, "first").await;
        folder.old(2, ME).await.text(ROOM, "second").await;
        let client = session_in(&[ROOM]).await;
        let mut stores = failing(&client, &folder);
        stores.looks = vec![(2, look)];
        let taken = bring_back(&stores).await;
        assert_eq!(draft(&client, ROOM, None).await, at_once);
        // (What an older build has taken from it may be here, and no note says where.)
        let waits = taken.came_back.iter().any(|it| it.places.is_none());
        assert_eq!(waits, at_once.is_empty());
        assert_eq!(folder.session(2).get("queue_taken"), None);
        if at_once.is_empty() {
            takes(&client, &folder).await;
            assert_eq!(draft(&client, ROOM, None).await, "first\n\nsecond");
        }
    }
}

/// Each start says once more what an earlier one brought, by the same number, and beside it, by
/// another one, what has come since: also after somebody was told, and in the store of the next
/// session, where the app may have heard of this one's before. So it does where the note after the
/// drafts is missing: the one before them names them.
#[tokio::test(flavor = "multi_thread")]
async fn what_came_back_has_another_number_once_the_store_has_got_more() {
    let folder = Folder::new("number");
    let client = session_in(&[ROOM, OTHER]).await;
    let said = |taken: Taken| -> Vec<(Vec<Place>, Option<u64>)> {
        let each = taken.came_back.into_iter();
        each.map(|it| (it.places.expect("it can say where"), it.note))
            .collect()
    };
    let start = || async { said(take(&client, &folder.paths, ME, &|| false).await) };
    let (room, other) = (place(ROOM, None), place(OTHER, None));
    folder.old(1, ME).await.text(ROOM, "one").await;
    let once = start().await;
    let [(at, first @ Some(_))] = &once[..] else {
        panic!("one time: {once:?}");
    };
    assert_eq!(*at, vec![room.clone()]);
    assert_eq!(start().await, once);

    folder.old(2, ME).await.text(OTHER, "two").await;
    let mut stores = failing(&client, &folder);
    stores.notes = AtomicUsize::new(1);
    let not_noted = said(bring_back(&stores).await);
    let [before, (at, half @ Some(_))] = &not_noted[..] else {
        panic!("two times: {not_noted:?}");
    };
    assert_eq!((before, at), (&once[0], &vec![other.clone()]));
    let twice = start().await;
    let [before, (at, second @ Some(_))] = &twice[..] else {
        panic!("two times: {twice:?}");
    };
    let both = vec![other.clone(), room];
    assert_eq!(before, &(both.clone(), *half));
    assert_eq!(at, &vec![other]);
    assert_eq!(start().await, [(both, *second)]);

    told(&client, &AtomicBool::new(false)).await;
    folder.old(3, ME).await.text(ROOM, "three").await;
    let third = start().await;
    folder.old(4, ME).await.text(ROOM, "four").await;
    let next = session_in(&[ROOM]).await;
    let next = said(take(&next, &folder.paths, ME, &|| false).await);
    let [(_, third @ Some(_))] = third[..] else {
        panic!("one time: {third:?}");
    };
    let [(_, next @ Some(_))] = next[..] else {
        panic!("one time: {next:?}");
    };
    let all = [*first, *half, *second, third, next];
    assert_eq!(HashSet::from(all).len(), all.len());
}

/// The rooms of an old store that no list names are asked bit by bit, a part at each start. One
/// that finds no more drafts there has no news, also if it cannot note how far it came: what it
/// says is what the app has heard, by the number it had, and so does the start after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_finds_nothing_in_the_rest_of_a_store_has_no_news() {
    let folder = Folder::new("no-news");
    folder.old(1, ME).await.text(ROOM, "one").await;
    folder.ended(1, true);
    let client = session_in(&[ROOM]).await;
    let mut stores = failing(&client, &folder);
    let first: Gives = || {
        Look::Found(Box::new(Found {
            texts: vec![(place(ROOM, None), "one".to_owned())],
            asked_to: Some("!a:localhost".to_owned()),
            ..Found::default()
        }))
    };
    let nothing: Gives = || {
        Look::Found(Box::new(Found {
            asked_to: Some("!b:localhost".to_owned()),
            only_drafts: true,
            ..Found::default()
        }))
    };
    let over: Gives = || Look::Found(Box::default());
    let mut said = Vec::new();
    for (look, cannot_note) in [
        (first, false),
        (nothing, true),
        (nothing, false),
        (over, false),
    ] {
        stores.looks = vec![(1, look)];
        stores.notes = AtomicUsize::new(if cannot_note { 0 } else { usize::MAX });
        let came_back = bring_back(&stores).await.came_back;
        let each = came_back.into_iter().map(|it| (it.places, it.note));
        said.push(each.collect::<Vec<_>>());
    }
    assert_eq!(folder.session(1)["queue_taken"], true, "all were asked");
    assert!(matches!(&said[0][..], [(Some(_), Some(_))]), "{said:?}");
    assert!(said.iter().all(|it| *it == said[0]), "{said:?}");
}

/// Version 1.9.7 was cut short before it could write its note, so nothing says where it has put
/// drafts. As long as the old store cannot be looked into to the end, or what is here not be read,
/// there may be some anywhere; then it is known where, and nothing is there twice.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_older_build_has_put_there_without_a_note_may_be_anywhere() {
    for too_long in [true, false] {
        let folder = Folder::new("no-note");
        let mut old = folder.old(1, ME).await;
        old.text(ROOM, "one").await;
        old.text(OTHER, "two").await;
        let client = session_in(&[ROOM, OTHER]).await;
        puts(client.state_store(), &place(OTHER, None), "two").await;
        let mut stores = failing(&client, &folder);
        match too_long {
            true => stores.looks = vec![(1, || Look::TookTooLong)],
            false => stores.unread = Some(ROOM),
        }
        for _ in 0..2 {
            let came_back = bring_back(&stores).await.came_back;
            let said = came_back.iter().map(|it| (&it.places, it.note));
            assert_eq!(said.collect::<Vec<_>>(), [(&None, None)]);
        }
        let taken = take(&client, &folder.paths, ME, &|| false).await;
        assert_eq!(places(&taken), [place(OTHER, None), place(ROOM, None)]);
        assert_eq!(draft(&client, ROOM, None).await, "one");
        assert_eq!(draft(&client, OTHER, None).await, "two");
    }
}

/// The app is told where there are drafts it knows nothing of, as long as nobody was told what
/// waited, and not any more after that. A store that cannot say so may have some anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_hears_where_drafts_came_back() {
    let folder = Folder::new("came");
    let client = session_in(&[ROOM, OTHER]).await;
    keeps_draft(&client, OTHER, "nothing waited here").await;
    let start = || async { take(&client, &folder.paths, ME, &|| false).await };
    assert_eq!(places(&start().await), [], "there are none");
    folder.old(1, ME).await.text(ROOM, "hello").await;
    let there = [place(ROOM, None)];
    assert_eq!(places(&start().await), there);
    assert_eq!(places(&start().await), there);
    let store = client.state_store();
    let note = store.get_custom_value(NOTE).await.unwrap().unwrap();
    store
        .set_custom_value(NOTE, b"no note".to_vec())
        .await
        .unwrap();
    let [anywhere] = &start().await.came_back[..] else {
        panic!("it says so once");
    };
    assert!(anywhere.places.is_none() && anywhere.note.is_none());
    store.set_custom_value(NOTE, note).await.unwrap();
    assert_eq!(places(&start().await), there);
    told(&client, &AtomicBool::new(false)).await;
    assert_eq!(places(&start().await), []);
}

/// Before a logout deletes a store it is looked at. That it cannot be read is not the same
/// answer as that nothing waits in it.
#[tokio::test(flavor = "multi_thread")]
async fn whether_something_waits_is_said_only_where_it_can_be_read() {
    let folder = Folder::new("asked");
    let paths = Paths {
        data_dir: folder.session_file(1).with_file_name(""),
        ..folder.paths.clone()
    };
    let asked = async |passphrase| Queued::of_ended(&paths, passphrase, false).await.0;
    assert_eq!(asked(PASSPHRASE).await, Queued::Nothing);
    assert!(!paths.store_dir().exists(), "none is made");
    let mut old = folder.old(1, ME).await;
    assert_eq!(asked(PASSPHRASE).await, Queued::Nothing);
    old.text(ROOM, "still here").await;
    assert_eq!(asked(PASSPHRASE).await, Queued::Something(1));
    assert_eq!(asked("another").await, Queued::Unknown);
    old.text(OTHER, "and in another room").await;
    assert_eq!(asked(PASSPHRASE).await, Queued::Something(2));
    // A tab that may not write leaves the stores alone.
    let fenced = Queued::of_ended(&paths, PASSPHRASE, true).await;
    assert_eq!(fenced, (Queued::Unknown, Vec::new()));
    // The folder cannot be looked into.
    let paths = Paths {
        data_dir: folder.session_file(1),
        ..paths.clone()
    };
    let unseen = Queued::of_ended(&paths, PASSPHRASE, false).await;
    assert_eq!(unseen, (Queued::Unknown, Vec::new()));
}

/// Of a session that waits for a login again, and of one that runs: beside what waits also the
/// rooms and threads that have a draft, whoever stored it. Those that were sent since are none.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_hears_of_all_drafts_with_what_waits() {
    let folder = Folder::new("asked-for-drafts");
    let paths = Paths {
        data_dir: folder.session_file(1).with_file_name(""),
        ..folder.paths.clone()
    };
    let (room, other) = (place(ROOM, None), place(OTHER, None));
    let (thread, noted) = (place(ROOM, Some(ROOT)), place(OTHER, Some("$noted:x")));
    let all = [&room, &other, &thread, &noted].map(Clone::clone);
    let sorted = |mut places: Vec<Place>| {
        places.sort();
        places
    };
    let note = Note {
        places: vec![noted.clone(), place(OTHER, Some("$sent:x"))],
        ..Note::default()
    };

    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "it waits").await;
    old.is_in(&[ROOM, OTHER]).await;
    old.draft(&thread, "of a thread", true).await;
    old.draft(&room, "listed", true).await;
    old.draft(&other, "of a build that has no list", false)
        .await;
    old.draft(&noted, "it waited before", false).await;
    write_note(&old.store, &note).await.unwrap();
    let (queued, drafts) = Queued::of_ended(&paths, PASSPHRASE, false).await;
    assert_eq!(queued, Queued::Something(1));
    assert_eq!(sorted(drafts), sorted(all.to_vec()));

    let client = session_in(&[ROOM, OTHER]).await;
    let (store, listed) = (client.state_store(), Listed::default());
    assert_eq!(
        Queued::of_session(&client, &listed, &Which::All).await,
        (Queued::Nothing, Vec::new())
    );
    let keeps = async |place: &Place, text: &str| {
        let kept = write_in(store, place, text.to_owned());
        listed.with(store, place, kept).await.unwrap();
    };
    write_note(store, &note).await.unwrap();
    write_in(store, &noted, "it waited".to_owned())
        .await
        .unwrap();
    for place in [&thread, &room, &other] {
        keeps(place, "begun").await;
    }
    let (queued, drafts) = Queued::of_session(&client, &listed, &Which::All).await;
    assert_eq!(queued, Queued::Nothing);
    assert_eq!(sorted(drafts), sorted(all.to_vec()));
    keeps(&room, "").await;
    let (_, drafts) = Queued::of_session(&client, &listed, &Which::All).await;
    assert_eq!(drafts.len(), 3);
    assert!(!drafts.contains(&room));
}

/// Before a room is left only what waits there counts, and its drafts: the room's own, though no
/// list names it, that of a thread, and one that an earlier start brought back.
#[tokio::test(flavor = "multi_thread")]
async fn before_a_room_is_left_only_what_is_in_it_is_told() {
    let (room, other) = (place(ROOM, None), place(OTHER, None));
    let (thread, noted) = (place(ROOM, Some(ROOT)), place(ROOM, Some("$noted:x")));
    let there = place(OTHER, Some(ROOT));
    let client = session_in(&[ROOM, OTHER]).await;
    let (store, listed) = (client.state_store(), Listed::default());
    let note = Note {
        places: vec![noted.clone(), place(OTHER, Some("$noted:x"))],
        ..Note::default()
    };
    write_note(store, &note).await.unwrap();
    for unlisted in [&room, &other, &noted] {
        let written = write_in(store, unlisted, "begun".to_owned()).await;
        written.unwrap();
    }
    for place in [&thread, &there] {
        let kept = write_in(store, place, "begun".to_owned());
        listed.with(store, place, kept).await.unwrap();
    }
    for (n, at) in [ROOM, OTHER, OTHER].into_iter().enumerate() {
        let id = OwnedTransactionId::from(format!("waits{n}"));
        let when = MilliSecondsSinceUnixEpoch(UInt::from(n as u32));
        let (at, text) = (RoomId::parse(at).unwrap(), of(MESSAGE, written("it waits")));
        let saved = store.save_send_queue_request(&at, id, when, text.into(), 0);
        saved.await.unwrap();
    }
    let at = |rooms: &[&str]| {
        let rooms = rooms.iter().map(|room| RoomId::parse(room).unwrap());
        Which::These(rooms.collect())
    };
    let sorted = |mut places: Vec<Place>| {
        places.sort();
        places
    };
    for (rooms, messages, places) in [
        (
            &[ROOM][..],
            1,
            vec![room.clone(), thread.clone(), noted.clone()],
        ),
        (&[OTHER], 2, vec![other.clone(), there.clone()]),
        (&[ROOM, OTHER], 3, vec![room, thread, noted, other, there]),
    ] {
        let (queued, drafts) = Queued::of_session(&client, &listed, &at(rooms)).await;
        assert_eq!(queued, Queued::Something(messages), "{rooms:?}");
        assert_eq!(sorted(drafts), sorted(places), "{rooms:?}");
    }
    let (queued, drafts) = Queued::of_session(&client, &listed, &at(&["!none:localhost"])).await;
    assert_eq!((queued, drafts), (Queued::Nothing, Vec::new()));
}

/// As long as not every room was asked there may be more: that is not the answer that nothing
/// waits, nor how much does.
#[tokio::test]
async fn where_not_all_rooms_could_be_asked_nobody_knows_what_waits() {
    let places = vec![place(ROOM, None)];
    for (all, queued) in [(true, Queued::Something(2)), (false, Queued::Unknown)] {
        let there = There {
            places: places.clone(),
            all,
        };
        let look = async { Ok((Queued::Something(2), there)) };
        assert_eq!(Queued::in_time(look).await, (queued, places.clone()));
    }
}

/// The app lets go of a draft only if it comes back whatever else there is.
#[test]
fn a_draft_comes_back_for_certain_where_there_is_room_for_all() {
    let thread = |n: usize| place(ROOM, Some(&format!("$root{n}:localhost")));
    let mut list = List::default();
    for n in 0..MAX_PLACES {
        list.add(&thread(n));
    }
    assert!(comes_back(&list, &thread(0), "short"));
    assert!(!comes_back(
        &list,
        &place(OTHER, None),
        "nobody would find it"
    ));
    let long = "x".repeat(MAX_SURE);
    assert!(comes_back(&list, &thread(0), &long));
    assert!(!comes_back(&list, &thread(0), &format!("{long}x")));
    // (Below all that can have waited there.)
    let back = Back::of(Found {
        texts: vec![(thread(0), "y".repeat(MAX_DRAFT))],
        drafts: vec![(thread(0), long)],
        ..Found::default()
    });
    assert!(back.untold.unsent.is_empty() && back.texts.len() == 1);
    list.add(&thread(MAX_PLACES));
    assert!(!comes_back(&list, &thread(0), "short"));
}

/// Texts wait in as many rooms as can be, and as many others have a draft: all of them come back,
/// and one more of either keeps none of the other out.
#[test]
fn what_waited_and_the_drafts_do_not_take_each_others_room() {
    let of = |kind: &str, most: usize| -> Vec<(Place, String)> {
        let place = |n: usize| place(&format!("!{kind}{n}:x"), None);
        (0..most).map(|n| (place(n), kind.to_owned())).collect()
    };
    for (waited, drafts, counted) in [(0, 0, 0), (1, 0, 1), (0, 1, 1)] {
        let back = Back::of(Found {
            texts: of("waited", MAX_PLACES + waited),
            drafts: of("draft", MAX_PLACES + drafts),
            ..Found::default()
        });
        assert_eq!(back.untold.unsent.texts, counted);
        for kind in ["waited", "draft"] {
            let its = back.texts.iter().filter(|(_, text)| text == kind);
            assert_eq!(its.count(), MAX_PLACES, "{kind}");
        }
    }
}

/// Of drafts there may be as many, and each may be as long, as what comes back is allowed to be.
/// What is over is counted, and stays in the old store.
#[test]
fn drafts_that_have_no_room_are_counted() {
    let begun = |n: usize| (place(&format!("!{n}:x"), None), "begun".to_owned());
    let too_many = (0..MAX_PLACES + 3).map(begun).collect();
    let too_long = vec![begun(1), (place(ROOM, None), "x".repeat(MAX_WHOLE + 1))];
    for (drafts, come_back, counted) in [(too_many, MAX_PLACES, 3), (too_long, 1, 1)] {
        let found = Found {
            drafts,
            ..Found::default()
        };
        let back = Back::of(found);
        assert_eq!(back.texts.len(), come_back);
        assert_eq!(back.untold.unsent.texts, counted);
        assert!(
            back.untold.texts.is_empty(),
            "of the others nothing is said"
        );
    }
}

/// Of the texts for which there is no room no place is listed: it would push out one that has
/// a draft.
#[tokio::test(flavor = "multi_thread")]
async fn only_places_that_get_a_draft_are_listed() {
    let folder = Folder::new("listed");
    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "it waited").await;
    old.draft(&place(OTHER, None), "begun", true).await;
    folder.ended(1, true);
    let client = session_in(&[ROOM, OTHER]).await;
    keeps_draft(&client, OTHER, &"x".repeat(MAX_WHOLE)).await;
    let said = news(&client, takes(&client, &folder).await).await;
    assert_eq!(said.unsent.texts, 1);
    let listed = List::read(client.state_store()).await.unwrap();
    assert_eq!(listed.places(), [place(ROOM, None)]);
}

/// The message went out between the two looks: what was done to it still waits.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_done_to_a_message_waits_also_by_itself() {
    let folder = Folder::new("alone");
    let mut old = folder.old(1, ME).await;
    let sent = OwnedTransactionId::from("sent");
    assert_eq!(Queued::found(Vec::new(), Vec::new()), (false, 0));
    old.dependent(&sent, deleted()).await;
    let room = ROOM.try_into().unwrap();
    let dependents = old.store.load_dependent_queued_requests(room).await;
    let dependents = dependents.unwrap();
    assert_eq!(dependents.len(), 1);
    assert_eq!(Queued::found(Vec::new(), dependents), (true, 0));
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

/// The drafts of many sessions for one room do not grow into one without an end: what has no
/// room is counted, and its store has it still.
#[tokio::test(flavor = "multi_thread")]
async fn what_many_sessions_leave_for_one_room_is_bounded() {
    let folder = Folder::new("sessions");
    let long = |n: usize| format!("{n}{}", "x".repeat(MAX_DRAFT - 100));
    for n in 1..=6 {
        folder.old(n, ME).await.text(ROOM, &long(n)).await;
    }
    let client = session_in(&[ROOM]).await;
    let taken = takes(&client, &folder).await;
    let there = draft(&client, ROOM, None).await;
    assert!(there.len() <= MAX_WHOLE);
    assert_eq!(there, (3..=6).map(long).collect::<Vec<_>>().join("\n\n"));
    let said = news(&client, taken).await;
    assert_eq!(
        (&said.rooms[..], said.unsent.texts),
        (&[(ROOM.to_owned(), 4)][..], 2)
    );
    // Nothing of it changes at the next start.
    assert_eq!(folder.session(1)["queue_taken"], true);
    let again = news(&client, takes(&client, &folder).await).await;
    assert!(again == said);
    assert_eq!(draft(&client, ROOM, None).await, there);
}

/// Nor do the rooms, of all sessions together. A room whose draft was sent since makes place for
/// another one.
#[tokio::test(flavor = "multi_thread")]
async fn no_more_rooms_than_so_many_get_a_draft_and_the_rest_is_counted() {
    let folder = Folder::new("rooms");
    let room = |n: usize| format!("!room{n}:localhost");
    let third = MAX_NOTED / 3 + 7;
    for at in 1..=3 {
        let mut old = folder.old(at, ME).await;
        for n in 0..third {
            old.text(&room((3 - at) * third + n), "hello").await;
        }
    }
    let client = session_in(&[]).await;
    let untold = takes(&client, &folder).await.expect("it is told");
    assert_eq!((untold.texts.len(), untold.unsent.texts), (MAX_PLACES, 20));
    let texts: usize = untold.texts.iter().map(|(_, texts)| texts).sum();
    assert_eq!(texts, MAX_NOTED);
    // (Of each the app has to know that something came back there.)
    let named = untold.texts.iter().map(|(place, _)| place);
    let named: HashSet<&Place> = named.chain(&untold.drafts).collect();
    assert_eq!(named.len(), MAX_NOTED);
    let places = read_note(client.state_store()).await.unwrap().places;
    assert_eq!(places.len(), MAX_NOTED);

    told(&client, &AtomicBool::new(false)).await;
    sends_draft(&client, &room(0)).await;
    folder.old(4, ME).await.text(ROOM, "one more").await;
    let untold = takes(&client, &folder).await.expect("it is told");
    assert_eq!((untold.texts.len(), untold.unsent.texts), (1, 0));
    assert_eq!(draft(&client, ROOM, None).await, "one more");
    let places = read_note(client.state_store()).await.unwrap().places;
    assert!(!places.contains(&place(&room(0), None)) && places.contains(&place(ROOM, None)));
}

/// A draft that came back and is gone since leaves the whole note: so there are never more that the
/// app is still to hear of than there are places.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_that_is_gone_leaves_the_whole_note() {
    let folder = Folder::new("leaves");
    let client = session_in(&[ROOM, OTHER]).await;
    keeps_draft(&client, ROOM, "begun").await;
    let both = vec![place(ROOM, None), place(OTHER, None)];
    let mut note = Note {
        places: both.clone(),
        untold: Some(Untold {
            drafts: both,
            ..Untold::default()
        }),
        ..Note::default()
    };
    let stores = failing(&client, &folder);
    note.forget_empty(&stores).await.unwrap();
    assert_eq!(note.places, [place(ROOM, None)]);
    assert!(note.untold.unwrap().drafts == note.places);
}

/// As many places as a note can name are in there, and their drafts were sent or deleted since. A
/// start is cut short once it has put another one there, and the old store is gone: the note names
/// that one all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_note_has_room_for_what_a_start_is_about_to_write() {
    let folder = Folder::new("full-note");
    let client = session_in(&[ROOM]).await;
    let gone = (0..MAX_NOTED).map(|n| place(&format!("!room{n}:localhost"), None));
    let gone: Vec<Place> = gone.collect();
    let note = Note {
        places: gone.clone(),
        untold: Some(Untold {
            drafts: gone,
            ..Untold::default()
        }),
        ..Note::default()
    };
    write_note(client.state_store(), &note).await.unwrap();
    folder.old(1, ME).await.text(ROOM, "one").await;
    let mut stores = failing(&client, &folder);
    stores.notes = AtomicUsize::new(1);
    bring_back(&stores).await;
    assert_eq!(draft(&client, ROOM, None).await, "one");

    let mut stores = failing(&client, &folder);
    stores.looks = vec![(1, || Look::Gone)];
    let came_back = bring_back(&stores).await.came_back;
    let mut named = came_back.iter().flat_map(|it| it.places.iter().flatten());
    assert!(named.any(|it| *it == place(ROOM, None)));
}

/// The longest note there can be is one that is read again: ids are 255 bytes at most, each of
/// which may be one that JSON writes as six.
#[tokio::test(flavor = "multi_thread")]
async fn the_longest_note_is_read_again() {
    let client = session_in(&[]).await;
    let id = |n: usize| format!("{n:04}{}", "\u{1}".repeat(251));
    let thread = |n: usize| (id(n), Some(id(n)));
    let mut note = Note::default();
    let mut untold = Untold::default();
    for n in 0..MAX_PLACES {
        untold.count(thread(n), 1);
    }
    // Whatever was not told adds up, over many sessions.
    untold.count(thread(MAX_PLACES), usize::MAX - 1);
    assert_eq!(untold.texts.len(), MAX_PLACES);
    assert_eq!(untold.texts[MAX_PLACES - 1].1, usize::MAX);
    assert!(untold.drafts == [thread(MAX_PLACES)]);
    for n in 0..2 * MAX_NOTED {
        untold.only_a_draft(&thread(n));
    }
    assert_eq!(untold.drafts.len(), MAX_NOTED);
    note.untold = Some(untold);
    note.places = (0..MAX_NOTED).map(thread).collect();
    // (A name is the device's, and the number of its folder.)
    note.rest = (0..MAX_TAKEN * 2).map(|n| (id(n), id(n))).collect();
    note.takes((0..MAX_TAKEN * 2).map(id));
    note.takes((0..3).map(id));
    assert_eq!((note.taken.len(), note.rest.len()), (MAX_TAKEN, MAX_TAKEN));
    assert_eq!(note.taken[..3], [id(0), id(1), id(2)]);

    let store = client.state_store();
    write_note(store, &note).await.unwrap();
    assert_eq!(read_note(store).await.unwrap().places.len(), MAX_NOTED);

    // One that could not be read is not written: the one before stays.
    note.taken = vec!["x".repeat(MAX_NOTE_BYTES)];
    assert!(write_note(store, &note).await.is_err());
    assert_eq!(read_note(store).await.unwrap().taken.len(), MAX_TAKEN);

    // Nor is one read that is there all the same.
    let mut raw = br#"{"taken":[]}"#.to_vec();
    raw.resize(MAX_NOTE_BYTES, b' ');
    let there = store.set_custom_value_no_read(NOTE, raw.clone());
    there.await.unwrap();
    assert!(read_note(store).await.unwrap().taken.is_empty());
    raw.push(b' ');
    store.set_custom_value_no_read(NOTE, raw).await.unwrap();
    assert!(read_note(store).await.is_err());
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
        ..Note::default()
    };
    write_note(&second.store, &note).await.unwrap();
    puts(&second.store, &note.places[0], "to one").await;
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
        older.draft(&place(ROOM, None), "a draft", true).await;
        folder.ended(1, true);
        let mut newer = folder.old(2, ME).await;
        newer.text(ROOM, "/later").await;
        newer.text(OTHER, "and later").await;
        let thread = place(OTHER, Some(ROOT));
        newer.draft(&thread, "in the thread", true).await;
        folder.ended(2, true);
        let client = session_in(&[ROOM, OTHER]).await;
        keeps_draft(&client, ROOM, "begun since").await;

        let asked = AtomicUsize::new(0);
        let ended = || asked.fetch_add(1, Ordering::SeqCst) >= writes;
        let taken = take(&client, &folder.paths, ME, &ended).await;
        let all = asked.load(Ordering::SeqCst) <= writes;
        // (Another page has the session: that one says it.)
        assert_eq!(taken.untold.is_some(), all, "after {writes}");
        let came_back = places(&taken);
        // (The first write is the list.)
        let drafts = writes.saturating_sub(1).min(3);
        assert_eq!(came_back.len(), drafts, "after {writes}");

        let untold = takes(&client, &folder).await;
        assert_eq!(
            draft(&client, ROOM, None).await,
            "ok\n\nok\n\na draft\n\n/later\n\nbegun since",
            "after {writes}"
        );
        let in_thread = draft(&client, OTHER, Some(ROOT)).await;
        assert_eq!(in_thread, "in the thread", "after {writes}");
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
    // The list, the drafts (three and two), the note and the mark of each store, and the word
    // to the user.
    assert_eq!(writes, 12);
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

/// The place of a file is kept beside its message in the queue: its caption comes back in its
/// thread, whether the file was still to be uploaded or only its message was left to be sent.
#[tokio::test(flavor = "multi_thread")]
async fn the_caption_of_a_file_in_a_thread_comes_back_there() {
    let folder = Folder::new("file-in-a-thread");
    let mut old = folder.old(1, ME).await;
    let file = |caption: &str| {
        json!({
            "msgtype": "m.file", "body": caption, "filename": "a.pdf", "url": "mxc://a/b",
        })
    };
    let place = json!({ "m.relates_to": { "rel_type": "m.thread", "event_id": ROOT } });
    let place = place.as_object().cloned();
    old.file_beside(file("not up yet"), place.clone()).await;
    let up = QueuedRequestKind::Event {
        content: of(MESSAGE, file("is up")),
        extra_content: place,
    };
    old.request(ROOM, up).await;

    let client = session_in(&[ROOM]).await;
    takes(&client, &folder).await;
    let there = draft(&client, ROOM, Some(ROOT)).await;
    assert_eq!(there, "not up yet\n\nis up");
    assert_eq!(draft(&client, ROOM, None).await, "");
}

/// The question whether to leave stands until it is told what waits.
#[tokio::test]
async fn a_look_for_what_waits_that_panics_is_answered_as_not_known() {
    for (before, expected) in [(false, Queued::Unknown), (true, Queued::Something(0))] {
        let (events, mut told) = crate::matrix::matrix_event_channel();
        tell_queued(events, 6, before, async { panic!("a secret name") }).await;
        let Ok(MatrixEvent::Queued {
            request: Some(6),
            queued,
            drafts,
        }) = told.try_recv()
        else {
            panic!("not answered");
        };
        assert_eq!((queued, drafts.len()), (expected, 0));
    }
}
