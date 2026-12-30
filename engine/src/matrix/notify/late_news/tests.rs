use std::collections::HashSet;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCacheGenericUpdate;
use matrix_sdk::ruma::push::Action;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, RoomId, UserId};
use tokio::sync::{broadcast, mpsc, watch};

use super::{Announcer, ReadHere, late_news};
use crate::locks::lock_or_recover;
use crate::matrix::left::LeftRooms;
use crate::matrix::notify::tests::{cached, late_room, now_ms, timeline_message_json};
use crate::matrix::notify::thrown_away::Line;
use crate::matrix::safety::IgnoredSet;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::paths::Paths;
use crate::time::{SystemTime, UNIX_EPOCH};

/// Someone who announces for `client`, where `@eve:localhost` is ignored, and what is
/// said.
fn announcer(client: &Client) -> (Announcer, crate::matrix::MatrixEventRx) {
    let (events, said) = crate::matrix::matrix_event_channel();
    let eve = matrix_sdk::ruma::user_id!("@eve:localhost").to_owned();
    let (_, ignored) = watch::channel(IgnoredSet::new([eve].into()));
    let announcer = Announcer {
        client: client.clone(),
        events,
        ignored,
        left: LeftRooms::default(),
        read_here: ReadHere::default(),
        line: Line::default(),
    };
    (announcer, said)
}

/// What was said so far: the text, or that it was kept quiet.
fn told(said: &mut crate::matrix::MatrixEventRx) -> Vec<String> {
    std::iter::from_fn(|| said.try_recv().ok())
        .map(|event| match event {
            MatrixEvent::LateNotice(notice) => {
                let thread = notice.thread.map(|root| format!(", in {root}"));
                let loud = if notice.highlight { ", loud" } else { "" };
                format!("{}{loud}{}", notice.body, thread.unwrap_or_default())
            }
            MatrixEvent::SuppressedNotice { .. } => "suppressed".to_owned(),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// What came without rules is announced as any other message is: not what is old, was
/// read (on another device, or as we wrote after it), is redacted, or an edit; not what
/// an ignored person says; a thread by itself. Oldest first, and only once.
#[tokio::test]
async fn what_came_without_rules_is_announced_by_the_same_rules_as_the_rest() {
    use crate::matrix::spaces::fake::ME;
    use serde_json::json;

    let now = now_ms();
    let said = |id: &str, body: &str| timeline_message_json(id, now, body, None);
    let reply = |id: &str, body: &str, root: &str| timeline_message_json(id, now, body, Some(root));
    let mut ours = reply("$ours", "ours", "$root1");
    ours["sender"] = json!(ME);
    let mut redacted = said("$redacted", "gone");
    redacted["unsigned"] = json!({ "redacted_because": { "type": "m.room.redaction" } });
    let mut edit = said("$edit", "* two");
    edit["content"]["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$plain" });
    edit["content"]["m.new_content"] = json!({ "msgtype": "m.text", "body": "two" });
    let mut ignored = said("$ignored", "from someone ignored");
    ignored["sender"] = json!("@eve:localhost");
    let mut mention = said("$mention", "look here");
    mention["content"]["m.mentions"] = json!({ "user_ids": [ME] });
    let answer = json!({
        "timeline": { "events": [
            timeline_message_json("$old", now - 180_000, "three minutes ago", None),
            said("$read", "read elsewhere"),
            reply("$answered", "answered", "$root1"),
            ours,
            reply("$other", "in another thread", "$root2"),
            said("$plain", "one"),
            redacted,
            edit,
            ignored,
            mention,
        ] },
        "ephemeral": { "events": [{
            "type": "m.receipt",
            "content": { "$read": { "m.read": { ME: { "ts": now, "thread_id": "main" } } } },
        }] },
    });
    for muted in [false, true] {
        let (_server, client, room) = late_room(vec![answer.clone()], muted).await;
        let (announcer, mut events) = announcer(&client);
        let (cache, _drops) = crate::matrix::cache::room(&room).await.unwrap();
        let messages = cache.events().await.unwrap();
        assert_eq!(messages.len(), 10);
        // While our membership is not known nothing can be said, and nothing is lost.
        let mut seen = HashSet::new();
        announcer.look_at(&room, &messages, &mut seen).await;
        assert_eq!(told(&mut events), [""; 0]);

        room.sync_members().await.unwrap();
        announcer.look_at(&room, &messages, &mut seen).await;
        let wanted: &[&str] = if muted {
            &[]
        } else {
            &[
                "in another thread, in $root2",
                "one",
                "suppressed",
                "look here, loud",
            ]
        };
        assert_eq!(told(&mut events), wanted, "muted: {muted}");
        announcer.look_at(&room, &messages, &mut seen).await;
        assert_eq!(told(&mut events), [""; 0], "again");
    }
}

/// Whoever wrote in a room after a message has read it, with whatever kind of event.
#[test]
fn nothing_from_before_our_own_newest_message_is_late_news() {
    let event = |id: &str, sender: &str, rules: bool| {
        let mut json = timeline_message_json(id, now_ms(), "text", None);
        json["sender"] = serde_json::json!(sender);
        let mut event =
            TimelineEvent::from_plaintext(Raw::from_json_string(json.to_string()).unwrap());
        if rules {
            event.set_push_actions(vec![Action::Notify]);
        }
        event
    };
    let (me, bob) = ("@alice:localhost", "@bob:localhost");
    let own = <&UserId>::try_from(me).unwrap();
    let ids = |events: &[TimelineEvent]| -> Vec<String> {
        late_news(events, own)
            .into_iter()
            .map(|event| event.event_id().unwrap().to_string())
            .collect()
    };
    let events = [
        event("$1", bob, false),
        event("$2", me, false),
        event("$3", bob, false),
        // Announced when it came.
        event("$4", bob, true),
        event("$5", bob, false),
    ];
    assert_eq!(ids(&events), ["$3", "$5"]);
    assert_eq!(ids(&events[..2]), [""; 0]);
}

/// An answer that the SDK took in before it had the members, and whose messages it gives
/// to the room's cache only afterwards: they are announced as well, once. What came with
/// rules is left to the SDK.
#[tokio::test]
async fn a_message_still_on_its_way_when_the_members_come_is_announced_too() {
    use serde_json::json;

    let now = now_ms();
    let answer = |events: serde_json::Value| json!({ "timeline": { "events": events } });
    let answers = vec![
        answer(json!([])),
        answer(json!([timeline_message_json(
            "$1",
            now,
            "on its way",
            None
        )])),
        answer(json!([timeline_message_json(
            "$2",
            now,
            "with rules",
            None
        )])),
        answer(json!([timeline_message_json(
            "$3",
            now,
            "with rules too",
            None
        )])),
    ];
    let (_server, client, room) = late_room(answers, false).await;
    let (announcer, mut events) = announcer(&client);
    let (members_came, rooms) = mpsc::unbounded_channel();
    members_came.send(room.room_id().to_owned()).unwrap();
    let changes = crate::matrix::cache::changes(&client).unwrap();
    let work = tokio::spawn(announcer.run(rooms, changes));
    client.sync_once(SyncSettings::default()).await.unwrap();
    room.sync_members().await.unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
    assert!(
        matches!(first, Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == "on its way")
    );
    client.sync_once(SyncSettings::default()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(told(&mut events), [""; 0]);
    work.abort();
}

/// Who has the members first is told, and then the worker's own fetch ends: the room is
/// named twice, its message is announced once.
#[tokio::test]
async fn a_room_named_twice_has_its_message_announced_once() {
    use serde_json::json;

    let late = timeline_message_json("$1", now_ms(), "early", None);
    let mut ignored = timeline_message_json("$2", now_ms(), "from someone ignored", None);
    ignored["sender"] = json!("@eve:localhost");
    let answers = vec![json!({ "timeline": { "events": [late, ignored] } })];
    let (_server, client, room) = late_room(answers, false).await;
    room.sync_members().await.unwrap();
    let (announcer, mut events) = announcer(&client);
    let (members_came, rooms) = mpsc::unbounded_channel();
    let changes = crate::matrix::cache::changes(&client).unwrap();
    let work = tokio::spawn(announcer.run(rooms, changes));
    for _ in 0..2 {
        members_came.send(room.room_id().to_owned()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(told(&mut events), ["early", "suppressed"]);
    work.abort();
}

/// A message the SDK applied no rules to is one that came before our membership was known;
/// one that it cannot read never has any, and what is no message or our own is no news.
#[test]
fn only_a_message_of_somebody_else_that_can_be_read_came_without_rules() {
    use serde_json::json;

    let own = matrix_sdk::ruma::user_id!("@alice:localhost");
    let text = json!({ "msgtype": "m.text", "body": "hi" });
    let came = |sender: &str, content: &serde_json::Value, rules: bool| {
        crate::matrix::notify::came_without_rules(
            &cached("$1", sender, content.clone(), rules),
            own,
        )
    };
    assert!(came("@bob:localhost", &text, false));
    assert!(!came("@bob:localhost", &text, true));
    assert!(!came("@alice:localhost", &text, false));
    assert!(!came("@bob:localhost", &json!({ "msgtype": 1 }), false));
    let joined = json!({
        "type": "m.room.member",
        "state_key": "@bob:localhost",
        "event_id": "$2",
        "sender": "@bob:localhost",
        "origin_server_ts": 1,
        "content": { "membership": "join" },
    });
    let joined = Raw::from_json_string(joined.to_string()).unwrap();
    assert!(!crate::matrix::notify::came_without_rules(
        &TimelineEvent::from_plaintext(joined),
        own
    ));
}

/// What was read here covers what came before it, in its own thread only.
#[test]
fn what_was_read_here_covers_what_came_before_it() {
    let text = serde_json::json!({ "msgtype": "m.text", "body": "hi" });
    let events: Vec<_> = ["$1", "$2", "$3"]
        .iter()
        .map(|id| cached(id, "@bob:localhost", text.clone(), false))
        .collect();
    let room = RoomId::parse("!r:localhost").unwrap();
    let id = |id: &str| EventId::parse(id).unwrap();
    let here = ReadHere::default();
    let covers = |root: Option<&str>, of: &str| here.covers(&events, &room, root, &id(of));
    assert!(!covers(None, "$1"));
    here.read(&room, None, id("$2"));
    assert!(covers(None, "$1") && covers(None, "$2") && !covers(None, "$3"));
    assert!(!covers(Some("$1"), "$2"));
    here.read(&room, Some("$1"), id("$3"));
    assert!(covers(Some("$1"), "$2"));
    assert!(!covers(None, "$3"));
    for n in 0..2 * ReadHere::MOST {
        here.read(&room, Some(&format!("${n}")), id("$3"));
    }
    assert!(lock_or_recover(&here.0).len() <= ReadHere::MOST);
    for n in ReadHere::MOST..2 * ReadHere::MOST {
        assert!(covers(Some(&format!("${n}")), "$3"), "{n}");
    }
    assert!(!covers(None, "$1"));
}

/// So much changed at once that nobody can say in which rooms: the rooms that are waited
/// for are looked at all the same.
#[tokio::test]
async fn a_message_still_on_its_way_is_announced_when_too_much_changed_at_once() {
    use serde_json::json;

    let late = timeline_message_json("$1", now_ms(), "on its way", None);
    let answers = vec![
        json!({ "timeline": { "events": [] } }),
        json!({ "timeline": { "events": [late] } }),
    ];
    let (_server, client, room) = late_room(answers, false).await;
    let (announcer, mut events) = announcer(&client);
    let (members_came, rooms) = mpsc::unbounded_channel();
    members_came.send(room.room_id().to_owned()).unwrap();
    // Room for one change.
    let (tell, changes) = broadcast::channel(1);
    let work = tokio::spawn(announcer.run(rooms, changes));
    client.sync_once(SyncSettings::default()).await.unwrap();
    room.sync_members().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(told(&mut events), [""; 0]);
    for other in ["!a:localhost", "!b:localhost"] {
        let room_id = RoomId::parse(other).unwrap();
        tell.send(RoomEventCacheGenericUpdate { room_id }).unwrap();
    }
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
    assert!(
        matches!(first, Ok(Some(MatrixEvent::LateNotice(notice))) if notice.body == "on its way")
    );
    work.abort();
}

/// The real worker at a server that leaves our own membership out and takes its time with
/// the member list: a message that comes meanwhile is announced once the list is there,
/// and only once. What is old is not, and what comes later is announced as ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_came_before_our_membership_was_known_is_announced_afterwards() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;

    use crate::matrix::spaces::fake;
    use crate::matrix::{SecretStoreMode, WorkerOptions, spawn_with};

    const ROOM: &str = "!r:localhost";
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let members = Arc::new(tokio::sync::Semaphore::new(0));
    let more = Arc::new(AtomicBool::new(false));
    let sync = fake::syncing({
        let (members, more) = (members.clone(), more.clone());
        move |answer| match answer {
            0 => Some(json!({ ROOM: {
                "name": "Room",
                "initial": true,
                "bump_stamp": 1,
                "required_state": [
                    fake::state("m.room.create", "", json!({ "creator": fake::ME })),
                    fake::state(
                        "m.room.member",
                        crate::matrix::left::testing::BOB,
                        json!({ "membership": "join", "displayname": "Bob" }),
                    ),
                ],
                "timeline": [
                    timeline_message_json("$old", now_ms - 600_000, "ten minutes ago", None),
                ],
            } })),
            1 => Some(json!({ ROOM: {
                "bump_stamp": 2,
                "timeline": [timeline_message_json("$early", now_ms, "early", None)],
            } })),
            // Asked for what follows the early one: that was taken in, without rules.
            2 => {
                members.add_permits(1);
                more.load(Ordering::SeqCst).then(|| {
                    json!({ ROOM: {
                        "bump_stamp": 3,
                        "timeline": [timeline_message_json("$later", now_ms, "later", None)],
                    } })
                })
            }
            _ => None,
        }
    });
    let listed = |who: &str| {
        let mut event = fake::state(
            "m.room.member",
            who,
            json!({ "membership": "join", "displayname": "Bob" }),
        );
        event["room_id"] = json!(ROOM);
        event
    };
    let list = json!({ "chunk": [
        listed(crate::matrix::left::testing::BOB),
        listed(fake::ME),
    ] })
    .to_string();
    let server = fake::Server::answering(
        json!({}),
        Box::new(move |request| {
            if request.path.ends_with("/members") {
                return Some(fake::Reply::Held(members.clone(), list.clone()));
            }
            sync(request)
        }),
    )
    .await;

    let root = std::env::temp_dir().join(format!("matrix-rat-late-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "late".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn_with(paths, WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let mut said = Vec::new();
    for _ in 0..2 {
        let next = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Notice(notice) => return notice.body,
                    MatrixEvent::LateNotice(notice) => {
                        return format!("{}, late", notice.body);
                    }
                    _ => {}
                }
            }
        };
        if let Ok(body) = tokio::time::timeout(Duration::from_secs(10), next).await {
            said.push(body);
        }
        more.store(true, Ordering::SeqCst);
    }
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(said, ["early, late", "later"]);
}
