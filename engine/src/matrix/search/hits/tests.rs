use std::collections::HashMap;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::{EventId, room_id};
use tokio::sync::watch;

use super::{extract_thread_root, resolve_hit};
use crate::matrix::left::LeftRooms;
use crate::matrix::left::testing::{BOB, Server};
use crate::matrix::safety::IgnoredSet;
use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
use crate::matrix::search::testing::{edit, event, keep, message, text};
use crate::matrix::search::{joined_room_ids, replacement_target};
use crate::matrix::spaces::fake;

#[tokio::test]
async fn a_room_left_here_gives_no_search_hits_and_loses_its_index() {
    let (kept, gone) = (room_id!("!kept:localhost"), room_id!("!gone:localhost"));
    let client = Server {
        joined: vec![kept.as_str(), gone.as_str()],
        event: Some(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$hello:localhost",
            "room_id": gone.as_str(),
            "sender": BOB,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "hello there" }
        })),
        ..Server::default()
    }
    .client()
    .await;
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();
    let hit = async |left: &LeftRooms| {
        resolve_hit(
            &client,
            &ignored,
            left,
            &gone.to_owned(),
            <&EventId>::try_from("$hello:localhost").unwrap(),
            "hello",
            &crate::time::Zone::Local.now(),
            &mut HashMap::new(),
            &mut HashMap::new(),
        )
        .await
    };
    assert!(hit(&left).await.is_some());
    let both = joined_room_ids(&client, &left);
    assert!(both.contains(kept.as_str()) && both.contains(gone.as_str()));
    left.mark(gone);
    assert!(hit(&left).await.is_none());
    let joined = joined_room_ids(&client, &left);
    assert!(joined.contains(kept.as_str()) && !joined.contains(gone.as_str()));
}

/// A hit says what the timeline shows, found by the message or by its edit.
#[tokio::test]
async fn a_search_hit_says_what_the_edits_that_count_make_of_a_message() {
    let server = fake::Server::start(serde_json::json!({ "join": {
        "!sealed:localhost": fake::joined(false, vec![]),
        "!open:localhost": fake::joined(false, vec![]),
    } }))
    .await;
    let client = fake::client(&server).await;
    let sent = message("$1", text("words as sent"));
    let in_the_clear = edit("$2", "$1", 3_000, text("words in the clear"));
    let edited = edit("$3", "$1", 2_000, text("words as edited"));
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();
    let hit = async |room: &Room, id: &str| {
        let hit = resolve_hit(
            &client,
            &ignored,
            &left,
            &room.room_id().to_owned(),
            <&EventId>::try_from(id).unwrap(),
            "words",
            &crate::time::Zone::Local.now(),
            &mut HashMap::new(),
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        (hit.event_id, hit.snippet)
    };
    let is = |snippet: &str| ("$1".to_owned(), snippet.to_owned());

    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    let kept = [event(&sent, Encrypted), event(&in_the_clear, InTheClear)];
    keep(&sealed, &kept).await;
    for id in ["$1", "$2"] {
        assert_eq!(hit(&sealed, id).await, is("words as sent"), "{id}");
    }
    keep(&sealed, &[event(&edited, Encrypted)]).await;
    for id in ["$1", "$2", "$3"] {
        assert_eq!(hit(&sealed, id).await, is("words as edited"), "{id}");
    }

    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    let kept = [event(&sent, InTheClear), event(&in_the_clear, InTheClear)];
    keep(&open, &kept).await;
    for id in ["$1", "$2"] {
        assert_eq!(hit(&open, id).await, is("words in the clear"), "{id}");
    }
}

#[test]
fn extract_thread_root_and_replacement_target_parse_relations() {
    let make = |raw: serde_json::Value| {
        let raw_ev: matrix_sdk::ruma::serde::Raw<AnySyncTimelineEvent> =
            serde_json::from_value(raw).expect("valid raw timeline event");
        TimelineEvent::from_plaintext(raw_ev)
    };

    let plain = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$plain:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1000,
        "content": { "msgtype": "m.text", "body": "hi" }
    }));
    assert_eq!(extract_thread_root(&plain), None);
    assert_eq!(replacement_target(&plain), None);

    let reply_only = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$reply:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1001,
        "content": {
            "msgtype": "m.text",
            "body": "reply",
            "m.relates_to": { "m.in_reply_to": { "event_id": "$root:example.org" } }
        }
    }));
    assert_eq!(extract_thread_root(&reply_only), None);

    let threaded = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$thr:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1002,
        "content": {
            "msgtype": "m.text",
            "body": "in thread",
            "m.relates_to": {
                "rel_type": "m.thread",
                "event_id": "$root:example.org",
                "m.in_reply_to": { "event_id": "$root:example.org" },
                "is_falling_back": true
            }
        }
    }));
    assert_eq!(
        extract_thread_root(&threaded).as_deref(),
        Some("$root:example.org")
    );

    let edited = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$edit:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1003,
        "content": {
            "msgtype": "m.text",
            "body": "* edited",
            "m.new_content": { "msgtype": "m.text", "body": "edited" },
            "m.relates_to": {
                "rel_type": "m.replace",
                "event_id": "$thr:example.org"
            }
        }
    }));
    assert_eq!(
        replacement_target(&edited).as_ref().map(|id| id.as_str()),
        Some("$thr:example.org")
    );

    let threaded_sticker = make(serde_json::json!({
        "type": "m.sticker",
        "event_id": "$stk:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1004,
        "content": {
            "body": "wave",
            "url": "mxc://example.org/abc",
            "info": {},
            "m.relates_to": {
                "rel_type": "m.thread",
                "event_id": "$root2:example.org"
            }
        }
    }));
    assert_eq!(
        extract_thread_root(&threaded_sticker).as_deref(),
        Some("$root2:example.org")
    );
}
