//! What our messages are called once the server has them: the app may know one by its number in the
//! send queue alone, for a change of it that waits.

use std::collections::BTreeSet;

use matrix_sdk::config::SyncSettings;

use super::super::tests::said;
use super::*;
use crate::matrix::left::LeftRooms;

/// More than are looked at.
const OURS: usize = 60;

/// The next messages that are found in a timeline, which has shown them before.
async fn found(events: &mut MatrixEventRx) -> Vec<(String, String)> {
    let mut shown = false;
    let next = async {
        loop {
            match events.recv().await.expect("it goes on") {
                MatrixEvent::Timeline { .. } => shown = true,
                MatrixEvent::MessagesFound(found) => {
                    assert!(shown, "the app would go on to change them by their numbers");
                    return found;
                }
                MatrixEvent::MessageWent { .. } => panic!("nothing went out"),
                _ => {}
            }
        }
    };
    let next = tokio::time::timeout(Duration::from_secs(20), next).await;
    next.expect("the timeline shows them")
}

/// Nobody hears of a message that goes out right as the worker crashes, and the app keeps its
/// changes for the next worker.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_worker_tells_of_a_message_that_went_out_before_it() {
    let mut stage = Stage::new().await;
    stage.timelines.handle(opens()).await;
    let came = (CAME.1.to_owned(), CAME.0.to_owned());
    assert_eq!(found(&mut stage.events).await, [came]);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_message_that_a_timeline_shows_is_told_of_once() {
    let ours = |n: usize| {
        let mut one = said(ROOM, &format!("$ours{n}:localhost"), fake::ME, "ours", None);
        one["unsigned"] = json!({ "transaction_id": format!("n{n}") });
        one
    };
    let mut old = fake::joined(false, vec![]);
    old["timeline"]["events"] = (0..OURS).map(ours).collect();
    let new = json!({ "timeline": { "events": [ours(OURS)], "limited": false } });
    let next = json!({ "next_batch": "s2", "rooms": { "join": { ROOM: new } } });
    let answer = move |request: &fake::Request| {
        let later = request.path.ends_with("/sync") && request.query.contains("since=");
        later.then(|| fake::Reply::Json(next.to_string()))
    };
    let rooms = json!({ "join": { ROOM: old } });
    let server = fake::Server::answering(rooms, Box::new(answer)).await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines.handle(opens()).await;
    let mut all = found(&mut events).await;
    assert!(all.len() > 1, "{all:?}");

    let settings = SyncSettings::default().token("s1");
    client.sync_once(settings).await.unwrap();
    let new = (format!("n{OURS}"), format!("$ours{OURS}:localhost"));
    while !all.contains(&new) {
        all.extend(found(&mut events).await);
    }
    let once: BTreeSet<_> = all.iter().collect();
    assert_eq!(once.len(), all.len(), "{all:?}");
}

/// The server's copy of a message does not say which number that had in the send queue, and the
/// timeline forgets it. For a moment longer the app knows no other name for the message, and the
/// user deletes it right then.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_came_back_without_its_number_is_deleted_by_that() {
    const SENT: &str = "$sent:localhost";
    let copy = said(ROOM, SENT, fake::ME, THEN, None);
    let new = json!({ "timeline": { "events": [copy], "limited": false } });
    let next = json!({ "next_batch": "s2", "rooms": { "join": { ROOM: new } } });
    let answer = move |request: &fake::Request| {
        let path = request.path.as_str();
        if path.contains("/state/m.room.encryption") {
            let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
            return Some(fake::Reply::Status(404, none.to_string()));
        }
        if path.ends_with("/sync") && request.query.contains("since=") {
            return Some(fake::Reply::Json(next.to_string()));
        }
        let is_sent = path.contains("/send/") || path.contains("/redact/");
        is_sent.then(|| fake::Reply::Json(json!({ "event_id": SENT }).to_string()))
    };
    let rooms = json!({ "join": { ROOM: fake::joined(false, vec![]) } });
    let server = fake::Server::answering(rooms, Box::new(answer)).await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines.handle(opens()).await;
    timelines.handle_in_session(says(THEN)).await;
    let went = async {
        loop {
            if let Some(MatrixEvent::MessageWent { number, .. }) = events.recv().await {
                return number;
            }
        }
    };
    let went = tokio::time::timeout(Duration::from_secs(20), went).await;
    let number = went.expect("it goes out");
    let settings = SyncSettings::default().token("s1");
    client.sync_once(settings).await.unwrap();
    let key = crate::matrix::threads::key(ROOM, None);
    let timeline = timelines.cached(&key).expect("the room is open");
    let is_there = async {
        let is_it = |item: &std::sync::Arc<matrix_sdk_ui::timeline::TimelineItem>| {
            let event = item.as_event();
            event.is_some_and(|event| event.content().as_message().is_some())
        };
        loop {
            let items = timeline.items().await;
            let copy = items.iter().find(|item| is_it(item));
            if let Some(copy) = copy.and_then(|item| item.as_event())
                && !copy.is_local_echo()
            {
                return copy.transaction_id().is_none();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let forgets = tokio::time::timeout(Duration::from_secs(20), is_there).await;
    assert!(
        forgets.expect("the copy is there"),
        "the number is forgotten"
    );

    let deleted = deletes(ItemRef::Transaction(number));
    timelines.handle_in_session(deleted).await;
    let is_deleted = async {
        let is_it = |request: &fake::Request| request.path.contains("/redact/");
        while !server.requests().iter().any(is_it) {
            while let Ok(event) = events.try_recv() {
                if let MatrixEvent::ActionFailed(why) = event {
                    panic!("{why}");
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let is_deleted = tokio::time::timeout(Duration::from_secs(20), is_deleted).await;
    is_deleted.expect("the server is to delete it");
}
