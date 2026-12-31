use matrix_sdk::Client;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;

use super::{PreviewDone, PreviewStamp, Previews, latest_message};
use crate::matrix::room_list::summarize;
use crate::matrix::{left, names, notify, safety};

#[tokio::test]
async fn no_latest_message_is_followed_for_a_room_left_here() {
    use matrix_sdk::ruma::room_id;

    let (kept, gone) = (room_id!("!kept:localhost"), room_id!("!gone:localhost"));
    let client = left::testing::Server {
        joined: vec![kept.as_str(), gone.as_str()],
        ..left::testing::Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = left::LeftRooms::default();
    left.mark(gone);
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };
    previews.listen(&client, &rooms, &left);
    assert!(previews.listening.contains(kept));
    assert!(!previews.listening.contains(gone));
}

/// Waits until the SDK has worked out `room`'s latest message. A sync only asks for
/// it: the SDK's own task reads the event cache and stores the message in the room's
/// info a moment later. A preview hydrated before then has no message to show, and
/// its stamp is out of date as soon as the SDK has one (`Previews::took` drops it).
async fn until_latest_message_known(room: &matrix_sdk::Room) {
    let mut info = room.subscribe_info();
    let known = async {
        while room.latest_event_timestamp().is_none() {
            info.next().await.expect("the room's info is gone");
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), known)
        .await
        .expect("the SDK never worked out the room's latest message");
}

#[tokio::test(flavor = "multi_thread")]
async fn first_summarize_comes_before_any_preview_read_then_background_pass_fills_lines() {
    use crate::matrix::spaces::fake;
    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = serde_json::json!([{
        "type": "m.room.message",
        "event_id": "$m1",
        "sender": "@bob:localhost",
        "origin_server_ts": 1_700_000_000_000u64,
        "content": { "msgtype": "m.text", "body": "hello from sync" },
    }]);
    let server = fake::Server::start(serde_json::json!({
        "join": { "!chat:localhost": chat },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    assert_eq!(rooms.len(), 1);
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let settings = client.notification_settings().await;
    let own_members = notify::OwnMembers::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // First summary emits immediately from in-memory metadata without awaiting any
    // preview store read, even when previews are already enabled.
    let first = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].id, "!chat:localhost");
    assert_eq!(first[0].preview, None);
    assert!(previews.lines.is_empty());
    assert!(previews.hydrating.is_empty());

    // Background hydration computes the preview off the loop and updates the cache,
    // once the SDK knows the latest message (the session loop hydrates again when
    // the room list tells it so).
    until_latest_message_known(&rooms[0]).await;
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert_eq!(previews.hydrating.len(), 1);
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    assert!(previews.in_flight.is_empty());

    let second = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(second[0].preview.as_deref(), Some("bob: hello from sync"));
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_keeps_previous_line_while_new_stamp_hydrates() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;

    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = serde_json::json!([{
        "type": "m.room.message",
        "event_id": "$m2",
        "sender": "@bob:localhost",
        "origin_server_ts": 1_700_000_002_000u64,
        "content": { "msgtype": "m.text", "body": "newest message" },
    }]);
    let server = fake::Server::start(serde_json::json!({
        "join": { "!chat:localhost": chat },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let settings = client.notification_settings().await;
    let own_members = notify::OwnMembers::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };
    // Seed an older stamp and line (as from the previous message before the new one).
    let old_stamp = PreviewStamp {
        latest: Some(MilliSecondsSinceUnixEpoch(1_000u32.into())),
        ..PreviewStamp::of(&rooms[0])
    };
    until_latest_message_known(&rooms[0]).await;
    assert_ne!(PreviewStamp::of(&rooms[0]), old_stamp);
    previews.lines.insert(
        "!chat:localhost".into(),
        (old_stamp, Some("alice: earlier".into())),
    );

    // Before the background pass finishes, the room keeps showing its previous line
    // rather than blinking blank.
    let before = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(before[0].preview.as_deref(), Some("alice: earlier"));

    // Hydrating the new stamp replaces it with the new message's line.
    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    let after = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(after[0].preview.as_deref(), Some("bob: newest message"));
}

/// Has the SDK take `latest` for the latest message of `room`.
async fn has_latest(
    room: &matrix_sdk::Room,
    latest: &matrix_sdk::deserialized_responses::TimelineEvent,
) {
    use matrix_sdk::latest_events::LatestEventValue;
    use matrix_sdk_base::RoomInfoNotableUpdateReasons;

    let latest = LatestEventValue::Remote(latest.clone());
    room.update_room_info(|mut info| {
        info.set_latest_event(latest);
        (info, RoomInfoNotableUpdateReasons::NONE)
    })
    .await;
}

/// It is known from now on whether `room` is encrypted.
async fn encryption_is_known(room: &matrix_sdk::Room) {
    use matrix_sdk_base::RoomInfoNotableUpdateReasons;

    room.update_room_info(|mut info| {
        info.mark_encryption_state_synced();
        (info, RoomInfoNotableUpdateReasons::NONE)
    })
    .await;
}

/// The room list's line of `room` when the SDK takes `latest` for its latest message.
async fn line_of(
    room: &matrix_sdk::Room,
    latest: &matrix_sdk::deserialized_responses::TimelineEvent,
) -> Option<String> {
    has_latest(room, latest).await;
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    latest_message(&RoomListItem::from(room.clone()), false, &ignored).await
}

/// The rooms of [`sealed_and_open`].
fn sealed_and_open_rooms() -> serde_json::Value {
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let encryption = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
    let encryption = fake::state("m.room.encryption", "", encryption);
    json!({ "join": {
        "!sealed:localhost": fake::joined(false, vec![encryption]),
        "!open:localhost": fake::joined(false, vec![]),
    } })
}

/// An encrypted room and one that is not, which is not known yet (`!sealed:localhost`,
/// `!open:localhost`).
async fn sealed_and_open() -> (crate::matrix::spaces::fake::Server, Client) {
    use crate::matrix::spaces::fake;

    let server = fake::Server::start(sealed_and_open_rooms()).await;
    let client = fake::client(&server).await;
    (server, client)
}

/// What the room list shows of a message that was edited is what the timeline shows,
/// whichever edit the SDK took for the latest message.
#[tokio::test]
async fn a_line_shows_only_the_edits_that_count() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, message, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let is = |says: &str| Some(format!("ann: {says}"));
    let sent = message("$1", text("as sent"));
    let edited = event(&edit("$2", "$1", 2_000, text("as edited")), Encrypted);
    let in_the_clear = event(&edit("$3", "$1", 3_000, text("in the clear")), InTheClear);

    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    let kept = [event(&sent, Encrypted), in_the_clear.clone()];
    keep(&sealed, &kept).await;
    assert_eq!(line_of(&sealed, &kept[0]).await, is("as sent"));
    assert_eq!(line_of(&sealed, &in_the_clear).await, is("as sent"));
    // An older one that counts is not hidden by it.
    keep(&sealed, std::slice::from_ref(&edited)).await;
    assert_eq!(line_of(&sealed, &in_the_clear).await, is("as edited"));
    assert_eq!(line_of(&sealed, &edited).await, is("as edited"));

    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    keep(&open, &[event(&sent, InTheClear), in_the_clear.clone()]).await;
    assert_eq!(line_of(&open, &in_the_clear).await, is("in the clear"));
}

/// Where the message is not to be found, how the edit came is all there is to go by.
#[tokio::test]
async fn a_line_shows_an_edit_of_a_message_not_found_if_it_came_as_the_room_has_them() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let is = |says: &str| Some(format!("ann: {says}"));
    let edited = event(&edit("$2", "$1", 2_000, text("as edited")), Encrypted);
    let in_the_clear = event(&edit("$3", "$1", 3_000, text("in the clear")), InTheClear);

    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    assert_eq!(line_of(&sealed, &edited).await, is("as edited"));
    assert_eq!(line_of(&sealed, &in_the_clear).await, None);
    // Whether this room is encrypted is not known yet, then it is known not to be.
    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    assert_eq!(line_of(&open, &in_the_clear).await, None);
    encryption_is_known(&open).await;
    assert_eq!(line_of(&open, &in_the_clear).await, is("in the clear"));
}

/// While it is not known whether a room is encrypted, a line can hang on it: it is worked
/// out again once that is known, and not before.
#[tokio::test]
async fn a_line_is_worked_out_again_once_it_is_known_whether_the_room_is_encrypted() {
    use crate::matrix::search::testing::Came::InTheClear;
    use crate::matrix::search::testing::{edit, event, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    // (Its message is not to be found.)
    let in_the_clear = event(&edit("$2", "$1", 2_000, text("in the clear")), InTheClear);
    has_latest(&open, &in_the_clear).await;
    let rooms: Vector<RoomListItem> = [RoomListItem::from(open.clone())].into_iter().collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    let _ = previews.took(done, &rooms, &left);
    assert_eq!(previews.cached(&rooms[0]), None);
    // The room list tells of the room for many reasons.
    for _ in 0..3 {
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert!(previews.hydrating.is_empty(), "nothing has changed");
    }

    encryption_is_known(&open).await;
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert_eq!(previews.hydrating.len(), 1, "it is known now");
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    assert_eq!(
        previews.cached(&rooms[0]).as_deref(),
        Some("ann: in the clear")
    );
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(previews.hydrating.is_empty(), "nothing has changed");
}

/// A message that cannot be decrypted was encrypted, whatever is known of its room.
#[tokio::test]
async fn a_line_shows_no_edit_in_the_clear_of_a_message_that_cannot_be_decrypted() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, locked, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let is = |says: &str| Some(format!("ann: {says}"));
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    let mut by_bob = edit("$3", "$1", 2_000, text("as edited by bob"));
    by_bob["sender"] = "@bob:localhost".into();
    let in_the_clear = event(&edit("$4", "$1", 3_000, text("in the clear")), InTheClear);

    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    encryption_is_known(&open).await;
    for id in ["!open:localhost", "!sealed:localhost"] {
        let room = client.get_room(id.try_into().unwrap()).unwrap();
        keep(&room, &[locked("$1"), in_the_clear.clone()]).await;
        let lines = [
            line_of(&room, &in_the_clear).await,
            line_of(&room, &event(&by_bob, Encrypted)).await,
            line_of(&room, &event(&edited, Encrypted)).await,
        ];
        let wanted = [
            is("encrypted message"),
            is("encrypted message"),
            is("as edited"),
        ];
        assert_eq!(lines, wanted, "{id}");
    }
}

/// An edit that counts is shown also where the cache has only the message it is of.
#[tokio::test]
async fn a_line_shows_an_edit_that_counts_though_the_cache_does_not_have_it() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, message, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    keep(
        &sealed,
        &[event(&message("$1", text("as sent")), Encrypted)],
    )
    .await;
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    for (came, says) in [(Encrypted, "ann: as edited"), (InTheClear, "ann: as sent")] {
        let line = line_of(&sealed, &event(&edited, came)).await;
        assert_eq!(line.as_deref(), Some(says));
    }
}

/// Who wrote it and what it says are of one event, also when the next one comes while
/// the line is worked out (that one gets a line of its own).
#[test]
fn a_line_is_made_of_one_event_though_the_next_one_comes_meanwhile() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, message, text};
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;

    let folder = std::env::temp_dir().join(format!(
        "matrix-rat-line-of-one-event-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    // The databases are read in the runtime's blocking threads. There is one: while the
    // test has it, whatever asks a database waits.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let lines = runtime.block_on(async {
        let server = fake::Server::start(sealed_and_open_rooms()).await;
        let client = fake::client_with_databases(&server, &folder).await;
        let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
        let sent = event(&message("$1", text("as sent")), Encrypted);
        let in_the_clear = event(&edit("$2", "$1", 2_000, text("in the clear")), InTheClear);
        let mut hello = message("$3", text("hello"));
        hello["sender"] = "@bob:localhost".into();
        let hello = event(&hello, Encrypted);
        keep(&sealed, &[sent, in_the_clear.clone(), hello.clone()]).await;

        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let item = RoomListItem::from(sealed.clone());
        let mut lines = Vec::new();
        for (latest, next) in [(&in_the_clear, &hello), (&hello, &in_the_clear)] {
            has_latest(&sealed, latest).await;
            let (go_on, wait) = std::sync::mpsc::channel::<()>();
            let held = tokio::task::spawn_blocking(move || wait.recv());
            let mut line = Box::pin(latest_message(&item, false, &ignored));
            assert!(
                futures::poll!(line.as_mut()).is_pending(),
                "it asks no database: this test shows nothing"
            );
            has_latest(&sealed, next).await;
            drop(go_on);
            let _ = held.await;
            lines.push(line.await.unwrap());
        }
        lines
    });
    drop(runtime);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(lines, ["ann: as sent", "bob: hello"]);
}

/// The session loop hydrates a room's line as soon as the room list has the room,
/// which can be before the SDK has worked out the room's latest message. That line
/// is empty, and it is filled in once the SDK has the message: the stamp it was kept
/// for has moved on (the room list tells the session loop, which hydrates again).
#[tokio::test(flavor = "multi_thread")]
async fn a_line_hydrated_before_the_sdk_knew_the_latest_message_is_filled_in_once_it_does() {
    use crate::matrix::spaces::fake;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // The first sync brings the room without a message; every later one brings one.
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!chat:localhost": fake::joined(false, vec![]) } }),
        Box::new(move |request| {
            if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                return None;
            }
            let message = serde_json::json!({
                "type": "m.room.message",
                "event_id": "$later",
                "sender": "@bob:localhost",
                "origin_server_ts": 1_700_000_005_000u64,
                "content": { "msgtype": "m.text", "body": "hello later" },
            });
            Some(fake::Reply::Json(
                serde_json::json!({
                    "next_batch": "s2",
                    "rooms": { "join": { "!chat:localhost": {
                        "timeline": { "events": [message], "limited": false },
                    } } },
                })
                .to_string(),
            ))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // No message yet: no line, kept for the room's stamp, and not asked for again
    // while the stamp stays.
    let stamp = PreviewStamp::of(&rooms[0]);
    assert_eq!(stamp.latest, None);
    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    assert!(!previews.took(done, &rooms, &left));
    assert_eq!(previews.lines.get("!chat:localhost"), Some(&(stamp, None)));
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(previews.hydrating.is_empty());

    // The message comes, the SDK works it out, and the next pass fills the line in.
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    until_latest_message_known(&rooms[0]).await;
    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    assert_eq!(
        previews.cached(&rooms[0]).as_deref(),
        Some("bob: hello later")
    );
}

/// A4-3: A panicking preview hydration task for `!a:example` caches `(stamp, None)`
/// rather than leaving the room uncached and immediately respawning forever.
#[tokio::test(flavor = "multi_thread")]
async fn panicked_preview_hydration_caches_none_and_does_not_respawn() {
    use crate::matrix::spaces::fake;

    let chat = fake::joined(false, vec![]);
    let server = fake::Server::start(serde_json::json!({
        "join": { "!a:example": chat },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    assert_eq!(rooms.len(), 1);
    let stamp = PreviewStamp::of(&rooms[0]);
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // 1. Panic inside `spawn_hydration` is caught and records `(stamp, None)`.
    previews.spawn_hydration("!a:example".to_owned(), stamp, async {
        panic!("synthetic preview panic");
    });
    assert_eq!(previews.hydrating.len(), 1);
    let done = previews.finished().await;
    assert!(done.is_some());
    let _ = previews.took(done, &rooms, &left);
    assert_eq!(previews.lines.get("!a:example"), Some(&(stamp, None)));
    assert!(previews.in_flight.is_empty());

    // Subsequent `hydrate` sees `(stamp, None)` cached and does NOT respawn `!a:example`.
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(
        previews.hydrating.is_empty(),
        "panicked preview room must not respawn for the same stamp"
    );

    // 2. Belt-and-suspenders: even an uncaught panic directly in `hydrating` records
    // `(stamp, None)` instead of respawning forever.
    previews.lines.clear();
    previews.in_flight.insert("!a:example".to_owned(), stamp);
    previews.hydrating.spawn(async {
        panic!("uncaught raw hydration panic");
    });
    let done = previews.finished().await;
    assert!(done.is_none());
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(
        previews.hydrating.is_empty(),
        "uncaught hydration panic must not respawn in a tight loop"
    );
    assert_eq!(previews.lines.get("!a:example"), Some(&(stamp, None)));
}

#[test]
fn stale_preview_stamp_and_invalidated_generation_are_dropped() {
    use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;

    let none = PreviewStamp::default();
    let at = |time: u32| PreviewStamp {
        latest: Some(MilliSecondsSinceUnixEpoch(time.into())),
        ..none
    };
    let (t1, t2) = (at(1_000), at(2_000));
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // Fresh matching stamp populates `lines` and reports a visible change.
    previews.in_flight.insert("!r:localhost".into(), t1);
    assert!(previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t1,
            generation: previews.generation,
            line: Some("bob: first".into()),
        },
        Some(t1),
    ));
    assert_eq!(
        previews.lines.get("!r:localhost"),
        Some(&(t1, Some("bob: first".into())))
    );
    assert!(previews.in_flight.is_empty());

    // A room with no preview caches `(stamp, None)` without triggering a redraw.
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!empty:localhost".into(),
            stamp: none,
            generation: previews.generation,
            line: None,
        },
        Some(none),
    ));
    assert_eq!(previews.lines.get("!empty:localhost"), Some(&(none, None)));

    // Stale stamp (`t1` finishing after room moved on to `t2`) is dropped and leaves
    // both the cached entry and the newer `in_flight` marker intact.
    previews.in_flight.insert("!r:localhost".into(), t2);
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t1,
            generation: previews.generation,
            line: Some("bob: stale".into()),
        },
        Some(t2),
    ));
    assert_eq!(
        previews.lines.get("!r:localhost"),
        Some(&(t1, Some("bob: first".into())))
    );
    assert_eq!(previews.in_flight.get("!r:localhost"), Some(&t2));

    // Replacing a visible line with `None` (e.g. latest message redacted/ignored)
    // reports a visible change so the old line is cleared.
    assert!(previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t2,
            generation: previews.generation,
            line: None,
        },
        Some(t2),
    ));
    assert_eq!(previews.lines.get("!r:localhost"), Some(&(t2, None)));

    // Room vanished or left (`current_stamp == None`): result is dropped.
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!gone:localhost".into(),
            stamp: t1,
            generation: previews.generation,
            line: Some("bob: gone".into()),
        },
        None,
    ));
    assert!(!previews.lines.contains_key("!gone:localhost"));

    // Invalidating (e.g. ignored list changed) bumps generation so an older
    // completion cannot write back into `lines`.
    let old_gen = previews.generation;
    previews.invalidate();
    assert!(previews.lines.is_empty());
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t2,
            generation: old_gen,
            line: Some("ignored: spam".into()),
        },
        Some(t2),
    ));
    assert!(!previews.lines.contains_key("!r:localhost"));

    // Turning previews off drops completions cleanly.
    let active_gen = previews.generation;
    assert!(previews.set_enabled(false));
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t2,
            generation: active_gen,
            line: Some("bob: late".into()),
        },
        Some(t2),
    ));
    assert!(!previews.lines.contains_key("!r:localhost"));
}

#[tokio::test]
async fn preview_hydration_is_bounded_prioritizes_list_order_and_skips_left_rooms() {
    use matrix_sdk::ruma::room_id;

    let gone = room_id!("!gone:localhost");
    let client = left::testing::Server {
        joined: vec![
            gone.as_str(),
            "!p0:localhost",
            "!p1:localhost",
            "!p2:localhost",
            "!p3:localhost",
            "!p4:localhost",
            "!p5:localhost",
        ],
        ..left::testing::Server::default()
    }
    .client()
    .await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = left::LeftRooms::default();
    left.mark(gone);
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert_eq!(previews.hydrating.len(), Previews::HYDRATE_AT_ONCE);
    assert!(!previews.in_flight.contains_key(gone.as_str()));
    let expected_top: Vec<String> = rooms
        .iter()
        .filter(|r| !left.gone(r))
        .take(Previews::HYDRATE_AT_ONCE)
        .map(|r| r.room_id().to_string())
        .collect();
    for id in &expected_top {
        assert!(
            previews.in_flight.contains_key(id),
            "expected top room {id} in first hydration batch"
        );
    }
}
