use std::time::Duration;

use futures::StreamExt;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;
use matrix_sdk_ui::room_list_service::filters::new_filter_non_left;
use matrix_sdk_ui::sync_service::SyncService;

use super::{ROOM_PAGE, ROOMS_SETTLE, RoomsDue, room_list_entries, summarize};
use crate::matrix::tests::TURNS;
use crate::matrix::{Previews, RoomCategory, left, names, notify, safety};
use crate::rt;

/// A sync brings several changes of the room list at once: they are summarized once
/// together, [`ROOMS_SETTLE`] after the first, which later ones do not put off. The
/// first rooms after a start are listed at once.
#[test]
fn changes_of_the_room_list_close_together_are_summarized_once() {
    let ms = std::time::Duration::from_millis;
    let start = crate::time::Instant::now();
    let mut due = RoomsDue::default();
    // Before the first rooms, a change waits as any does; its summary, of no rooms
    // yet, is not the first list.
    due.soon(start);
    assert_eq!(due.at, Some(start + ROOMS_SETTLE));
    due.made();
    assert_eq!(due.at, None);
    due.soon(start + ms(40));
    // The first rooms: at once, also with a change waiting, and nothing waits after it.
    assert!(due.rooms_came(start + ms(45)));
    due.made();
    assert_eq!(due.at, None);
    // Then rooms, a count, someone ignored: one summary for them all.
    assert!(!due.rooms_came(start + ms(100)));
    due.soon(start + ms(110));
    assert!(!due.rooms_came(start + ms(125)));
    assert_eq!(due.at, Some(start + ms(100) + ROOMS_SETTLE));
    due.made();
    assert_eq!(due.at, None);
    // The next change waits anew.
    due.soon(start + ms(200));
    assert_eq!(due.at, Some(start + ms(200) + ROOMS_SETTLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_to_a_space_is_listed_with_the_rooms_and_a_space_we_are_in_is_not() {
    use crate::matrix::spaces::fake;
    let server = fake::Server::start(serde_json::json!({
        "join": {
            "!work:localhost": fake::joined(true, vec![]),
            "!rats:localhost": fake::joined(false, vec![]),
        },
        "invite": { "!club:localhost": fake::invited(true) },
        "knock": { "!guild:localhost": fake::knocked(true) },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    // All but one are spaces, as far as the store knows, whatever our membership.
    let spaces = rooms.iter().filter(|room| room.is_space()).count();
    assert_eq!((rooms.len(), spaces), (4, 3));
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let settings = client.notification_settings().await;
    let mut listed: Vec<(String, RoomCategory)> = summarize(
        &rooms,
        &Previews::default(),
        &names::Names::default(),
        &ignored,
        &left::LeftRooms::default(),
        &settings,
        &notify::OwnMembers::default(),
    )
    .await
    .into_iter()
    .map(|room| (room.id, room.category))
    .collect();
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        listed,
        [
            ("!club:localhost".to_owned(), RoomCategory::Invite),
            ("!guild:localhost".to_owned(), RoomCategory::Knock),
            ("!rats:localhost".to_owned(), RoomCategory::Room),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn summarize_leaves_unnamed_room_cached_display_name_unset() {
    use matrix_sdk::ruma::room_id;

    use crate::matrix::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            if request.method == "POST"
                && request.path == "/_matrix/client/v3/rooms/!fresh:localhost/join"
            {
                Some(fake::Reply::Json(
                    r#"{"room_id":"!fresh:localhost"}"#.to_owned(),
                ))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let fresh = client
        .join_room_by_id(room_id!("!fresh:localhost"))
        .await
        .unwrap();
    assert!(fresh.cached_display_name().is_none());

    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let settings = client.notification_settings().await;
    let summaries = summarize(
        &rooms,
        &Previews::default(),
        &names::Names::default(),
        &ignored,
        &left::LeftRooms::default(),
        &settings,
        &notify::OwnMembers::default(),
    )
    .await;
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, "!fresh:localhost");
    assert_eq!(summaries[0].name, "Empty Room");
    assert!(
        fresh.cached_display_name().is_none(),
        "summarize must not populate cached_display_name with Empty"
    );
}

#[tokio::test]
async fn the_room_list_is_taken_in_with_the_session_loop_s_own_waker_only() {
    // In a task of its own, as the session loop runs: the waker `block_on` polls with
    // can, in an optimised build, carry another copy of its vtable than its clones, and
    // then does not `will_wake` them although it is the same waker.
    let chained = tokio::spawn(async {
        // Keeps the wakers it waits with as the SDK's room list does (`async_cell`).
        let mut stream = crate::wakers::testing::Chains::default();
        for round in 0..50 {
            // A turn of the session loop for something else: the room list has nothing.
            tokio::select! {
                biased;
                Some(_) = stream.next() => panic!("nothing was ready"),
                () = std::future::ready(()) => {}
            }
            // Then two batches at once: one waited for, the other taken in with it, as
            // the session loop does.
            stream.give(&[round, round + 1000]);
            assert!(stream.next().await.is_some());
            while let Some(Some(_)) = crate::wakers::next_now(std::pin::Pin::new(&mut stream)).await
            {
            }
            assert!(stream.is_empty());
        }
        stream.chained()
    })
    .await
    .expect("the loop ran to its end");
    assert_eq!(
        chained, 0,
        "the room list was polled with a waker that is not the loop's"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_room_list_keeps_no_waker_for_turns_of_the_loop_it_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = left::testing::Server {
        joined: vec!["!a:localhost"],
        ..Default::default()
    }
    .client()
    .await;
    let sync = SyncService::builder(client.clone()).build().await.unwrap();
    let room_list = sync.room_list_service().all_rooms().await.unwrap();

    // As the SDK hands it out, its controller kept: its page size (eyeball's
    // `Subscriber`, polled on every poll of the list) keeps a waker more on every turn.
    let (bare, controller) = room_list.entries_with_dynamic_adapters(ROOM_PAGE);
    controller.set_filter(Box::new(new_filter_non_left()));
    let mut bare = Box::pin(bare);
    let kept = kept_over_turns(&mut bare, TURNS);
    assert!(kept >= TURNS - 5, "the room list kept {kept} wakers");

    // As the session loop has it.
    let mut entries = room_list_entries(&room_list);
    assert_eq!(kept_over_turns(&mut entries, TURNS), 0);
    let settled = entries.kept();
    assert_eq!(kept_over_turns(&mut entries, TURNS), 0);
    // A stray wake would let the list be polled once more (and keep one more).
    assert!(
        entries.kept() <= settled + 2,
        "the room list kept {} wakers, {settled} after its first turns",
        entries.kept()
    );
    assert!(
        settled < TURNS / 2,
        "the room list kept {settled} wakers over its first turns"
    );
    drop(controller);
}

/// Nor for the batches it brings: each wakes it, and each poll of the list polls its
/// page size, which kept a waker each time while its controller was there (it never
/// changes), for the whole session.
#[tokio::test(flavor = "multi_thread")]
async fn the_room_list_keeps_no_waker_for_the_batches_it_brings() {
    const BATCHES: usize = 20;

    let client = left::testing::Server {
        joined: vec!["!a:localhost"],
        ..Default::default()
    }
    .client()
    .await;
    let sync = SyncService::builder(client.clone()).build().await.unwrap();
    let room_list = sync.room_list_service().all_rooms().await.unwrap();
    let mut entries = room_list_entries(&room_list);
    // As the session loop takes them in: one waited for, then what is ready with it.
    async fn batch<S: futures::Stream + Unpin>(entries: &mut S) {
        let first = rt::timeout(Duration::from_secs(10), entries.next()).await;
        assert!(matches!(first, Ok(Some(_))), "a batch came");
        while let Some(Some(_)) = crate::wakers::next_now(std::pin::Pin::new(&mut *entries)).await {
        }
    }
    // The rooms as they are.
    batch(&mut entries).await;
    let settled = entries.kept();
    for n in 0..BATCHES {
        let room = format!("!r{n}:localhost");
        let room = matrix_sdk::ruma::RoomId::parse(room.as_str()).unwrap();
        client.join_room_by_id(&room).await.unwrap();
        batch(&mut entries).await;
    }
    assert!(
        entries.kept() <= settled + 2,
        "the room list kept {} wakers after {BATCHES} batches, {settled} after its first",
        entries.kept()
    );
}
