//! What came into a room before our own membership of it was known, with the real worker: it is
//! told and counted once, whoever has the room's members fetched first.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::matrix::left::testing::BOB;
use crate::matrix::manage::{ManageCmd, ManageEvent};
use crate::matrix::spaces::fake;
use crate::matrix::verify::tests::{another_login, homeserver, new_account, worker_paths};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, RoomCategory, SecretStoreMode,
    WorkerOptions, spawn_with,
};

const ROOM: &str = "!late:localhost";
const EVE: &str = "@eve:localhost";
/// What bob wrote long ago, as the server gives it when asked.
const ROOT: &str = "$root";

fn now_ms() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap()
}

/// Bob writes `hello` and mentions us, in the thread at [`ROOT`] if `in_a_thread`.
fn hello(in_a_thread: bool) -> Value {
    let mut hello = json!({
        "type": "m.room.message",
        "event_id": "$hello",
        "sender": BOB,
        "origin_server_ts": now_ms(),
        "content": {
            "msgtype": "m.text",
            "body": "hello",
            "m.mentions": { "user_ids": [fake::ME] },
        },
    });
    if in_a_thread {
        hello["content"]["m.relates_to"] = json!({ "rel_type": "m.thread", "event_id": ROOT });
    }
    hello
}

fn is_in(who: &str) -> Value {
    let mut event = fake::state("m.room.member", who, json!({ "membership": "join" }));
    event["sender"] = json!(who);
    event
}

fn create() -> Value {
    fake::state(
        "m.room.create",
        "",
        json!({ "creator": BOB, "room_version": "10" }),
    )
}

/// Bob invites us.
fn invitation() -> Value {
    let mut us = fake::state("m.room.member", fake::ME, json!({ "membership": "invite" }));
    us["sender"] = json!(BOB);
    json!({ "initial": true, "bump_stamp": 1001, "invite_state": [create(), us] })
}

/// The members of `room`, as the server lists them.
fn list(room: &str) -> String {
    let member = |who: &&str| {
        let mut event = is_in(who);
        event["room_id"] = json!(room);
        event
    };
    let chunk: Vec<Value> = [BOB, EVE, fake::ME].iter().map(member).collect();
    json!({ "chunk": chunk }).to_string()
}

/// How the server does.
#[derive(Clone, Copy, Default)]
struct Does {
    /// The room is in the first answer, and with it that we are in it. Otherwise it comes when
    /// the test says so ([`Stage::come`]), without a word of us.
    at_the_start: bool,
    /// We ignore bob, as the account data in the first answer says.
    bob_is_ignored: bool,
    /// Other rooms without a word of us, whose member lists take until the test lets go: the
    /// worker asks for those of two at a time.
    others: usize,
    /// The first time it is asked for the room's members, it refuses.
    refuses_once: bool,
    /// The room's member list takes until the test lets go, too.
    holds_the_list: bool,
    /// The room is in the first answer, without a message. Bob invites us to it anew when the
    /// test says so ([`Stage::come`]), and it comes with his message, without a word of us, the
    /// next time ([`Stage::again`]).
    invites_again: bool,
    /// Bob's message is in a thread.
    in_a_thread: bool,
}

/// The worker at that server, and what it told of the room.
struct Stage {
    server: fake::Server,
    worker: MatrixHandle,
    events: MatrixEventRx,
    root: std::path::PathBuf,
    /// The room comes; the message comes again.
    come: Arc<AtomicBool>,
    again: Arc<AtomicBool>,
    /// Lets the member lists go.
    lists: Arc<Semaphore>,
    /// What was announced.
    told: Vec<String>,
    /// The room's notifications and mentions, whenever they changed.
    counts: Vec<(u64, u64)>,
    caught_up: bool,
    shown: bool,
    looked_up: bool,
    invited: bool,
    left: bool,
    /// Who is ignored, and how often that kept something quiet.
    ignored: Vec<String>,
    suppressed: usize,
}

impl Stage {
    async fn new(name: &str, does: Does, start_takes: Duration) -> Self {
        let (come, again) = (Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
        let lists = Arc::new(Semaphore::new(0));
        let sync = fake::syncing({
            let (come, again) = (come.clone(), again.clone());
            move |answer| {
                let late = |stamp: u32| {
                    let mut state = vec![create(), is_in(BOB)];
                    state.extend(does.at_the_start.then(|| is_in(fake::ME)));
                    json!({
                        "name": "Late",
                        "initial": true,
                        "bump_stamp": stamp,
                        "joined_count": 3,
                        "invited_count": 0,
                        "required_state": state,
                        "timeline": [hello(does.in_a_thread)],
                    })
                };
                let others = (0..does.others).map(|n| {
                    let room = json!({
                        "name": format!("Other {n}"),
                        "initial": true,
                        "bump_stamp": n,
                        "joined_count": 2,
                        "required_state": [create(), is_in(BOB)],
                        "timeline": [],
                    });
                    (format!("!other{n}:localhost"), room)
                });
                match answer {
                    0 => {
                        let mut rooms: serde_json::Map<_, _> = others.collect();
                        if does.at_the_start || does.invites_again {
                            let mut room = late(1000);
                            if does.invites_again {
                                room["timeline"] = json!([]);
                            }
                            rooms.insert(ROOM.to_owned(), room);
                        }
                        Some(Value::Object(rooms))
                    }
                    1 if does.invites_again => come
                        .load(Ordering::SeqCst)
                        .then(|| json!({ ROOM: invitation() })),
                    2 if does.invites_again => again.load(Ordering::SeqCst).then(|| {
                        let mut room = late(1002);
                        room["required_state"] = json!([create(), is_in(BOB)]);
                        json!({ ROOM: room })
                    }),
                    1 if !does.at_the_start && come.load(Ordering::SeqCst) => {
                        Some(json!({ ROOM: late(1000) }))
                    }
                    2 if again.load(Ordering::SeqCst) => {
                        let mut room = late(1001);
                        // (By bob: with something of our own, all before it would be read.)
                        let mut topic = fake::state("m.room.topic", "", json!({ "topic": "News" }));
                        topic["sender"] = json!(BOB);
                        room["timeline"] = json!([hello(does.in_a_thread), topic]);
                        Some(json!({ ROOM: room }))
                    }
                    _ => None,
                }
            }
        });
        let asked = AtomicUsize::new(0);
        let answer = {
            let lists = lists.clone();
            move |request: &fake::Request| {
                if request.path.contains("/receipt/") || request.path.ends_with("/read_markers") {
                    return Some(fake::Reply::Json("{}".to_owned()));
                }
                if request.path.contains("/relations/") {
                    return Some(fake::Reply::Json(json!({ "chunk": [] }).to_string()));
                }
                if request.path.contains("/event/") {
                    let mut root = hello(false);
                    root["event_id"] = json!(ROOT);
                    root["room_id"] = json!(ROOM);
                    root["origin_server_ts"] = json!(1_000);
                    root["content"]["body"] = json!("long ago");
                    return Some(fake::Reply::Json(root.to_string()));
                }
                if request.method == "POST" && request.path.contains("/join") {
                    return Some(fake::Reply::Json(json!({ "room_id": ROOM }).to_string()));
                }
                if !request.path.ends_with("/members") {
                    let mut reply = sync(request);
                    if let Some(fake::Reply::Json(body)) = &mut reply
                        && does.bob_is_ignored
                        && body.contains(ROOM)
                    {
                        let mut answer: Value = serde_json::from_str(body).unwrap();
                        answer["extensions"]["account_data"]["global"] = json!([{
                            "type": "m.ignored_user_list",
                            "content": { "ignored_users": { BOB: {} } },
                        }]);
                        *body = answer.to_string();
                    }
                    return reply;
                }
                let room = request.path.split('/').rev().nth(1).unwrap_or_default();
                if room != ROOM {
                    return Some(fake::Reply::Held(lists.clone(), list(room)));
                }
                if does.refuses_once && asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    let no = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
                    return Some(fake::Reply::Status(403, no.to_string()));
                }
                Some(if does.holds_the_list {
                    fake::Reply::Held(lists.clone(), list(room))
                } else {
                    fake::Reply::Json(list(room))
                })
            }
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let root = std::env::temp_dir().join(format!("mr-late-news-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let options = WorkerOptions {
            start_takes,
            ..WorkerOptions::agent(SecretStoreMode::File)
        };
        let (worker, events) = spawn_with(worker_paths(&root, "late"), options);
        worker.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let mut stage = Self {
            server,
            worker,
            events,
            root,
            come,
            again,
            lists,
            told: Vec::new(),
            counts: Vec::new(),
            caught_up: false,
            shown: false,
            looked_up: false,
            invited: false,
            left: false,
            ignored: Vec::new(),
            suppressed: 0,
        };
        stage
            .until("the first answer", |stage| stage.caught_up)
            .await;
        stage
    }

    /// How often the members of `room` were asked for.
    fn asked_for(&self, room: &str) -> usize {
        let requests = self.server.requests();
        let lists = requests.iter().filter(|r| r.path.ends_with("/members"));
        lists.filter(|r| r.path.contains(room)).count()
    }

    fn take(&mut self, event: MatrixEvent) {
        match event {
            MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
            MatrixEvent::CaughtUp => self.caught_up = true,
            MatrixEvent::Notice(notice) => self.told.push(notice.body),
            MatrixEvent::LateNotice(notice) => self.told.push(format!("{}, late", notice.body)),
            MatrixEvent::Timeline { messages, .. } => {
                self.shown |= messages.iter().any(|message| message.body == "hello");
            }
            MatrixEvent::IgnoredUsers(ignored) => self.ignored = ignored,
            MatrixEvent::SuppressedNotice { .. } => self.suppressed += 1,
            MatrixEvent::UserProfile { .. } => self.looked_up = true,
            MatrixEvent::Manage(ManageEvent::Left { result, .. }) => self.left = result.is_ok(),
            MatrixEvent::Rooms(rooms) => {
                if let Some(room) = rooms.into_iter().find(|room| room.id == ROOM) {
                    self.invited = room.category == RoomCategory::Invite;
                    let now = (room.notifications, room.mentions);
                    if self.counts.last() != Some(&now) {
                        self.counts.push(now);
                    }
                }
            }
            _ => {}
        }
    }

    /// Takes in what the worker tells until `done`.
    async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(
                tokio::time::Instant::now() < end,
                "waited in vain for {what}: told {:?}, counted {:?}",
                self.told,
                self.counts
            );
            self.a_while(20).await;
        }
    }

    /// Takes in what the worker tells for so many milliseconds.
    async fn a_while(&mut self, ms: u64) {
        let end = tokio::time::Instant::now() + Duration::from_millis(ms);
        while let Ok(event) = tokio::time::timeout_at(end, self.events.recv()).await {
            self.take(event.expect("the worker stopped"));
        }
    }

    /// The room comes, with bob's message, once the worker waits for the lists of the others.
    async fn room_comes(&mut self, others: usize) {
        self.until("the others' lists", |stage| {
            stage.asked_for("!other") >= others.min(2)
        })
        .await;
        self.come.store(true, Ordering::SeqCst);
        self.until("the room", |stage| !stage.counts.is_empty())
            .await;
    }

    fn look_up_eve(&self) {
        self.worker.send(MatrixCmd::FetchUserProfile {
            request: 1,
            user_id: EVE.to_owned(),
            room_id: Some(ROOM.to_owned()),
        });
    }

    fn open(&self) {
        self.worker.send(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        });
    }

    /// Waits until the message was told and counted, and looks whether that was all.
    async fn told_once(&mut self) {
        self.until("the message", |stage| {
            !stage.told.is_empty() && stage.counts.last() == Some(&(1, 1))
        })
        .await;
        self.a_while(700).await;
        assert_eq!(self.told.len(), 1, "{:?}", self.told);
        let most = self.counts.iter().map(|(count, _)| *count).max();
        assert_eq!(most, Some(1), "{:?}", self.counts);
    }

    async fn end(mut self) {
        self.lists.add_permits(1000);
        self.worker.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Two other rooms take their time with their members, so nobody looks after this one yet.
/// Somebody in it is looked up, which has its members fetched.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_told_and_counted_when_a_profile_has_the_members_fetched_first() {
    let does = Does {
        others: 8,
        ..Does::default()
    };
    let mut stage = Stage::new("profile", does, Duration::ZERO).await;
    stage.room_comes(does.others).await;
    stage.look_up_eve();
    stage.until("the profile", |stage| stage.looked_up).await;
    stage.told_once().await;
    assert_eq!(stage.told, ["hello, late"]);
    // Then the worker comes to the room by itself.
    stage.lists.add_permits(1000);
    stage
        .until("all the lists", |stage| {
            stage.asked_for("!other") >= does.others
        })
        .await;
    stage.told_once().await;
    stage.end().await;
}

/// As above, but the room is opened. (Whether the user looks at it, and needs no notice, the
/// app knows.)
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_told_and_counted_when_the_opened_room_has_its_members_fetched_first() {
    let does = Does {
        others: 8,
        ..Does::default()
    };
    let mut stage = Stage::new("opened", does, Duration::ZERO).await;
    stage.room_comes(does.others).await;
    stage.open();
    stage.told_once().await;
    assert_eq!(stage.told, ["hello, late"]);
    stage.end().await;
}

/// The worker asked for the members and was refused. It does not ask again, but somebody else
/// does, later.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_told_and_counted_when_only_a_later_fetch_has_the_members() {
    let does = Does {
        refuses_once: true,
        ..Does::default()
    };
    let mut stage = Stage::new("refused", does, Duration::ZERO).await;
    stage.room_comes(0).await;
    stage
        .until("the refusal", |stage| stage.asked_for(ROOM) == 1)
        .await;
    stage.a_while(300).await;
    assert_eq!(stage.told, [""; 0]);
    stage.look_up_eve();
    stage.told_once().await;
    assert_eq!(stage.told, ["hello, late"]);
    stage.end().await;
}

/// The user reads the message before the room's members are there. The server has the receipt,
/// but its next answer is still to come.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_read_here_meanwhile_is_not_told_late() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Read {
        InTheRoom,
        InItsThread,
        /// With all rooms at once, unseen.
        WithTheOthers,
    }
    for read in [Read::InTheRoom, Read::InItsThread, Read::WithTheOthers] {
        read_meanwhile(read).await;
    }

    async fn read_meanwhile(read: Read) {
        let does = Does {
            holds_the_list: true,
            in_a_thread: read == Read::InItsThread,
            ..Does::default()
        };
        let mut stage = Stage::new(&format!("{read:?}"), does, Duration::ZERO).await;
        stage.room_comes(0).await;
        let mark = MatrixCmd::MarkRead {
            room_id: ROOM.to_owned(),
            public: false,
        };
        match read {
            Read::InTheRoom => {
                stage.open();
                stage.until("the message", |stage| stage.shown).await;
                stage.worker.send(mark);
            }
            Read::InItsThread => {
                stage.worker.send(MatrixCmd::OpenThread {
                    room_id: ROOM.to_owned(),
                    root: ROOT.to_owned(),
                    generation: 1,
                });
                stage.until("the message", |stage| stage.shown).await;
                stage.worker.send(MatrixCmd::InThread {
                    root: ROOT.to_owned(),
                    command: Box::new(mark),
                });
            }
            Read::WithTheOthers => stage.worker.send(MatrixCmd::MarkRoomsRead {
                room_ids: vec![ROOM.to_owned()],
                public: false,
            }),
        }
        stage
            .until("the receipt", |stage| {
                let requests = stage.server.requests();
                requests.iter().any(|r| r.path.contains("/receipt/"))
            })
            .await;
        assert_eq!(stage.told, [""; 0]);
        stage.lists.add_permits(1000);
        if read != Read::InItsThread {
            // (It is counted until the receipt is back, as in every room. A thread is counted by
            // itself.)
            stage
                .until("the count", |stage| stage.counts.last() == Some(&(1, 1)))
                .await;
        }
        stage.a_while(1000).await;
        assert_eq!(stage.told, [""; 0], "{read:?}");
        stage.end().await;
    }
}

/// The server sends the message once more, with something newer, now that the SDK knows we are
/// in the room and applies the rules to it: it counts the message itself from then on, and
/// tells of it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_the_sdk_counts_after_all_is_counted_and_told_once() {
    let mut stage = Stage::new("again", Does::default(), Duration::ZERO).await;
    stage.room_comes(0).await;
    stage.told_once().await;
    stage.again.store(true, Ordering::SeqCst);
    // (Asked for what follows the third answer: the worker has that one.)
    stage
        .until("the message again", |stage| {
            let requests = stage.server.requests();
            requests.iter().any(|r| r.query.contains("pos=3"))
        })
        .await;
    stage.a_while(700).await;
    let counted: Vec<_> = stage.counts.iter().map(|(count, _)| *count).collect();
    assert!(counted.iter().all(|count| *count <= 1), "{counted:?}");
    assert_eq!(counted.last(), Some(&1));
    assert_eq!(stage.told, ["hello, late"]);
    stage.end().await;
}

/// The worker had seen to the room. Then we were out of it, by our own doing or not, and join it
/// again on bob's invitation. With that the SDK has forgotten who is in the room.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_told_and_counted_in_a_room_we_left_and_joined_again() {
    for (at_the_start, leaves) in [(true, false), (false, false), (true, true), (false, true)] {
        let name = format!("back-{at_the_start}-{leaves}");
        let does = Does {
            at_the_start,
            invites_again: true,
            ..Does::default()
        };
        let mut stage = Stage::new(&name, does, Duration::ZERO).await;
        // Who is in the room is asked for if the server did not say that we are. (And if the
        // worker looks before the SDK has stored that.)
        stage.a_while(700).await;
        let before = stage.asked_for(ROOM);
        assert!(at_the_start || before == 1, "{name}: {before}");
        if leaves {
            stage.worker.send(MatrixCmd::Manage(ManageCmd::Leave {
                room_id: ROOM.to_owned(),
            }));
            stage.until("us to leave", |stage| stage.left).await;
        }
        stage.come.store(true, Ordering::SeqCst);
        stage.until("the invitation", |stage| stage.invited).await;
        stage.worker.send(MatrixCmd::Join {
            room_id: ROOM.to_owned(),
        });
        stage.until("us to join", |stage| !stage.invited).await;
        stage.a_while(300).await;
        stage.told.clear();
        stage.again.store(true, Ordering::SeqCst);
        stage.told_once().await;
        // (At once, if the members were there before it.)
        assert!(
            stage.told[0].starts_with("hello"),
            "{name}: {:?}",
            stage.told
        );
        assert_eq!(stage.asked_for(ROOM), before + 1, "{name}");
        stage.end().await;
    }
}

/// The worker takes a while from the start of the sync until it listens, and the first answer
/// is there before that: what it brings is announced.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_in_an_answer_that_comes_while_the_worker_starts_is_told() {
    for (name, takes) in [("start", 0), ("slow-start", 1000)] {
        let does = Does {
            at_the_start: true,
            ..Does::default()
        };
        let mut stage = Stage::new(name, does, Duration::from_millis(takes)).await;
        stage.told_once().await;
        assert_eq!(stage.told, ["hello"], "a start of {takes} ms");
        stage.end().await;
    }
}

/// Right after a login the list of who is ignored comes in the same answer as the message.
#[tokio::test(flavor = "multi_thread")]
async fn who_is_ignored_is_not_told_of_when_the_first_answer_says_so() {
    let does = Does {
        at_the_start: true,
        bob_is_ignored: true,
        ..Does::default()
    };
    for round in 0..10 {
        let name = format!("ignored-{round}");
        let mut stage = Stage::new(&name, does, Duration::ZERO).await;
        stage
            .until("the notice kept quiet", |stage| stage.suppressed > 0)
            .await;
        assert_eq!(stage.ignored, [BOB], "round {round}");
        stage.a_while(500).await;
        assert_eq!(stage.told, [""; 0], "round {round}");
        assert_eq!(stage.suppressed, 1, "round {round}");
        stage.end().await;
    }
}

/// At a real server: rooms that ann joins elsewhere while her app runs, where bob writes at
/// once, and one where he does while the app logs in. Continuwuity sends no word of ann with a
/// room, and with a dozen rooms at the login the worker is busy with their members meanwhile.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_is_written_right_after_we_joined_is_told_and_counted_once_on_a_server() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRoom, RoomPreset};
    use matrix_sdk::ruma::events::Mentions;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    for others in [0, 12] {
        let (ann, password) = new_account("knownann").await;
        let (bob, bobs) = new_account("knownbob").await;
        let elsewhere = another_login(&ann, &password).await;
        let bob = another_login(&bob, &bobs).await;
        let me = elsewhere.user_id().unwrap().to_owned();
        let room = async |name: String| {
            let mut create = CreateRoom::new();
            create.name = Some(name);
            // (Open to all. Had the app heard of an invitation, the room could look like one for
            // half a minute more, see `still_joined`.)
            create.preset = Some(RoomPreset::PublicChat);
            let room = bob.create_room(create).await.expect("a room");
            elsewhere
                .join_room_by_id(room.room_id())
                .await
                .expect("ann joins");
            room
        };
        for n in 0..others {
            room(format!("Other {n}")).await;
        }
        let root =
            std::env::temp_dir().join(format!("mr-late-real-{others}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (worker, mut events) = spawn_with(
            worker_paths(&root, "late"),
            WorkerOptions::app(SecretStoreMode::File, false),
        );
        for n in 0..6 {
            if n == 0 {
                worker.send(MatrixCmd::LoginPassword {
                    homeserver: homeserver(),
                    username: ann.clone(),
                    password: password.clone().into(),
                });
            }
            let room = room(format!("New {n}")).await;
            let hello = format!("hello {n}");
            let mut content = RoomMessageEventContent::text_plain(hello.as_str());
            content.mentions = Some(Mentions::with_user_ids([me.clone()]));
            room.send(content).await.expect("bob writes");
            let (mut told, mut counts) = (Vec::new(), vec![(0, 0)]);
            let mut end = tokio::time::Instant::now() + Duration::from_secs(20);
            let mut done = false;
            while let Ok(event) = tokio::time::timeout_at(end, events.recv()).await {
                match event.expect("the worker stopped") {
                    MatrixEvent::Notice(notice) if notice.body == hello => told.push("at once"),
                    MatrixEvent::LateNotice(notice) if notice.body == hello => told.push("late"),
                    MatrixEvent::Rooms(rooms) => {
                        let room = rooms.iter().find(|summary| summary.id == *room.room_id());
                        counts.extend(room.map(|room| (room.notifications, room.mentions)));
                        counts.dedup();
                    }
                    _ => {}
                }
                // Then a moment longer: that was all.
                if !done && !told.is_empty() && counts.last() == Some(&(1, 1)) {
                    done = true;
                    end = tokio::time::Instant::now() + Duration::from_secs(2);
                }
            }
            println!("others {others}, room {n}: told {told:?}, counted {counts:?}");
            assert_eq!(told.len(), 1, "room {n}, {others} others: {counts:?}");
            assert_eq!(counts, [(0, 0), (1, 1)], "room {n}, {others} others");
        }
        worker.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// At a real server: bob writes in a room, one message after the other, and ann joins it in the
/// app meanwhile, on his invitation. She is told of what he writes from then on, and counts that.
/// (What he wrote since the invitation comes with the join.)
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_was_written_before_we_joined_is_not_told_on_a_server() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRoom, RoomPreset};
    use matrix_sdk::ruma::api::client::state::get_state_event_for_key::v3::Request as StateOf;
    use matrix_sdk::ruma::events::StateEventType;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    const AFTER: [&str; 3] = ["after 0", "after 1", "after 2"];
    const AT_MOST: Duration = Duration::from_secs(40);
    let (ann, password) = new_account("livelyann").await;
    let (bob, bobs) = new_account("livelybob").await;
    let bob = another_login(&bob, &bobs).await;
    let me = another_login(&ann, &password).await;
    let me = me.user_id().unwrap().to_owned();
    let root = std::env::temp_dir().join(format!("mr-lively-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (worker, mut events) = spawn_with(
        worker_paths(&root, "lively"),
        WorkerOptions::app(SecretStoreMode::File, false),
    );
    worker.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: ann.clone(),
        password: password.into(),
    });
    let said = |event: Option<MatrixEvent>| event.expect("the worker stopped");
    let caught_up = async { while !matches!(said(events.recv().await), MatrixEvent::CaughtUp) {} };
    let ended = tokio::time::timeout(AT_MOST, caught_up).await;
    ended.expect("the app has caught up");
    for round in 0..4 {
        let mut create = CreateRoom::new();
        create.name = Some(format!("Lively {round}"));
        // (Who comes later sees what was written before.)
        create.preset = Some(RoomPreset::PrivateChat);
        let room = bob.create_room(create).await.expect("a room");
        room.invite_user_by_id(&me).await.expect("bob invites ann");
        let id = room.room_id().to_string();
        let summary = |event: MatrixEvent| match event {
            MatrixEvent::Rooms(rooms) => rooms.into_iter().find(|room| room.id == id),
            _ => None,
        };
        let invited = |room: crate::matrix::RoomSummary| room.category == RoomCategory::Invite;
        let listed = async { while !summary(said(events.recv().await)).is_some_and(invited) {} };
        let ended = tokio::time::timeout(AT_MOST, listed).await;
        ended.expect("the invitation is there");
        for n in 0..12 {
            let content = RoomMessageEventContent::text_plain(format!("before {n}"));
            room.send(content).await.expect("bob writes");
        }
        worker.send(MatrixCmd::Join {
            room_id: id.clone(),
        });
        // Bob goes on as soon as she is in, as the server has it. (His client would ask it once
        // only.)
        let is_in = async || {
            let member = StateEventType::RoomMember;
            let her = StateOf::new(room.room_id().to_owned(), member, me.to_string());
            let answer = bob.send(her).await;
            answer.is_ok_and(|her| her.event_or_content.get().contains(r#""join""#))
        };
        let joined = async {
            while !is_in().await {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let ended = tokio::time::timeout(AT_MOST, joined).await;
        ended.expect("ann is in");
        for body in AFTER {
            let content = RoomMessageEventContent::text_plain(body);
            room.send(content).await.expect("bob writes");
        }
        let (mut told, mut counted) = (Vec::new(), 0);
        let mut end = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut done = false;
        while let Ok(event) = tokio::time::timeout_at(end, events.recv()).await {
            match said(event) {
                MatrixEvent::Notice(notice) | MatrixEvent::LateNotice(notice)
                    if notice.room_id == id =>
                {
                    // (The invitation has nobody's words.)
                    told.extend((!notice.sender.is_empty()).then_some(notice.body));
                }
                event => {
                    if let Some(room) = summary(event) {
                        counted = room.notifications;
                    }
                }
            }
            // Then a moment longer: that was all.
            if !done && told.len() >= AFTER.len() && counted >= 3 {
                done = true;
                end = tokio::time::Instant::now() + Duration::from_secs(2);
            }
        }
        println!("room {round}: told {told:?}, counted {counted}");
        assert_eq!(told, AFTER, "room {round}");
        assert_eq!(counted, 3, "room {round}");
    }
    worker.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// At a real server: ann is out of a room, by her own doing or by bob's, and he invites her
/// again. She joins it in the same session, and he writes at once.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_is_written_after_we_joined_again_is_told_and_counted_once_on_a_server() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::Mentions;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let (ann, password) = new_account("backann").await;
    let (bob, bobs) = new_account("backbob").await;
    let elsewhere = another_login(&ann, &password).await;
    let bob = another_login(&bob, &bobs).await;
    let me = elsewhere.user_id().unwrap().to_owned();
    let root = std::env::temp_dir().join(format!("mr-late-back-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (worker, mut events) = spawn_with(
        worker_paths(&root, "late"),
        WorkerOptions::app(SecretStoreMode::File, false),
    );
    worker.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: ann.clone(),
        password: password.clone().into(),
    });
    for leaves in [true, false] {
        let mut create = CreateRoom::new();
        create.name = Some(format!("Back {leaves}"));
        create.invite = vec![me.clone()];
        let room = bob.create_room(create).await.expect("a room");
        let id = room.room_id().to_string();
        // How the room list has the room: not at all, as an invitation, or as joined.
        let listed = async |events: &mut MatrixEventRx, wanted: Option<bool>, secs: u64| {
            let look = async {
                loop {
                    let event = events.recv().await.expect("the worker stopped");
                    let MatrixEvent::Rooms(rooms) = event else {
                        continue;
                    };
                    let room = rooms.iter().find(|room| room.id == id);
                    if room.map(|room| room.category == RoomCategory::Invite) == wanted {
                        break;
                    }
                }
            };
            let ended = tokio::time::timeout(Duration::from_secs(secs), look).await;
            ended.is_ok()
        };
        let join = || {
            worker.send(MatrixCmd::Join {
                room_id: room.room_id().to_string(),
            });
        };
        assert!(listed(&mut events, Some(true), 40).await, "invited");
        join();
        assert!(listed(&mut events, Some(false), 40).await, "joined");
        // The worker sees to who is in the room.
        tokio::time::sleep(Duration::from_secs(3)).await;
        if leaves {
            worker.send(MatrixCmd::Manage(ManageCmd::Leave {
                room_id: room.room_id().to_string(),
            }));
        } else {
            room.kick_user(&me, None).await.expect("ann is out");
        }
        // (Of being put out Continuwuity says nothing, so there the room is listed until the next
        // invitation.)
        let gone = listed(&mut events, None, if leaves { 40 } else { 5 }).await;
        assert!(gone || !leaves, "left, and still listed");
        room.invite_user_by_id(&me).await.expect("ann is invited");
        assert!(listed(&mut events, Some(true), 40).await, "invited");
        join();
        assert!(listed(&mut events, Some(false), 40).await, "joined");
        let mut content = RoomMessageEventContent::text_plain("hello");
        content.mentions = Some(Mentions::with_user_ids([me.clone()]));
        room.send(content).await.expect("bob writes");
        let (mut told, mut counts) = (Vec::new(), vec![(0, 0)]);
        let mut end = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut done = false;
        while let Ok(event) = tokio::time::timeout_at(end, events.recv()).await {
            match event.expect("the worker stopped") {
                MatrixEvent::Notice(notice) if notice.body == "hello" => told.push("at once"),
                MatrixEvent::LateNotice(notice) if notice.body == "hello" => told.push("late"),
                MatrixEvent::Rooms(rooms) => {
                    let room = rooms.iter().find(|summary| summary.id == *room.room_id());
                    counts.extend(room.map(|room| (room.notifications, room.mentions)));
                    counts.dedup();
                }
                _ => {}
            }
            // Then a moment longer: that was all.
            if !done && !told.is_empty() && counts.last() == Some(&(1, 1)) {
                done = true;
                end = tokio::time::Instant::now() + Duration::from_secs(2);
            }
        }
        println!("leaves {leaves}: told {told:?}, counted {counts:?}");
        assert_eq!(told.len(), 1, "leaves {leaves}: {counts:?}");
        assert_eq!(counts, [(0, 0), (1, 1)], "leaves {leaves}");
    }
    worker.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}
