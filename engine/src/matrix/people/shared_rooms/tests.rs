use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk::sync::{RoomUpdates, State as SyncState};

use super::{
    FallbackCandidate, FallbackMode, SHARED_ROOM_CONCURRENCY, SHARED_ROOM_COOLDOWN,
    SHARED_ROOM_MAX_MEMBERS, SHARED_ROOM_MAX_SYNCS, SHARED_ROOM_STORED_TIMEOUT,
    SHARED_ROOM_SYNC_TIMEOUT, classify_fallback, collect_shared_rooms, select_fallback_candidates,
};
use crate::matrix::left::LeftRooms;
use crate::matrix::people::follow::note_members;
use crate::matrix::people::own_names::OwnRoomNames;
use crate::matrix::people::shared_checks::{MemberSyncCooldown, SharedRoomChecks};
use crate::matrix::people::tests::{in_timeline, member};
use crate::matrix::spaces::fake::{self, Reply};
use crate::time::Instant;

#[test]
fn classify_fallback_picks_sync_or_state_or_none() {
    assert_eq!(
        classify_fallback(false, 0, 0, 0),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(
        classify_fallback(false, 0, 0, 5),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(
        classify_fallback(false, 0, 10, 0),
        Some(FallbackMode::SyncMembers)
    );
    assert_eq!(
        classify_fallback(false, 0, SHARED_ROOM_MAX_MEMBERS, 0),
        Some(FallbackMode::SyncMembers)
    );
    assert_eq!(
        classify_fallback(false, 0, SHARED_ROOM_MAX_MEMBERS + 1, 0),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(
        classify_fallback(false, 0, u64::MAX, 1),
        Some(FallbackMode::SingleStateEvent)
    );
    assert_eq!(classify_fallback(true, 2, 2, 0), None);
    assert_eq!(
        classify_fallback(true, 1, 2, 0),
        Some(FallbackMode::SingleStateEvent)
    );
}

#[test]
fn select_fallback_candidates_orders_dms_and_small_rooms_skips_cooldown_and_caps() {
    let now = Instant::now();
    let cooldown = MemberSyncCooldown::default();
    cooldown.record_failure("!cool:hs".to_owned(), now - Duration::from_secs(60));
    cooldown.record_failure(
        "!expired:hs".to_owned(),
        now - SHARED_ROOM_COOLDOWN - Duration::from_secs(1),
    );

    let mut raw = vec![
        FallbackCandidate {
            room_id: "!cool:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!expired:hs".to_owned(),
            direct: false,
            members_count: 3,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!large-group:hs".to_owned(),
            direct: false,
            members_count: 400,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!dm-b:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!dm-a:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
    ];
    for i in 0..20 {
        raw.push(FallbackCandidate {
            room_id: format!("!group-{i:02}:hs"),
            direct: false,
            members_count: 10 + i as u64,
            mode: FallbackMode::SyncMembers,
        });
    }

    let (picked, left_unqueried) =
        select_fallback_candidates(raw, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    assert!(left_unqueried);
    assert_eq!(picked.len(), SHARED_ROOM_MAX_SYNCS);
    assert!(!picked.iter().any(|c| c.room_id == "!cool:hs"));
    assert!(!picked.iter().any(|c| c.room_id == "!large-group:hs"));
    assert_eq!(picked[0].room_id, "!dm-a:hs");
    assert_eq!(picked[1].room_id, "!dm-b:hs");
    assert_eq!(picked[2].room_id, "!expired:hs");

    // Fewer than cap and none in cooldown -> nothing left unqueried.
    let small: Vec<FallbackCandidate> = (0..3)
        .map(|i| FallbackCandidate {
            room_id: format!("!ok-{i}:hs"),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        })
        .collect();
    let (picked_small, incomplete_small) =
        select_fallback_candidates(small, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    assert_eq!(picked_small.len(), 3);
    assert!(!incomplete_small);

    // Fewer than cap, but one is in cooldown -> left_unqueried is true.
    let cooled = vec![
        FallbackCandidate {
            room_id: "!cool:hs".to_owned(),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!ok:hs".to_owned(),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        },
    ];
    let (picked_cooled, incomplete_cooled) =
        select_fallback_candidates(cooled, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    assert_eq!(picked_cooled.len(), 1);
    assert!(incomplete_cooled);

    // Unknown-count (0) rooms sort after known counts within their DM / non-DM tier.
    let unknown_order = vec![
        FallbackCandidate {
            room_id: "!unknown-group:hs".to_owned(),
            direct: false,
            members_count: 0,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!large-group:hs".to_owned(),
            direct: false,
            members_count: 400,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!small-group:hs".to_owned(),
            direct: false,
            members_count: 5,
            mode: FallbackMode::SyncMembers,
        },
        FallbackCandidate {
            room_id: "!unknown-dm:hs".to_owned(),
            direct: true,
            members_count: 0,
            mode: FallbackMode::SingleStateEvent,
        },
        FallbackCandidate {
            room_id: "!known-dm:hs".to_owned(),
            direct: true,
            members_count: 2,
            mode: FallbackMode::SyncMembers,
        },
    ];
    let (ordered, _) =
        select_fallback_candidates(unknown_order, &cooldown, now, SHARED_ROOM_MAX_SYNCS);
    let ordered_ids: Vec<&str> = ordered.iter().map(|c| c.room_id.as_str()).collect();
    assert_eq!(
        ordered_ids,
        [
            "!known-dm:hs",
            "!unknown-dm:hs",
            "!small-group:hs",
            "!large-group:hs",
            "!unknown-group:hs",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn collect_shared_rooms_advances_across_popups_and_uses_single_state_for_unknown_counts() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::matrix::spaces::fake;

    let bob_joined_r00 = Arc::new(AtomicBool::new(false));
    let mut joined_rooms = serde_json::Map::new();
    for i in 0..15 {
        joined_rooms.insert(format!("!r{i:02}:localhost"), fake::joined(false, vec![]));
    }
    let flag = bob_joined_r00.clone();
    let server = fake::Server::answering(
        serde_json::json!({ "join": joined_rooms }),
        Box::new(move |req| {
            if req.method != "GET" || !req.path.contains("/state/m.room.member/") {
                return None;
            }
            if req.path
                == "/_matrix/client/v3/rooms/!r14:localhost/state/m.room.member/@bob:localhost"
            {
                Some(fake::Reply::Json(
                    r#"{"membership":"join","displayname":"Bob From State"}"#.to_owned(),
                ))
            } else if req.path
                == "/_matrix/client/v3/rooms/!r00:localhost/state/m.room.member/@bob:localhost"
                && flag.load(Ordering::SeqCst)
            {
                Some(fake::Reply::Json(
                    r#"{"membership":"join","displayname":"Bob Joined R00"}"#.to_owned(),
                ))
            } else {
                Some(fake::Reply::Status(
                    404,
                    r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                ))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let names = OwnRoomNames::default();
    let bob = <&UserId>::try_from("@bob:localhost").unwrap();
    let alice = <&UserId>::try_from(fake::ME).unwrap();

    let state_requests = || {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && r.path.contains("/state/m.room.member/"))
            .count()
    };
    let members_requests = || {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && r.path.ends_with("/members"))
            .count()
    };

    // Popup 1: first 12 rooms queried via single-state event, zero /members requests.
    let p1 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert!(p1.rooms.is_empty());
    assert!(p1.incomplete);
    assert_eq!(state_requests(), SHARED_ROOM_MAX_SYNCS);
    assert_eq!(members_requests(), 0);

    // Popup 2: advances past cached rooms to query the remaining 3, finding !r14:localhost.
    let p2 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert_eq!(
        p2.rooms
            .iter()
            .map(|r| r.room_id.as_str())
            .collect::<Vec<_>>(),
        ["!r14:localhost"]
    );
    assert!(!p2.incomplete);
    assert_eq!(p2.member_name.as_deref(), Some("Bob From State"));
    assert_eq!(state_requests(), 15);
    assert_eq!(members_requests(), 0);

    // Popup 3: all 15 rooms hit SharedRoomChecks with zero additional HTTP requests.
    let p3 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    assert_eq!(
        p3.rooms
            .iter()
            .map(|r| r.room_id.as_str())
            .collect::<Vec<_>>(),
        ["!r14:localhost"]
    );
    assert!(!p3.incomplete);
    assert_eq!(state_requests(), 15);
    assert_eq!(members_requests(), 0);

    // Bob joins !r00:localhost -> sync member event invalidates only (!r00:localhost, @bob:localhost).
    bob_joined_r00.store(true, Ordering::SeqCst);
    let mut updates = RoomUpdates::default();
    updates.joined.insert(
        "!r00:localhost".try_into().unwrap(),
        matrix_sdk::sync::JoinedRoomUpdate {
            state: SyncState::After(vec![]),
            timeline: matrix_sdk::sync::Timeline {
                events: vec![in_timeline(&member(
                    bob.as_str(),
                    "$join-r00",
                    Some("Bob Joined R00"),
                ))],
                ..Default::default()
            },
            ..Default::default()
        },
    );
    note_members(&updates, Some(alice), &names, &checks, |_| {});

    // Popup 4: re-queries only !r00:localhost (1 request) and returns both shared rooms.
    let p4 = collect_shared_rooms(&client, &left, bob, None, &cooldown, &checks).await;
    let mut ids: Vec<&str> = p4.rooms.iter().map(|r| r.room_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["!r00:localhost", "!r14:localhost"]);
    assert!(!p4.incomplete);
    assert_eq!(state_requests(), 16);
    assert_eq!(members_requests(), 0);
}

/// The store can have somebody in a room that they have left. The server is asked, of as many
/// rooms at a time as for those that the store does not have them in, which go first; the
/// next look asks for the next ones. Where it does not say, the store's word stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_room_that_they_have_left_is_not_named() {
    const BOB: &str = "@bob:localhost";
    let bob = |membership: &str| serde_json::json!({ "membership": membership });
    let stored = || fake::state("m.room.member", BOB, bob("join"));
    let mut rooms = serde_json::Map::new();
    for i in 0..10 {
        rooms.insert(format!("!new{i}:localhost"), fake::joined(false, vec![]));
    }
    for name in ["left0", "left1", "silent", "still", "left2", "opened"] {
        let room = fake::joined(false, vec![stored()]);
        rooms.insert(format!("!{name}:localhost"), room);
    }
    let server = fake::Server::answering(
        serde_json::json!({ "join": rooms }),
        Box::new(move |request| {
            let (room, asked) = request.path.split_once("/state/m.room.member/")?;
            assert_eq!(asked, BOB);
            Some(match room.rsplit('/').next()? {
                "!still:localhost" => Reply::Json(bob("join").to_string()),
                "!left1:localhost" | "!left2:localhost" => Reply::Json(bob("leave").to_string()),
                "!silent:localhost" => {
                    let body = r#"{"errcode":"M_UNKNOWN","error":"broken"}"#;
                    Reply::Status(400, body.to_owned())
                }
                _ => {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    Reply::Status(404, body.to_owned())
                }
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let target = <&UserId>::try_from(BOB).unwrap();
    // The room that the details were opened from is looked up by itself.
    let opened = Some("!opened:localhost");
    for (look, asked, named) in [
        (1, 12, &["left2", "opened", "silent", "still"][..]),
        (2, 15, &["opened", "silent", "still"]),
        // (Whatever is wrong there, other people's looks do not suffer from it.)
        (3, 16, &["opened", "silent", "still"]),
    ] {
        let found = collect_shared_rooms(&client, &left, target, opened, &cooldown, &checks).await;
        let mut rooms: Vec<&str> = (found.rooms.iter())
            .map(|room| {
                room.room_id
                    .trim_matches('!')
                    .trim_end_matches(":localhost")
            })
            .collect();
        rooms.sort_unstable();
        assert_eq!(rooms, named, "look {look}");
        assert!(!found.incomplete, "look {look}");
        let requests = server.requests();
        let of_state = requests.iter().filter(|it| it.path.contains("/state/"));
        assert_eq!(of_state.count(), asked, "look {look}");
        for room in found.rooms {
            assert!(!cooldown.is_cooling_down(&room.room_id, Instant::now()));
        }
    }
}

/// Nobody asks the server in which rooms we are ourselves.
#[tokio::test(flavor = "multi_thread")]
async fn the_rooms_shared_with_oneself_are_known() {
    let ours = fake::state(
        "m.room.member",
        fake::ME,
        serde_json::json!({ "membership": "join" }),
    );
    let rooms = serde_json::json!({
        "!known:localhost": fake::joined(false, vec![ours]),
        "!not_loaded:localhost": fake::joined(false, vec![]),
        "!a_space:localhost": fake::joined(true, vec![]),
    });
    let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let me = <&UserId>::try_from(fake::ME).unwrap();
    let found = collect_shared_rooms(&client, &left, me, None, &cooldown, &checks).await;
    let mut rooms: Vec<&str> = found.rooms.iter().map(|it| it.room_id.as_str()).collect();
    rooms.sort_unstable();
    assert_eq!(rooms, ["!known:localhost", "!not_loaded:localhost"]);
    assert!(!found.incomplete);
    let requests = server.requests();
    assert!(!requests.iter().any(|it| it.path.contains("member")));
}

/// Whoever the store has in a room is shown there soon, however long the server takes to say
/// so, too. Being slow is no fault: the next look asks it again. Rooms that nobody knows
/// about are waited for longer, and come first.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_server_does_not_hold_up_what_the_store_knows_of_shared_rooms() {
    const BOB: &str = "@bob:localhost";
    let member = |membership: &str| serde_json::json!({ "membership": membership });
    let stored = || fake::state("m.room.member", BOB, member("join"));
    let all: Vec<String> = (0..6).map(|n| format!("!stored{n}:localhost")).collect();
    for unknown in [0, 4] {
        let mut rooms = serde_json::Map::new();
        for room in &all {
            rooms.insert(room.clone(), fake::joined(false, vec![stored()]));
        }
        for n in 0..unknown {
            rooms.insert(format!("!new{n}:localhost"), fake::joined(false, vec![]));
        }
        let of_stored = Arc::new(tokio::sync::Semaphore::new(0));
        let held = of_stored.clone();
        let server = fake::Server::answering(
            serde_json::json!({ "join": rooms }),
            Box::new(move |request| {
                let (room, _) = request.path.split_once("/state/m.room.member/")?;
                Some(match room.rsplit('/').next()? {
                    // They have left this one, and are in the others.
                    "!stored0:localhost" => Reply::Held(held.clone(), member("leave").to_string()),
                    room if room.starts_with("!stored") => {
                        Reply::Held(held.clone(), member("join").to_string())
                    }
                    _ => Reply::Json(member("join").to_string()),
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let cooldown = MemberSyncCooldown::default();
        let checks = SharedRoomChecks::default();
        let target = <&UserId>::try_from(BOB).unwrap();
        let asked = |room: &str| {
            let requests = server.requests();
            let of_room = |path: &str| path.contains("/state/") && path.contains(room);
            requests.iter().filter(|it| of_room(&it.path)).count()
        };
        let look = || async {
            let began = Instant::now();
            let found =
                collect_shared_rooms(&client, &left, target, None, &cooldown, &checks).await;
            let mut rooms: Vec<String> = found.rooms.into_iter().map(|room| room.room_id).collect();
            rooms.sort_unstable();
            assert!(!found.incomplete, "{unknown}");
            rooms.retain(|room| room.starts_with("!stored"));
            (rooms, began.elapsed())
        };

        let (rooms, took) = look().await;
        assert_eq!(rooms, all, "{unknown}");
        assert!(took < SHARED_ROOM_SYNC_TIMEOUT / 2, "{unknown}: {took:?}");
        assert_eq!(asked("!new"), unknown);
        // As many as are asked at a time; the others were not asked too late, for nobody.
        assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY, "{unknown}");

        // The server is quick again: the same rooms are asked about once more.
        of_stored.add_permits(100);
        let (rooms, _) = look().await;
        assert_eq!(rooms, all[1..], "{unknown}");
        assert_eq!(asked("!new"), unknown);
        assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY + all.len());
        // And now it is known.
        let (rooms, _) = look().await;
        assert_eq!(rooms, all[1..], "{unknown}");
        assert_eq!(asked("!stored"), SHARED_ROOM_CONCURRENCY + all.len());
    }
}

/// Rooms that nobody knows about may take all of the time that the others have. Those are not
/// asked about too late, and it is no failure of theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_room_that_was_not_asked_about_in_time_is_asked_about_at_the_next_look() {
    const BOB: &str = "@bob:localhost";
    let member = |membership: &str| serde_json::json!({ "membership": membership });
    let mut rooms = serde_json::Map::new();
    for n in 0..SHARED_ROOM_CONCURRENCY {
        rooms.insert(format!("!new{n}:localhost"), fake::joined(false, vec![]));
    }
    let stored = fake::state("m.room.member", BOB, member("join"));
    let room = fake::joined(false, vec![stored]);
    rooms.insert("!stored:localhost".to_owned(), room);
    let of_new = Arc::new(tokio::sync::Semaphore::new(0));
    let held = of_new.clone();
    let server = fake::Server::answering(
        serde_json::json!({ "join": rooms }),
        Box::new(move |request| {
            let (room, _) = request.path.split_once("/state/m.room.member/")?;
            Some(match room.rsplit('/').next()? {
                "!stored:localhost" => Reply::Json(member("leave").to_string()),
                _ => Reply::Held(held.clone(), member("join").to_string()),
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    let cooldown = MemberSyncCooldown::default();
    let checks = SharedRoomChecks::default();
    let target = <&UserId>::try_from(BOB).unwrap();
    let answers = async {
        tokio::time::sleep(SHARED_ROOM_STORED_TIMEOUT + Duration::from_millis(300)).await;
        of_new.add_permits(100);
    };
    let look = || collect_shared_rooms(&client, &left, target, None, &cooldown, &checks);
    let (first, ()) = tokio::join!(look(), answers);
    let second = look().await;
    for (found, named) in [(first, true), (second, false)] {
        assert!(!found.incomplete, "{named}");
        let rooms: Vec<&str> = found.rooms.iter().map(|it| it.room_id.as_str()).collect();
        assert_eq!(rooms.contains(&"!stored:localhost"), named, "{rooms:?}");
        let unknown = rooms.iter().filter(|it| it.starts_with("!new")).count();
        assert_eq!(unknown, SHARED_ROOM_CONCURRENCY);
    }
    let requests = server.requests();
    let of_stored = requests.iter().filter(|it| it.path.contains("!stored"));
    assert_eq!(of_stored.count(), 1);
}
