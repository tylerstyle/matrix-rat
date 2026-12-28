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
