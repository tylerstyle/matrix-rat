//! PROBE: rooms in which something else than `OwnMembers` has our membership known first.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::matrix::left::testing::BOB;
use crate::matrix::spaces::fake;
use crate::matrix::verify::tests::{wait_for, worker_paths};
use crate::matrix::{MatrixCmd, MatrixEvent, SecretStoreMode, WorkerOptions, spawn_with};

const ROOM: &str = "!late:localhost";
const EVE: &str = "@eve:localhost";

fn now_ms() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap()
}

fn said(id: &str, body: &str) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": BOB,
        "origin_server_ts": now_ms(),
        "content": { "msgtype": "m.text", "body": body, "m.mentions": { "user_ids": [fake::ME] } },
    })
}

fn is_in(who: &str) -> Value {
    let mut event = fake::state("m.room.member", who, json!({ "membership": "join" }));
    event["sender"] = json!(who);
    event
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum First {
    Nobody,
    OurJoin,
    Profile,
    Opened,
    Invited,
    AtTheStart,
    Refused,
}

async fn round(first: First, quiet: usize, takes: u64, n: usize) -> String {
    let more = Arc::new(AtomicBool::new(false));
    let hold = Arc::new(Semaphore::new(0));
    let joined = Arc::new(AtomicBool::new(false));
    let sync = fake::syncing({
        let (more, joined) = (more.clone(), joined.clone());
        move |at| {
            let create = || {
                fake::state(
                    "m.room.create",
                    "",
                    json!({ "creator": BOB, "room_version": "10" }),
                )
            };
            let late = || {
                let mut state = vec![create(), is_in(BOB)];
                let mut timeline = Vec::new();
                match first {
                    First::OurJoin | First::Invited => timeline.push(is_in(fake::ME)),
                    First::AtTheStart => state.push(is_in(fake::ME)),
                    _ => {}
                }
                timeline.push(said("$hello", "hello"));
                json!({
                    "name": "Late",
                    "initial": true,
                    "bump_stamp": 1000,
                    "joined_count": 3,
                    "invited_count": 0,
                    "required_state": state,
                    "timeline": timeline,
                })
            };
            match at {
                0 => {
                    let mut rooms = serde_json::Map::new();
                    for q in 0..quiet {
                        rooms.insert(
                            format!("!q{q}:localhost"),
                            json!({
                                "name": format!("Quiet {q}"),
                                "initial": true,
                                "bump_stamp": q,
                                "joined_count": 2,
                                "required_state": [create(), is_in(BOB)],
                                "timeline": [],
                            }),
                        );
                    }
                    if first == First::AtTheStart {
                        rooms.insert(ROOM.to_owned(), late());
                    }
                    if first == First::Invited {
                        let mut ours = fake::state(
                            "m.room.member",
                            fake::ME,
                            json!({ "membership": "invite" }),
                        );
                        ours["sender"] = json!(BOB);
                        rooms.insert(
                            ROOM.to_owned(),
                            json!({
                                "initial": true,
                                "invite_state": [create(), is_in(BOB), ours],
                            }),
                        );
                    }
                    Some(Value::Object(rooms))
                }
                1 if first == First::AtTheStart => None,
                1 if first == First::Invited && !joined.load(Ordering::SeqCst) => None,
                1 if more.load(Ordering::SeqCst) => Some(json!({ ROOM: late() })),
                _ => None,
            }
        }
    });
    let asked = AtomicUsize::new(0);
    let list = |room: &str, people: &[&str]| {
        let chunk: Vec<Value> = people
            .iter()
            .map(|who| {
                let mut event = is_in(who);
                event["room_id"] = json!(room);
                event
            })
            .collect();
        json!({ "chunk": chunk }).to_string()
    };
    let server = fake::Server::answering(
        json!({}),
        Box::new({
            let hold = hold.clone();
            let joined = joined.clone();
            move |request| {
                if request.path.contains("/join") {
                    joined.store(true, Ordering::SeqCst);
                    return Some(fake::Reply::Json(json!({ "room_id": ROOM }).to_string()));
                }
                if request.path.ends_with("/members") {
                    if request.path.contains(ROOM) {
                        if first == First::Refused && asked.fetch_add(1, Ordering::SeqCst) == 0 {
                            let no = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
                            return Some(fake::Reply::Status(403, no.to_string()));
                        }
                        return Some(fake::Reply::Json(list(ROOM, &[BOB, EVE, fake::ME])));
                    }
                    let id = request
                        .path
                        .split('/')
                        .rev()
                        .nth(1)
                        .unwrap_or_default()
                        .to_owned();
                    return Some(fake::Reply::Held(hold.clone(), list(&id, &[BOB, fake::ME])));
                }
                sync(request)
            }
        }),
    )
    .await;
    let root = std::env::temp_dir().join(format!(
        "mr-known-{first:?}-{quiet}-{takes}-{n}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let options = WorkerOptions {
        start_takes: Duration::from_millis(takes),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(worker_paths(&root, "known"), options);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    wait_for(&mut events, "caught up", |e| {
        matches!(e, MatrixEvent::CaughtUp)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    more.store(true, Ordering::SeqCst);
    if first == First::Invited {
        handle.send(MatrixCmd::Join {
            room_id: ROOM.to_owned(),
        });
    }
    let mut notices = Vec::new();
    let mut last = None;
    let mut shown = false;
    let began = tokio::time::Instant::now();
    let mut acted = false;
    let mut released = false;
    let mut profile = String::new();
    while began.elapsed() < Duration::from_secs(5) {
        if began.elapsed() > Duration::from_millis(1500) && !acted {
            acted = true;
            match first {
                First::Profile | First::Refused => handle.send(MatrixCmd::FetchUserProfile {
                    request: 1,
                    user_id: EVE.to_owned(),
                    room_id: Some(ROOM.to_owned()),
                }),
                First::Opened => {
                    handle.send(MatrixCmd::OpenRoom {
                        room_id: ROOM.to_owned(),
                        generation: 1,
                    });
                }
                _ => {}
            }
        }
        if began.elapsed() > Duration::from_millis(2500) && !released {
            released = true;
            hold.add_permits(1000);
        }
        let next = tokio::time::timeout(Duration::from_millis(100), events.recv()).await;
        match next {
            Ok(Some(MatrixEvent::Notice(notice))) => notices.push(notice.body),
            Ok(Some(MatrixEvent::LateNotice(notice))) => {
                notices.push(format!("{}, late", notice.body))
            }
            Ok(Some(MatrixEvent::Rooms(rooms))) => {
                last = rooms
                    .iter()
                    .find(|room| room.id == ROOM)
                    .map(|room| (room.notifications, room.mentions, room.unread));
            }
            Ok(Some(MatrixEvent::Timeline { .. })) => shown = true,
            Ok(Some(MatrixEvent::UserProfile { result, .. })) => {
                profile = format!("{}", result.is_ok())
            }
            Ok(None) => panic!("the worker stopped"),
            _ => {}
        }
    }
    let lists = server
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/members") && r.path.contains(ROOM))
        .count();
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    format!(
        "told {notices:?}, (count, mentions, unread) {last:?}, lists {lists}, shown {shown}, profile {profile}"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe() {
    for (first, quiet, takes, rounds) in [
        (First::Nobody, 0, 0, 5),
        (First::Nobody, 8, 0, 5),
        (First::OurJoin, 0, 0, 30),
        (First::OurJoin, 8, 0, 10),
        (First::Invited, 0, 0, 30),
        (First::Invited, 8, 0, 10),
        (First::Profile, 0, 0, 5),
        (First::Profile, 8, 0, 5),
        (First::Opened, 0, 0, 5),
        (First::Opened, 8, 0, 5),
        (First::Refused, 0, 0, 5),
        (First::AtTheStart, 0, 0, 30),
        (First::AtTheStart, 0, 1000, 5),
    ] {
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        let mut under_way = futures::StreamExt::buffer_unordered(
            futures::stream::iter((0..rounds).map(|n| round(first, quiet, takes, n))),
            6,
        );
        while let Some(what) = futures::StreamExt::next(&mut under_way).await {
            *seen.entry(what).or_default() += 1;
        }
        for (what, times) in seen {
            println!("PROBE {first:?} quiet={quiet} takes={takes}: {times} of {rounds}: {what}");
        }
    }
}

/// At a real server: rooms ann joins elsewhere while her app runs, where bob writes at once.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn look_at_rooms_just_joined() {
    use crate::matrix::verify::tests::{another_login, homeserver, new_account};
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::Mentions;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    for quiet in [0usize, 12] {
        let (ann, password) = new_account("knownann").await;
        let (bob, bobs) = new_account("knownbob").await;
        let elsewhere = another_login(&ann, &password).await;
        let bob = another_login(&bob, &bobs).await;
        let me = elsewhere.user_id().unwrap().to_owned();
        let room = async |name: String| {
            let mut create = CreateRoom::new();
            create.name = Some(name);
            create.invite = vec![me.clone()];
            bob.create_room(create).await.expect("a room")
        };
        for n in 0..quiet {
            let there = room(format!("Quiet {n}")).await;
            elsewhere.join_room_by_id(there.room_id()).await.unwrap();
        }
        let root =
            std::env::temp_dir().join(format!("mr-known-real-{quiet}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (handle, mut events) = spawn_with(
            worker_paths(&root, "known"),
            WorkerOptions::app(SecretStoreMode::File, false),
        );
        let mut last: Option<String> = None;
        for n in 0..12 {
            // The first room is joined while the app logs in.
            let there = room(format!("New {n}")).await;
            let id = there.room_id().to_owned();
            let body = format!("hello {n}");
            if n == 0 {
                handle.send(MatrixCmd::LoginPassword {
                    homeserver: homeserver(),
                    username: ann.clone(),
                    password: password.clone().into(),
                });
            }
            let mut content = RoomMessageEventContent::text_plain(body.as_str());
            content.mentions = Some(Mentions::with_user_ids([me.clone()]));
            elsewhere.join_room_by_id(&id).await.unwrap();
            there.send(content).await.unwrap();
            let mut told = Vec::new();
            let began = tokio::time::Instant::now();
            let wait = if n == 0 { 12 } else { 5 };
            while began.elapsed() < Duration::from_secs(wait) {
                let next = tokio::time::timeout(Duration::from_millis(100), events.recv()).await;
                match next {
                    Ok(Some(MatrixEvent::Notice(notice))) if notice.body == body => {
                        told.push("notice")
                    }
                    Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == body => {
                        told.push("late")
                    }
                    Ok(Some(MatrixEvent::Rooms(rooms))) => {
                        last = rooms
                            .iter()
                            .find(|room| room.id == id.as_str())
                            .map(|room| {
                                format!(
                                    "{} {} {} server {}",
                                    room.notifications,
                                    room.mentions,
                                    room.unread,
                                    room.server_notifications
                                )
                            });
                    }
                    Ok(None) => panic!("the worker stopped"),
                    _ => {}
                }
            }
            println!("REAL quiet={quiet} {n}: told {told:?}, (count mentions unread) {last:?}");
        }
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }
}
