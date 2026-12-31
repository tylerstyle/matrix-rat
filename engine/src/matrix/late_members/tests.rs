//! With a stand-in for the server that sends its lists of members one after another, and
//! counts how often it is asked for one.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::{UserId, room_id, user_id};
use matrix_sdk_base::RoomInfo;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::*;
use crate::matrix::agent::{Agent, AgentCmd, AgentEvent};
use crate::matrix::calls::Calls;
use crate::matrix::direct::Door;
use crate::matrix::left::testing::BOB;
use crate::matrix::outbox;
use crate::matrix::rooms::tests::{
    fake_client_with_cache, in_memory, live_timelines_of, timeline_where,
};
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::time::Instant;

mod encrypted_later;
mod queues;
mod server;
mod worker;

const ROOM: &str = "!late:localhost";
const EVE: &str = "@eve:localhost";

fn member_event(person: &str, membership: &str) -> Value {
    let mut event = fake::state("m.room.member", person, json!({ "membership": membership }));
    event["sender"] = json!(person);
    event
}

/// A list of members as a server answers it.
fn list(people: &[(&str, &str)]) -> String {
    let chunk: Vec<Value> = people
        .iter()
        .map(|(person, membership)| {
            let mut event = member_event(person, membership);
            event["room_id"] = json!(ROOM);
            event
        })
        .collect();
    json!({ "chunk": chunk }).to_string()
}

/// What bob sent to the room under this `id`: that he calls, or a text.
fn from_bob(id: &str) -> Value {
    let (kind, content) = match id {
        "$ring" => (
            "m.rtc.notification",
            json!({ "sender_ts": 5, "lifetime": 30_000, "notification_type": "ring" }),
        ),
        _ => (
            "m.room.message",
            json!({ "msgtype": "m.text", "body": "ready?" }),
        ),
    };
    json!({
        "type": kind, "event_id": id, "room_id": ROOM, "sender": BOB,
        "origin_server_ts": 5, "content": content,
    })
}

/// How many events of this kind were sent.
fn sent_as(server: &fake::Server, kind: &str) -> usize {
    let part = format!("/send/{kind}/");
    let asked = server.requests();
    asked
        .iter()
        .filter(|request| request.path.contains(&part))
        .count()
}

fn lists_asked_for(server: &fake::Server) -> usize {
    let asked = server.requests();
    asked
        .iter()
        .filter(|request| request.path.ends_with("/members"))
        .count()
}

/// A room of ours whose list of members is `lists(n)` the `n`th time it is asked for, fetched
/// once. The server counts `joined` people in it, and one more with every sync.
async fn stage(
    encrypted: bool,
    joined: u64,
    lists: impl Fn(usize) -> fake::Reply + Send + Sync + 'static,
) -> (fake::Server, Room, LateMembers) {
    let encryption = fake::state(
        "m.room.encryption",
        "",
        json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
    );
    let room = fake::joined(false, encrypted.then_some(encryption).into_iter().collect());
    let (asked, syncs) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            if request.path.ends_with("/members") {
                return Some(lists(asked.fetch_add(1, Ordering::SeqCst)));
            }
            if request.path.ends_with("/keys/query") {
                return Some(fake::nobody_has_a_device(request));
            }
            if request.method == "PUT" && request.path.contains("/send/") {
                let sent = json!({ "event_id": "$sent:localhost" });
                return Some(fake::Reply::Json(sent.to_string()));
            }
            if request.path.ends_with("/media/config") {
                let limit = json!({ "m.upload.size": 1_000_000 });
                return Some(fake::Reply::Json(limit.to_string()));
            }
            if request.path.ends_with("/media/v3/upload") {
                let uploaded = json!({ "content_uri": "mxc://localhost/uploaded" });
                return Some(fake::Reply::Json(uploaded.to_string()));
            }
            if let Some((_, id)) = request.path.rsplit_once("/event/") {
                return Some(fake::Reply::Json(from_bob(id).to_string()));
            }
            if request.path.contains("/relations/") {
                return Some(fake::Reply::Json(json!({ "chunk": [] }).to_string()));
            }
            if !request.path.ends_with("/sync") {
                return None;
            }
            let n = syncs.fetch_add(1, Ordering::SeqCst);
            let mut room = match n {
                0 => room.clone(),
                _ => json!({ "timeline": { "events": [], "limited": false } }),
            };
            room["summary"] = json!({
                "m.joined_member_count": joined + n as u64,
                "m.invited_member_count": 0,
            });
            let news = json!({
                "next_batch": format!("s{n}"),
                "rooms": { "join": { ROOM: room } },
            });
            Some(fake::Reply::Json(news.to_string()))
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let room = client.get_room(room_id!("!late:localhost")).unwrap();
    about_to_send(&room).await;
    assert_eq!(lists_asked_for(&server), 1);
    (server, room, LateMembers::default())
}

/// For an owner of the send queues that has the members looked at as `late` remembers them.
fn door_with(late: &LateMembers) -> Door {
    let (devices, left) = Default::default();
    Door::new(outbox::Outbox::nobody(), late.clone(), devices, left)
}

/// What the SDK does with the members before it encrypts a message.
async fn about_to_send(room: &Room) {
    room.sync_members().await.unwrap();
}

fn raw<T>(event: &Value) -> Raw<T> {
    Raw::from_json(serde_json::value::to_raw_value(event).unwrap())
}

/// What a sync answer has of the room: these events in its timeline, those in its state.
fn answer(timeline: &[Value], state: &[Value]) -> JoinedRoomUpdate {
    let events = timeline
        .iter()
        .map(|e| TimelineEvent::from_plaintext(raw(e)));
    let state: Vec<Raw<AnySyncStateEvent>> = state.iter().map(raw).collect();
    let mut update = JoinedRoomUpdate::default();
    update.timeline.events = events.collect();
    update.state = SyncState::After(state);
    update
}

/// Has `late` work in an answer, as it does for the session.
async fn hear(late: &LateMembers, room: &Room, update: &JoinedRoomUpdate) {
    if late.heard(room, update).await {
        tokio::spawn(late.clone().look_again(room.clone()));
    }
}

/// Until the last list that came was looked at.
async fn looked_at(late: &LateMembers, room: &Room) {
    for _ in 0..500 {
        if !room.are_members_synced() || !late.known().awaited.contains_key(room.room_id()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the list was never looked at");
}

async fn membership(room: &Room, person: &str) -> Option<MembershipState> {
    let person = UserId::parse(person).unwrap();
    let member = room.get_member_no_sync(&person).await.unwrap();
    member.map(|member| member.membership().clone())
}

#[tokio::test]
async fn who_came_is_in_the_list_the_next_message_is_encrypted_for() {
    let (server, room, late) = stage(true, 1, |n| {
        fake::Reply::Json(match n {
            0 => list(&[(fake::ME, "join")]),
            _ => list(&[(fake::ME, "join"), (BOB, "join")]),
        })
    })
    .await;
    hear(&late, &room, &answer(&[member_event(BOB, "join")], &[])).await;
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Join));
    // Nobody asks before there is something to send, and then once.
    assert_eq!(lists_asked_for(&server), 1);
    for _ in 0..3 {
        about_to_send(&room).await;
        looked_at(&late, &room).await;
    }
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Join));
    assert_eq!(lists_asked_for(&server), 2);
}

#[tokio::test]
async fn who_went_is_gone_from_the_list_the_next_message_is_encrypted_for() {
    let (server, room, late) = stage(true, 2, |n| {
        fake::Reply::Json(list(&[
            (fake::ME, "join"),
            (BOB, if n == 0 { "join" } else { "leave" }),
        ]))
    })
    .await;
    hear(&late, &room, &answer(&[member_event(BOB, "leave")], &[])).await;
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Leave));
    about_to_send(&room).await;
    looked_at(&late, &room).await;
    about_to_send(&room).await;
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Leave));
    assert_eq!(lists_asked_for(&server), 2);
}

/// What somebody is told who waits for it: the room, once somebody was saved, and not before.
#[tokio::test]
async fn who_waits_is_told_at_once_of_a_room_whose_people_changed() {
    let (_server, room, late) = stage(true, 2, |_| {
        fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "join")]))
    })
    .await;
    let waits = tokio::spawn({
        let late = late.clone();
        async move { late.saved().await }
    });
    // Bob is in the store as the answer tells of him: there is nothing to save.
    hear(&late, &room, &answer(&[member_event(BOB, "join")], &[])).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waits.is_finished());
    hear(&late, &room, &answer(&[member_event(EVE, "invite")], &[])).await;
    let told = tokio::time::timeout(Duration::from_secs(10), waits).await;
    let told = told.expect("nobody was told").unwrap();
    assert_eq!(told.rooms, HashSet::from([room.room_id().to_owned()]));
    assert!(!told.others);
    // Told once.
    assert!(late.known().saved.rooms.is_empty());
}

/// So many rooms are remembered and no more, but whoever asks hears that there were others.
#[tokio::test]
async fn a_room_too_many_is_told_as_another_one() {
    let (_server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    let rooms = (0..ROOMS).map(|n| format!("!r{n}:localhost").try_into().unwrap());
    late.known().saved.rooms = rooms.collect();
    for (person, told) in [(BOB, (ROOMS, true)), (EVE, (1, false))] {
        hear(
            &late,
            &room,
            &answer(&[member_event(person, "invite")], &[]),
        )
        .await;
        let saved = tokio::time::timeout(Duration::from_secs(10), late.saved()).await;
        let saved = saved.expect("nobody was told");
        assert_eq!((saved.rooms.len(), saved.others), told);
    }
}

/// The list was asked for before bob came, a message waits for it, and it arrives after him.
/// The next message has a new one asked for: from the old one the SDK does not know that it is to
/// follow bob's devices, and would ask for them with each message.
#[tokio::test]
async fn a_message_that_waits_for_a_list_from_before_somebody_came_goes_to_them_too() {
    let way = Arc::new(Semaphore::new(0));
    let held = way.clone();
    let (server, room, late) = stage(true, 1, move |n| match n {
        0 => fake::Reply::Json(list(&[(fake::ME, "join")])),
        1 => fake::Reply::Held(held.clone(), list(&[(fake::ME, "join")])),
        _ => fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "join")])),
    })
    .await;
    room.mark_members_missing();
    let message = tokio::spawn({
        let room = room.clone();
        async move {
            about_to_send(&room).await;
            membership(&room, BOB).await
        }
    });
    while lists_asked_for(&server) < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    hear(&late, &room, &answer(&[member_event(BOB, "join")], &[])).await;
    way.add_permits(1);
    assert_eq!(message.await.unwrap(), Some(MembershipState::Join));
    assert_eq!(lists_asked_for(&server), 2);

    for _ in 0..3 {
        looked_at(&late, &room).await;
        about_to_send(&room).await;
    }
    let followed = room.client().encryption().tracked_users().await.unwrap();
    assert!(followed.contains(user_id!("@bob:localhost")));
    assert_eq!(lists_asked_for(&server), 3);
    assert!(late.known().awaited.is_empty());
}

/// The list was asked for before bob went, and arrives after it.
#[tokio::test]
async fn a_list_from_before_somebody_went_is_not_the_last() {
    let way = Arc::new(Semaphore::new(0));
    let held = way.clone();
    let with_bob = |how| list(&[(fake::ME, "join"), (BOB, how)]);
    let (server, room, late) = stage(true, 2, move |n| match n {
        0 => fake::Reply::Json(with_bob("join")),
        1 => fake::Reply::Held(held.clone(), with_bob("join")),
        _ => fake::Reply::Json(with_bob("leave")),
    })
    .await;
    room.mark_members_missing();
    let on_its_way = tokio::spawn({
        let room = room.clone();
        async move { about_to_send(&room).await }
    });
    while lists_asked_for(&server) < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    hear(&late, &room, &answer(&[member_event(BOB, "leave")], &[])).await;
    way.add_permits(1);
    on_its_way.await.unwrap();
    looked_at(&late, &room).await;
    assert!(
        !room.are_members_synced(),
        "a list with bob still in it counts as whole"
    );
    about_to_send(&room).await;
    looked_at(&late, &room).await;
    about_to_send(&room).await;
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Leave));
    assert_eq!(lists_asked_for(&server), 3);
}

#[tokio::test]
async fn a_server_that_never_agrees_with_itself_is_not_asked_for_each_message() {
    // Bob went, it says and counts, and lists him for ever.
    let (server, room, late) = stage(true, 1, |_| {
        fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "join")]))
    })
    .await;
    let news = answer(&[member_event(BOB, "leave")], &[]);
    hear(&late, &room, &news).await;
    for _ in 0..20 {
        late.compare(&room).await;
        about_to_send(&room).await;
        looked_at(&late, &room).await;
    }
    // The list of the start, one because of bob, the tries after it, and one for the counts.
    assert_eq!(lists_asked_for(&server), 3 + usize::from(TRIES));
    assert!(late.known().awaited.is_empty());
}

/// Every fetch of the list has the SDK start a new room key.
#[tokio::test]
async fn only_who_is_in_the_room_is_a_reason_to_ask_again() {
    let (server, room, late) = stage(true, 2, |_| {
        fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "join")]))
    })
    .await;
    let mut renamed = member_event(BOB, "join");
    renamed["content"]["displayname"] = json!("Bobby");
    let eve = |membership| member_event(EVE, membership);
    for news in [
        // A new name; somebody who went before the list was fetched; somebody who came and
        // went; somebody who is not let in.
        answer(&[renamed], &[]),
        answer(&[eve("leave")], &[]),
        answer(&[eve("join"), eve("leave")], &[]),
        answer(&[eve("ban")], &[]),
        answer(&[eve("knock")], &[]),
        // The room's state is newer than its timeline.
        answer(&[eve("join")], &[eve("leave")]),
        // No member event, and one that cannot be read.
        answer(
            &[fake::state("m.room.topic", "", json!({ "topic": "bob" }))],
            &[],
        ),
        answer(&[fake::state("m.room.member", EVE, json!({}))], &[]),
        // The store would file this one, and not have eve among the members.
        answer(
            &[json!({
                "type": "m.room.member",
                "state_key": EVE,
                "content": { "membership": "join" },
            })],
            &[],
        ),
    ] {
        hear(&late, &room, &news).await;
        about_to_send(&room).await;
    }
    assert_eq!(lists_asked_for(&server), 1);
    assert!(matches!(
        membership(&room, EVE).await,
        None | Some(MembershipState::Leave)
    ));
    // An invitation gives the keys too, and so does one that was accepted.
    hear(&late, &room, &answer(&[eve("invite")], &[])).await;
    assert!(!room.are_members_synced());
}

/// The members are in the store already where the server sends them among the state.
#[tokio::test]
async fn nothing_is_asked_where_the_store_has_who_came() {
    let (server, room, late) = stage(true, 2, |_| {
        fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "join")]))
    })
    .await;
    let came = member_event(BOB, "join");
    let news = answer(std::slice::from_ref(&came), std::slice::from_ref(&came));
    hear(&late, &room, &news).await;
    hear(&late, &room, &answer(&[came], &[])).await;
    about_to_send(&room).await;
    assert_eq!(lists_asked_for(&server), 1);
    assert!(late.known().awaited.is_empty());

    // As at a first start, where no room has its list yet: nothing waits for those either.
    room.mark_members_missing();
    let came = member_event(BOB, "join");
    assert!(!late.heard(&room, &answer(&[], &[came])).await);
    assert!(late.known().awaited.is_empty());
}

/// The answers are worked in after the SDK took them in, so it may have the next one already.
#[tokio::test]
async fn an_answer_worked_in_late_is_put_right_by_the_next() {
    // Bob came, and went again: the store has that he went.
    let (server, room, late) = stage(true, 1, |_| {
        fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "leave")]))
    })
    .await;
    hear(&late, &room, &answer(&[member_event(BOB, "join")], &[])).await;
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Join));
    hear(&late, &room, &answer(&[], &[member_event(BOB, "leave")])).await;
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Leave));
    for _ in 0..3 {
        about_to_send(&room).await;
        looked_at(&late, &room).await;
    }
    assert_eq!(lists_asked_for(&server), 2);
    assert!(late.known().awaited.is_empty());
}

/// The counts changed in an answer that was missed: whatever is written in the room after that has them
/// looked at first.
#[tokio::test(flavor = "multi_thread")]
async fn whatever_is_written_in_an_open_room_goes_to_who_came_unheard() {
    let (server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    let client = room.client();
    let (timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &crate::matrix::left::LeftRooms::default());
    let people = outbox::People {
        client: client.clone(),
        devices: Default::default(),
        door: door_with(&late),
    };
    let (nobody, _) = crate::matrix::matrix_event_channel();
    let keeper = outbox::Keeper::at_work(people, &[], nobody).await;
    let session = keeper.outbox().session();
    let late = late.telling(keeper.outbox(), &client);
    let mut timelines = timelines.with_late_members(late.clone());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    assert_eq!(lists_asked_for(&server), 1);
    let room_id = || ROOM.to_owned();
    for (n, command) in [
        MatrixCmd::Send {
            send: 1,
            room_id: room_id(),
            message: crate::format::parse("hello"),
            reply_to: None,
        },
        MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 2,
            room_id: room_id(),
            files: vec![in_memory("one.txt")],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        },
        MatrixCmd::VotePoll {
            room_id: room_id(),
            poll_event_id: "$poll:localhost".to_owned(),
            answers: vec!["yes".to_owned()],
        },
    ]
    .into_iter()
    .enumerate()
    {
        client.sync_once(SyncSettings::default()).await.unwrap();
        let before = session.borrow().list_no();
        late.missed_some(&client);
        while session.borrow().list_no() == before {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        timelines.handle(command).await;
        let sent = || {
            let asked = server.requests();
            let sent = |request: &&fake::Request| request.path.contains("/send/m.room.encrypted/");
            asked.iter().filter(sent).count()
        };
        for _ in 0..1000 {
            if sent() > n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sent(), n + 1, "message {n} has to go out");
        assert_eq!(lists_asked_for(&server), n + 2, "before message {n}");
    }
}

/// The end of a poll does not wait in the send queue, and the room may be off while the sync is
/// down: the list is asked for all the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_poll_asks_for_the_list_while_the_queue_is_held() {
    let (server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    let (timelines, mut events, _watches) =
        live_timelines_of(room.client(), &crate::matrix::left::LeftRooms::default());
    // (No sync ever answers in it.)
    let session = outbox::ByHand::quick();
    let (outbox, devices) = (session.outbox(), Default::default());
    let door = Door::new(outbox, late.clone(), devices, Default::default());
    let mut timelines = timelines.with_late_members(late).with_door(door);
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    about_to_send(&room).await;
    let asked_before = lists_asked_for(&server);
    room.send_queue().set_enabled(false);
    timelines
        .handle(MatrixCmd::EndPoll {
            room_id: ROOM.to_owned(),
            poll_event_id: "$poll:localhost".to_owned(),
            number: None,
        })
        .await;
    let sent = || {
        let asked = server.requests();
        let sent = |request: &fake::Request| request.path.contains("/send/m.room.encrypted/");
        asked.iter().any(sent)
    };
    for _ in 0..1000 {
        if sent() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sent(), "the end has to go out");
    assert_eq!(lists_asked_for(&server), asked_before + 1);
}

/// What declines calls and asks at this `door`, and where it answers.
async fn calls_through(room: &Room, door: Door) -> (Calls, crate::matrix::MatrixEventRx) {
    let (events, said) = crate::matrix::matrix_event_channel();
    let (_nobody, ignored) = tokio::sync::watch::channel(Default::default());
    let settings = room.client().notification_settings().await;
    let calls = Calls::new(
        room.client(),
        events,
        ignored,
        Default::default(),
        true,
        settings,
    );
    (calls.with_door(door), said)
}

/// (A pause may end right away, so it is waited for a moment.)
#[tokio::test]
async fn a_call_is_not_declined_while_nothing_may_go_out() {
    let (server, room, _late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    for paused in [false, true] {
        let fence = tokio::sync::watch::Sender::new(!paused);
        let session = outbox::ByHand::new(&fence, Duration::ZERO);
        if paused {
            session.pause();
        }
        let (mut calls, mut said) = calls_through(&room, Door::of(&session)).await;
        let (began, from) = (Instant::now(), server.requests().len());
        calls.decline_call(ROOM.to_owned(), "$ring".to_owned());
        match said.recv().await {
            Some(MatrixEvent::CallDeclineResult { result, .. }) => assert!(result.is_err()),
            other => panic!("{other:?}"),
        }
        assert!(began.elapsed() < Duration::from_secs(5));
        // The call itself is not looked up either where that is in vain.
        let looked = server.requests()[from..]
            .iter()
            .any(|request| request.path.ends_with("/event/$ring"));
        assert_eq!(looked, paused, "paused: {paused}");
    }
    assert_eq!(sent_as(&server, "m.room.encrypted"), 0);
}

/// Somebody waits at the other end while it rings: a call that is declined right after the start
/// does not wait for the room list, but has the list of members asked for.
#[tokio::test]
async fn a_call_is_declined_at_once_and_the_list_asked_for_while_the_room_list_is_not_there() {
    let (server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    // The sync never answers, and would be waited for longer than a decline may take.
    let fence = tokio::sync::watch::Sender::new(false);
    let session = outbox::ByHand::new(&fence, Duration::from_secs(60 * 60));
    let (outbox, devices) = (session.outbox(), Default::default());
    let door = Door::new(outbox, late, devices, Default::default());
    let (mut calls, mut said) = calls_through(&room, door).await;
    calls.decline_call(ROOM.to_owned(), "$ring".to_owned());
    match said.recv().await {
        Some(MatrixEvent::CallDeclineResult { result, .. }) => assert_eq!(result, Ok(())),
        other => panic!("{other:?}"),
    }
    assert_eq!(sent_as(&server, "m.room.encrypted"), 1);
    assert_eq!(lists_asked_for(&server), 2);
}

/// A reaction is not encrypted, so an agent gives one without a look at the list. (Once the SDK
/// encrypts them, it needs one, as whatever else is sent does.)
#[tokio::test]
async fn a_reaction_goes_out_in_the_clear_and_asks_for_no_list() {
    let (server, room, _) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    let (events, mut said) = crate::matrix::matrix_event_channel();
    let (_nobody, ignored) = tokio::sync::watch::channel(Default::default());
    let mut agent = Agent::new(
        room.client(),
        events,
        ignored,
        Default::default(),
        crate::picture_metadata::Metadata::Keep,
    );
    room.mark_members_missing();
    agent.handle(AgentCmd::React {
        request: 1,
        room_id: ROOM.to_owned(),
        event_id: "$said".to_owned(),
        key: "ok".to_owned(),
    });
    match said.recv().await {
        Some(MatrixEvent::Agent(AgentEvent::Reacted { result, .. })) => {
            assert_eq!(result, Ok(false));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(sent_as(&server, "m.reaction"), 1);
    assert_eq!(sent_as(&server, "m.room.encrypted"), 0);
    assert_eq!(lists_asked_for(&server), 1);
}

/// Each fetch has the SDK give everybody a new key, so one that brings nothing new is to be avoided.
#[tokio::test]
async fn while_nobody_tells_who_comes_the_list_is_given_up_once_for_each_number() {
    let only_us = |_| fake::Reply::Json(list(&[(fake::ME, "join")]));
    let (_server, room, late) = stage(true, 1, only_us).await;
    // The counts agree with the list, so with the sync there is nothing to do.
    late.see_to(&room, 1, false).await;
    assert!(room.are_members_synced());
    for (number, is_new) in [(1, true), (1, false), (3, true), (2, false), (3, false)] {
        late.see_to(&room, number, true).await;
        assert_eq!(!room.are_members_synced(), is_new, "{number}");
        about_to_send(&room).await;
    }
    // The next one asks while the first is still at it.
    late.hold_next(Duration::from_millis(50));
    let mut first = std::pin::pin!(late.see_to(&room, 4, true));
    assert!(crate::wakers::now(first.as_mut()).await.is_none());
    late.see_to(&room, 4, true).await;
    assert!(room.are_members_synced(), "it was seen to already");
    first.await;
    assert!(!room.are_members_synced());

    let (_server, plain, late) = stage(false, 1, only_us).await;
    plain
        .update_room_info(|mut info| {
            info.mark_encryption_state_synced();
            (info, RoomInfoNotableUpdateReasons::empty())
        })
        .await;
    late.see_to(&plain, 1, true).await;
    assert!(plain.are_members_synced(), "nobody is given a key there");
}

/// The sync is down, and the list was missing before that already. The one that is fetched then
/// has bob, of whom the counts do not know yet: it is not held against them.
#[tokio::test]
async fn a_list_fetched_while_the_sync_is_down_is_not_held_against_older_counts() {
    let (server, room, mut late) = stage(true, 1, |n| {
        let people = [(fake::ME, "join"), (BOB, "join")];
        fake::Reply::Json(list(&people[..=n.min(1)]))
    })
    .await;
    // One that is never started.
    let rooms = RoomListService::new(room.client()).await.unwrap();
    late.list = Some(Arc::new(rooms));
    room.mark_members_missing();
    for _ in 0..3 {
        late.see_to(&room, 1, true).await;
        late.compare(&room).await;
        about_to_send(&room).await;
        assert_eq!(lists_asked_for(&server), 2);
    }
    assert_eq!(membership(&room, BOB).await, Some(MembershipState::Join));
}

#[tokio::test]
async fn a_room_counts_until_it_is_known_not_to_be_encrypted() {
    let only_us = |_| fake::Reply::Json(list(&[(fake::ME, "join")]));
    let (_server, room, late) = stage(false, 2, only_us).await;
    room.update_room_info(|mut info| {
        info.mark_encryption_state_synced();
        (info, RoomInfoNotableUpdateReasons::empty())
    })
    .await;
    let news = answer(&[member_event(BOB, "join")], &[]);
    hear(&late, &room, &news).await;
    late.compare(&room).await;
    assert!(room.are_members_synced(), "nobody is given a key there");

    room.update_room_info(|mut info| {
        info.mark_encryption_state_missing();
        (info, RoomInfoNotableUpdateReasons::empty())
    })
    .await;
    assert!(room.encryption_state().is_unknown());
    hear(&late, &room, &news).await;
    assert!(!room.are_members_synced());
}

#[tokio::test]
async fn counts_that_differ_from_the_list_cost_one_fetch_and_no_more() {
    // Two, says the server, and lists one for ever.
    let (server, room, late) =
        stage(true, 2, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    for _ in 0..10 {
        late.compare(&room).await;
        about_to_send(&room).await;
    }
    assert_eq!(lists_asked_for(&server), 2);
    // With the next change of its counts, once more.
    room.client()
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    assert_eq!(room.joined_members_count(), 3);
    for _ in 0..10 {
        hear(&late, &room, &answer(&[], &[])).await;
        about_to_send(&room).await;
    }
    assert_eq!(lists_asked_for(&server), 3);
}

#[tokio::test]
async fn counts_that_agree_with_the_list_ask_for_nothing() {
    let (server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    late.compare(&room).await;
    about_to_send(&room).await;
    assert_eq!(lists_asked_for(&server), 1);
}

/// A room that was opened while its list was on its way is looked at like the others.
#[tokio::test]
async fn a_room_is_compared_with_later_counts_also_if_its_list_was_missing_first() {
    let (server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    room.mark_members_missing();
    late.compare(&room).await;
    about_to_send(&room).await;
    assert_eq!(lists_asked_for(&server), 2);
    room.client()
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    hear(&late, &room, &answer(&[], &[])).await;
    assert!(!room.are_members_synced());
}

/// One came and one went, so the counts are what they were: only what was saved tells.
#[tokio::test]
async fn that_a_list_is_missing_is_saved() {
    let (_server, room, late) = stage(true, 2, |_| {
        fake::Reply::Json(list(&[(fake::ME, "join"), (BOB, "join")]))
    })
    .await;
    let saved = async |room: &Room| {
        let infos = room
            .client()
            .state_store()
            .get_room_infos(&matrix_sdk_base::store::RoomLoadSettings::default())
            .await
            .unwrap();
        infos[0].are_members_synced()
    };
    assert!(saved(&room).await);
    let news = answer(
        &[member_event(BOB, "leave"), member_event(EVE, "join")],
        &[],
    );
    hear(&late, &room, &news).await;
    assert!(!saved(&room).await);

    // Not in a tab whose stores may be another's by now.
    about_to_send(&room).await;
    assert!(saved(&room).await);
    late.fenced.store(true, Ordering::SeqCst);
    late.known().awaited.clear();
    hear(&late, &room, &news).await;
    assert!(!room.are_members_synced());
    assert!(saved(&room).await);
}

#[tokio::test]
async fn the_people_of_one_answer_are_bounded() {
    let (_server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    let many: Vec<Value> = (0..PEOPLE * 2)
        .map(|n| member_event(&format!("@p{n}:localhost"), "join"))
        .collect();
    let (people, _) = late.told(&room, &answer(&many, &[]));
    assert_eq!(people.len(), PEOPLE);
    // The latest of them.
    let last = UserId::parse(format!("@p{}:localhost", PEOPLE * 2 - 1)).unwrap();
    assert!(people.contains_key(&last));
    assert!(!people.contains_key(user_id!("@p0:localhost")));
    // A long state does not crowd out whom the timeline alone tells of.
    let (people, _) = late.told(&room, &answer(&[member_event(BOB, "join")], &many));
    assert_eq!(people.len(), PEOPLE);
    assert!(people.contains_key(user_id!("@bob:localhost")));
}

/// Whoever turns the send queues hears of it, and has the members of a room looked at once more. Of an
/// answer that was heard it hears nothing.
#[tokio::test(flavor = "multi_thread")]
async fn that_news_of_the_members_were_missed_is_told_to_the_owner_of_the_send_queues() {
    let (_server, room, late) =
        stage(true, 1, |_| fake::Reply::Json(list(&[(fake::ME, "join")]))).await;
    let client = room.client();
    let (_fence, is_up) = tokio::sync::watch::channel(false);
    let (events, _events) = crate::matrix::matrix_event_channel();
    let manner = outbox::Manner::new(Duration::from_secs(10), &[]);
    let mut keeper = outbox::Keeper::new(client.clone(), is_up, events, manner).await;
    let mut session = keeper.outbox().session();
    let people = outbox::People {
        client: client.clone(),
        devices: Default::default(),
        door: door_with(&late),
    };
    keeper.begin(client.clone(), people, || {
        futures::stream::pending::<bool>()
    });
    let within = Duration::from_secs(5);
    // It has begun.
    let begins = tokio::time::timeout(within, session.changed()).await;
    assert!(matches!(begins, Ok(Ok(()))));

    let (tells, updates) = broadcast::channel(1);
    for _ in 0..2 {
        assert!(tells.send(RoomUpdates::default()).is_ok());
    }
    let late = late.telling(keeper.outbox(), &client);
    let following = tokio::spawn(late.follow(client, updates));
    let hears = tokio::time::timeout(within, session.changed()).await;
    assert!(matches!(hears, Ok(Ok(()))));
    // (Not before the one that was left is heard, or that would be missed as well.)
    let is_heard = async {
        while !tells.is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let is_heard = tokio::time::timeout(within, is_heard).await;
    is_heard.expect("the follower has stopped");
    assert!(tells.send(RoomUpdates::default()).is_ok());
    drop(tells);
    // (It ends when all of them were heard.)
    following.await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!session.has_changed().unwrap());
    keeper.end().await;
}

/// What waits in a room that the user is not in is left out of every look at the queues. So their owner
/// hears when they are in it again, however that comes about.
#[tokio::test]
async fn the_owner_of_the_send_queues_hears_when_the_user_is_in_a_room_again() {
    let only_us = |_| fake::Reply::Json(list(&[(fake::ME, "join")]));
    let (_server, room, late) = stage(true, 1, only_us).await;
    let client = room.client();
    let session = outbox::ByHand::quick();
    let becomes = async |state: fn(&mut RoomInfo)| {
        room.update_room_info(|mut info| {
            state(&mut info);
            (info, RoomInfoNotableUpdateReasons::empty())
        })
        .await;
    };
    let told = async |count: usize| {
        let mut told = Vec::new();
        let hears = async {
            while told.len() < count {
                told.extend(session.was_told().iter().map(|input| format!("{input:?}")));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let hears = tokio::time::timeout(Duration::from_secs(5), hears).await;
        assert!(hears.is_ok(), "only {told:?}");
        told
    };

    // They left it in an earlier session, and the first answer of this one has them in there again.
    becomes(RoomInfo::mark_as_left).await;
    let late = late.telling(session.outbox(), &client);
    let (tells, updates) = broadcast::channel(1);
    let following = tokio::spawn(late.clone().follow(client.clone(), updates));
    becomes(RoomInfo::mark_as_joined).await;
    assert!(tells.send(RoomUpdates::default()).is_ok());
    assert_eq!(told(1).await, ["Changed"]);

    // An answer from before makes them look invited, and the app puts that right by itself.
    becomes(RoomInfo::mark_as_invited).await;
    let mut invited = RoomUpdates::default();
    let id = room.room_id().to_owned();
    invited.invited.insert(id, Default::default());
    assert!(tells.send(invited).is_ok());
    assert_eq!(told(1).await, ["Left"]);
    late.tell_where_the_user_is_again(&client);
    assert_eq!(session.was_told().len(), 0, "not yet");
    becomes(RoomInfo::mark_as_joined).await;
    late.tell_where_the_user_is_again(&client);
    assert_eq!(told(1).await, ["Changed"]);
    late.tell_where_the_user_is_again(&client);
    assert_eq!(session.was_told().len(), 0, "that is known");

    // Whatever was missed: all rooms are looked at once more, and those they are not in watched.
    becomes(RoomInfo::mark_as_left).await;
    for _ in 0..2 {
        assert!(tells.send(RoomUpdates::default()).is_ok());
    }
    assert_eq!(told(2).await, ["MembersUnsure", "NewsLost"]);
    becomes(RoomInfo::mark_as_joined).await;
    assert!(tells.send(RoomUpdates::default()).is_ok());
    assert_eq!(told(1).await, ["Changed"]);
    drop(tells);
    following.await.unwrap();
}
