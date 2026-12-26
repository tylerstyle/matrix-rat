//! What came into a room before our own membership of it was known, with the real worker: it is
//! told and counted once, whoever has the room's members fetched first.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::matrix::left::testing::BOB;
use crate::matrix::spaces::fake;
use crate::matrix::verify::tests::{another_login, homeserver, new_account, worker_paths};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, WorkerOptions, spawn_with,
};

const ROOM: &str = "!late:localhost";
const EVE: &str = "@eve:localhost";

fn now_ms() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap()
}

/// Bob writes `hello` and mentions us.
fn hello() -> Value {
    json!({
        "type": "m.room.message",
        "event_id": "$hello",
        "sender": BOB,
        "origin_server_ts": now_ms(),
        "content": {
            "msgtype": "m.text",
            "body": "hello",
            "m.mentions": { "user_ids": [fake::ME] },
        },
    })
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
                        "timeline": [hello()],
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
                        if does.at_the_start {
                            rooms.insert(ROOM.to_owned(), late(1000));
                        }
                        Some(Value::Object(rooms))
                    }
                    1 if !does.at_the_start && come.load(Ordering::SeqCst) => {
                        Some(json!({ ROOM: late(1000) }))
                    }
                    2 if again.load(Ordering::SeqCst) => {
                        let mut room = late(1001);
                        // (By bob: with something of our own, all before it would be read.)
                        let mut topic = fake::state("m.room.topic", "", json!({ "topic": "News" }));
                        topic["sender"] = json!(BOB);
                        room["timeline"] = json!([hello(), topic]);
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
            MatrixEvent::Timeline { .. } => self.shown = true,
            MatrixEvent::UserProfile { .. } => self.looked_up = true,
            MatrixEvent::Rooms(rooms) => {
                if let Some(room) = rooms.into_iter().find(|room| room.id == ROOM) {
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

/// The user opens the room and reads it before its members are there. The server has the
/// receipt, but its next answer is still to come.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_read_here_meanwhile_is_not_told_late() {
    let does = Does {
        holds_the_list: true,
        ..Does::default()
    };
    let mut stage = Stage::new("read", does, Duration::ZERO).await;
    stage.room_comes(0).await;
    stage.open();
    stage.until("the messages", |stage| stage.shown).await;
    stage.worker.send(MatrixCmd::MarkRead {
        room_id: ROOM.to_owned(),
        public: false,
    });
    stage
        .until("the receipt", |stage| {
            let requests = stage.server.requests();
            requests.iter().any(|r| r.path.contains("/receipt/"))
        })
        .await;
    assert_eq!(stage.told, [""; 0]);
    stage.lists.add_permits(1000);
    // (It is counted until the receipt is back, as in every room.)
    stage
        .until("the count", |stage| stage.counts.last() == Some(&(1, 1)))
        .await;
    stage.a_while(700).await;
    assert_eq!(stage.told, [""; 0]);
    stage.end().await;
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
        stage.a_while(700).await;
        assert_eq!(stage.told, [""; 0], "round {round}");
        stage.end().await;
    }
}

/// At a real server: rooms that ann joins elsewhere while her app runs, where bob writes at
/// once, and one where he does while the app logs in. Continuwuity sends no word of ann with a
/// room, and with a dozen rooms at the login the worker is busy with their members meanwhile.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn what_is_written_right_after_we_joined_is_told_and_counted_once_on_a_server() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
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
            create.invite = vec![me.clone()];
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
