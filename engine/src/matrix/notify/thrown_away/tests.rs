//! We accept bob's invitation to a room where much is written, with the real worker. The server
//! says nothing of our own membership, as Continuwuity, and its answers with the room are there
//! before the one to the join.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::{Line, Message, NEWEST};
use crate::locks::lock_or_recover;
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::BOB;
use crate::matrix::notify::tests::{now_ms, timeline_message_json};
use crate::matrix::spaces::fake;
use crate::matrix::verify::tests::worker_paths;
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, RoomCategory, SecretStoreMode,
    WorkerOptions, matrix_event_channel, spawn_with,
};

const ROOM: &str = "!lively:localhost";
/// The server does not say.
const NO: &str = r#"{"errcode":"M_FORBIDDEN","error":"no"}"#;

/// Bob writes `body`.
fn says(body: &str) -> Value {
    timeline_message_json(&id_of(body), now_ms(), body, None)
}

fn id_of(body: &str) -> String {
    format!("${}:localhost", body.replace(' ', "-"))
}

fn we(membership: &str, before: Option<&str>) -> Value {
    let mut event = fake::state(
        "m.room.member",
        fake::ME,
        json!({ "membership": membership }),
    );
    event["origin_server_ts"] = json!(now_ms());
    if let Some(before) = before {
        event["unsigned"] = json!({ "prev_content": { "membership": before } });
    } else {
        event["sender"] = json!(BOB);
    }
    event
}

/// Who is in the room, as the server lists them when it is asked.
fn members() -> String {
    let member = |who: &str| {
        let mut event = fake::state("m.room.member", who, json!({ "membership": "join" }));
        event["room_id"] = json!(ROOM);
        event
    };
    json!({ "chunk": [member(BOB), member(fake::ME)] }).to_string()
}

/// What the server's answers bring, after the first with nothing: bob's invitation, the room with
/// all since then, and one message each.
fn answers() -> [Vec<Value>; 5] {
    let since = vec![
        says("before 0"),
        says("before 1"),
        we("join", Some("invite")),
        says("after 0"),
        says("after 1"),
    ];
    let (third, fourth) = (vec![says("after 2")], vec![says("after 3")]);
    [vec![], vec![we("invite", None)], since, third, fourth]
}

/// What the server does when it is asked for the order of the messages.
#[derive(Clone, Copy, PartialEq)]
enum Order {
    Told,
    /// It takes until the test lets go.
    Held,
    Refused,
    /// It never answers.
    Never,
}

struct Stage {
    server: fake::Server,
    worker: MatrixHandle,
    events: MatrixEventRx,
    root: PathBuf,
    /// The last of [`answers`] that may come.
    may_come: Arc<AtomicUsize>,
    /// Lets the answer to our join go, and the one that has the order.
    join: Arc<Semaphore>,
    order: Arc<Semaphore>,
    invited: Option<bool>,
    told: Vec<String>,
}

impl Stage {
    /// We have the invitation and accept it, and nothing has come since. `read` is what we have
    /// read last in another client, as the answer with the room says.
    async fn new(name: &str, order: Order, read: Option<&'static str>) -> Self {
        let may_come = Arc::new(AtomicUsize::new(0));
        let (join, held) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let answers = Arc::new(answers());
        let sync = fake::syncing({
            let (may_come, answers) = (may_come.clone(), answers.clone());
            move |at| {
                let brings = answers.get(at)?;
                if at > may_come.load(Ordering::SeqCst) {
                    return None;
                }
                Some(match at {
                    0 => json!({}),
                    1 => {
                        json!({ ROOM: { "initial": true, "bump_stamp": 1, "invite_state": brings } })
                    }
                    _ => json!({ ROOM: {
                        "bump_stamp": at,
                        "joined_count": 2,
                        "prev_batch": "earlier",
                        "timeline": brings,
                    } }),
                })
            }
        });
        let answer = {
            let (may_come, join, held) = (may_come.clone(), join.clone(), held.clone());
            move |request: &fake::Request| {
                if request.method == "POST" && request.path.contains("/join") {
                    let joined = json!({ "room_id": ROOM }).to_string();
                    return Some(fake::Reply::Held(join.clone(), joined));
                }
                if is_question(request) {
                    // All that has happened by now, the newest first.
                    let so_far = &answers[1..=may_come.load(Ordering::SeqCst)];
                    let newest_first: Vec<_> = so_far.iter().flatten().rev().collect();
                    let there = json!({ "start": "now", "chunk": newest_first }).to_string();
                    return Some(match order {
                        Order::Told => fake::Reply::Json(there),
                        Order::Held => fake::Reply::Held(held.clone(), there),
                        Order::Refused => fake::Reply::Status(403, NO.to_owned()),
                        Order::Never => fake::Reply::Never,
                    });
                }
                if request.path.ends_with("/members") {
                    return Some(fake::Reply::Json(members()));
                }
                let mut reply = sync(request);
                if let Some(read) = read
                    && let Some(fake::Reply::Json(body)) = &mut reply
                    && body.contains("before 0")
                {
                    let mut answer: Value = serde_json::from_str(body).unwrap();
                    answer["extensions"]["receipts"]["rooms"][ROOM] = json!({
                        "type": "m.receipt",
                        "content": { id_of(read): { "m.read": { fake::ME: { "ts": now_ms() } } } },
                    });
                    *body = answer.to_string();
                }
                reply
            }
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let root =
            std::env::temp_dir().join(format!("mr-thrown-away-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (worker, events) = spawn_with(
            worker_paths(&root, "lively"),
            WorkerOptions::agent(SecretStoreMode::File),
        );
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
            may_come,
            join,
            order: held,
            invited: None,
            told: Vec::new(),
        };
        stage.comes(1);
        stage
            .until("the invitation", |stage| stage.invited == Some(true))
            .await;
        stage.worker.send(MatrixCmd::Join {
            room_id: ROOM.to_owned(),
        });
        stage
            .until("our join", |stage| {
                let requests = stage.server.requests();
                let mut posts = requests.iter().filter(|r| r.method == "POST");
                posts.any(|r| r.path.contains("/join"))
            })
            .await;
        stage
    }

    /// The server has news up to the answer `last`.
    fn comes(&self, last: usize) {
        self.may_come.store(last, Ordering::SeqCst);
    }

    /// The answer to our join is there.
    async fn went_in(&mut self) {
        self.join.add_permits(1);
        self.until("the room", |stage| stage.invited == Some(false))
            .await;
    }

    /// How often the server was asked for the order.
    fn questions(&self) -> usize {
        let requests = self.server.requests();
        requests.iter().filter(|r| is_question(r)).count()
    }

    fn take(&mut self, event: MatrixEvent) {
        match event {
            MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
            MatrixEvent::Notice(notice) | MatrixEvent::LateNotice(notice) => {
                self.told.push(notice.body);
            }
            MatrixEvent::Rooms(rooms) => {
                let room = rooms.into_iter().find(|room| room.id == ROOM);
                self.invited = room.map(|room| room.category == RoomCategory::Invite);
            }
            _ => {}
        }
    }

    /// Takes in what the worker tells until `done`.
    async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        while !done(self) {
            let is_late = tokio::time::Instant::now() >= end;
            assert!(!is_late, "waited in vain for {what}: told {:?}", self.told);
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

    /// Waits until as many are told as there are in `bodies`, and whether it is those and no more.
    async fn tells(&mut self, bodies: &[&str]) {
        self.until("the messages", |stage| stage.told.len() >= bodies.len())
            .await;
        self.a_while(500).await;
        assert_eq!(self.told, bodies);
    }

    async fn end(mut self) {
        // (Nothing but the question about the order is still on its way then.)
        self.join.add_permits(1);
        self.worker.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Whether the server is asked for the order of the messages.
fn is_question(request: &fake::Request) -> bool {
    let limit = format!("limit={NEWEST}");
    request.path.ends_with("/messages") && request.query.split('&').any(|part| part == limit)
}

/// The server is asked once for all that came with one answer, and not at all once the room's
/// cache has the messages.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_written_before_we_joined_is_not_told_if_the_room_comes_before_the_join() {
    let mut stage = Stage::new("order", Order::Told, None).await;
    stage.comes(2);
    stage.tells(&["after 0", "after 1"]).await;
    assert_eq!(stage.questions(), 1);
    stage.comes(3);
    stage.tells(&["after 0", "after 1", "after 2"]).await;
    assert_eq!(stage.questions(), 2);
    stage.went_in().await;
    stage.comes(4);
    stage
        .tells(&["after 0", "after 1", "after 2", "after 3"])
        .await;
    assert_eq!(stage.questions(), 2);
    stage.end().await;
}

/// The receipt is on the last message that came with the join: so the one before it was read, too.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_read_in_another_client_is_not_told_if_the_room_comes_before_the_join() {
    let mut stage = Stage::new("read", Order::Told, Some("after 1")).await;
    stage.comes(2);
    stage
        .until("the question", |stage| stage.questions() > 0)
        .await;
    stage.comes(3);
    stage.tells(&["after 2"]).await;
    stage.end().await;
}

/// We are in the room by the time that the next message comes, and the cache has it. It is told in
/// its turn, not before those that the server is still asked about.
#[tokio::test(flavor = "multi_thread")]
async fn what_comes_while_the_server_is_asked_is_told_in_its_order() {
    let mut stage = Stage::new("held", Order::Held, None).await;
    stage.comes(2);
    stage
        .until("the question", |stage| stage.questions() > 0)
        .await;
    stage.went_in().await;
    stage.comes(3);
    stage.a_while(1000).await;
    assert_eq!(stage.told, [""; 0]);
    stage.order.add_permits(1000);
    stage.tells(&["after 0", "after 1", "after 2"]).await;
    assert_eq!(stage.questions(), 1);
    stage.end().await;
}

/// One notice too many rather than one missed.
#[tokio::test(flavor = "multi_thread")]
async fn all_is_told_if_the_server_does_not_give_the_order() {
    let mut stage = Stage::new("refused", Order::Refused, None).await;
    stage.comes(2);
    stage
        .tells(&["before 0", "before 1", "after 0", "after 1"])
        .await;
    stage.end().await;
}

/// A server that never answers does not hold up the end of the session.
#[tokio::test(flavor = "multi_thread")]
async fn the_session_ends_while_the_server_is_asked() {
    let mut stage = Stage::new("never", Order::Never, None).await;
    stage.comes(2);
    stage
        .until("the question", |stage| stage.questions() > 0)
        .await;
    let ended = tokio::time::timeout(super::PATIENCE / 2, stage.end()).await;
    ended.expect("the worker stops at once");
}

/// The SDK tells of one message after the other, and here the server has answered each time before
/// the next. It is asked again only for a message that it has not told of, and not again at once if
/// it did not answer.
#[tokio::test]
async fn the_server_is_asked_once_although_the_messages_come_one_by_one() {
    for (order, told) in [
        (Order::Told, &["after 0", "after 1"][..]),
        (
            Order::Refused,
            &["before 0", "before 1", "after 0", "after 1"][..],
        ),
    ] {
        let there = [
            says("before 0"),
            says("before 1"),
            we("join", Some("invite")),
            says("after 0"),
            says("after 1"),
        ];
        let newest_first: Vec<_> = there.iter().rev().collect();
        let chunk = json!({ "start": "now", "chunk": newest_first }).to_string();
        let answer = move |request: &fake::Request| {
            is_question(request).then(|| match order {
                Order::Refused => fake::Reply::Status(403, NO.to_owned()),
                Order::Told | Order::Held | Order::Never => fake::Reply::Json(chunk.clone()),
            })
        };
        let rooms = json!({ "join": { ROOM: fake::joined(false, vec![]) } });
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let client = fake::client(&server).await;
        let room = client.rooms().pop().expect("the room");
        let (line, left) = (Line::default(), LeftRooms::default());
        let (events, mut said) = matrix_event_channel();
        let questions = || server.requests().iter().filter(|r| is_question(r)).count();
        let comes = async |body: &str| {
            let message = Message {
                id: id_of(body).try_into().unwrap(),
                sent: MilliSecondsSinceUnixEpoch::now(),
                thread: None,
                is_news: false,
                event: MatrixEvent::Error(body.to_owned()),
            };
            line.take(&room, message, &events, &left);
            let through = async {
                while !lock_or_recover(&line.waits).rooms.is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let through = tokio::time::timeout(Duration::from_secs(20), through).await;
            through.expect("the message is seen to");
        };
        for body in ["before 0", "before 1", "after 0", "after 1"] {
            comes(body).await;
        }
        let bodies: Vec<_> = std::iter::from_fn(|| said.try_recv().ok())
            .map(|event| match event {
                MatrixEvent::Error(body) => body,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(bodies, told);
        assert_eq!(questions(), 1);
        comes("not in the answer").await;
        assert_eq!(questions(), if order == Order::Told { 2 } else { 1 });
    }
}
