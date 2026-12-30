use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::ruma::UserId;
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use tokio::sync::watch;

use super::{Followed, Keep, follow, kept, spawn_guarded_watch, watch_room, watch_room_keeping};
use crate::agent::proto::Msg;
use crate::matrix::MatrixEvent;
use crate::matrix::agent::AgentEvent;
use crate::matrix::agent::tests::{
    SAID, next, room_answering, room_saying, said, shown, text_event,
};
use crate::matrix::convert::Repeats;
use crate::matrix::direct::Door;
use crate::matrix::safety::IgnoredSet;

/// A watched room is told when what its messages say changes, and not for every
/// change of its timeline.
#[tokio::test]
async fn a_watched_room_is_told_again_only_when_a_message_changed() {
    use matrix_sdk::ruma::OwnedUserId;

    const BOB: &str = "@bob:localhost";
    let (_server, room) = room_saying(&[("$a", BOB, "hello")]).await;
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let (ignore, ignored) = watch::channel(IgnoredSet::default());
    let watching = tokio::spawn(watch_room(
        Door::default(),
        room,
        SAID.to_owned(),
        events,
        ignored,
    ));
    loop {
        match next(&mut told).await {
            AgentEvent::Watched { messages, .. } if !messages.is_empty() => {
                assert_eq!(said(&messages), [("$a", "hello")]);
                break;
            }
            AgentEvent::Watched { .. } => {}
            other => panic!("not watched: {other:?}"),
        }
    }
    // Someone who said nothing here is ignored: no message changes.
    let nobody: OwnedUserId = "@nobody:localhost".try_into().unwrap();
    ignore.send_replace(Arc::new([nobody.clone()].into()));
    let again = tokio::time::timeout(Duration::from_millis(500), told.recv()).await;
    assert!(again.is_err(), "told again although nothing changed");
    // The one who said something is: their message is gone.
    let bob: OwnedUserId = BOB.try_into().unwrap();
    ignore.send_replace(Arc::new([nobody, bob].into()));
    match next(&mut told).await {
        AgentEvent::Watched { messages, .. } => assert!(messages.is_empty()),
        other => panic!("not watched: {other:?}"),
    }
    watching.abort();
}

/// The last change before the changes end is told before the watch ends.
#[tokio::test]
async fn a_last_change_before_the_end_is_told() {
    let last = shown(&[("$a", "hello")]).await;
    let (_ignore, mut ignored) = watch::channel(IgnoredSet::default());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let changes = futures::stream::iter([vec![VectorDiff::Reset { values: last }]]);
    let mut told = Vec::new();
    let tell = |messages| {
        told.push(messages);
        true
    };
    assert_eq!(
        follow(
            Vector::new(),
            changes,
            &own,
            &mut ignored,
            usize::MAX,
            Repeats::default(),
            tell
        )
        .await,
        Followed::Ended
    );
    let told: Vec<_> = told.iter().map(|messages| said(messages)).collect();
    assert_eq!(told, [vec![], vec![("$a", "hello")]]);
}

/// A timeline's changes keep a waker on every poll that finds nothing (eyeball's
/// `Subscriber` behind them): the turns of a watch for changes of the ignore list do
/// not reach them, and what they bring afterwards is still told.
#[tokio::test]
async fn a_watch_leaves_the_timeline_no_waker_for_turns_it_did_not_wake() {
    let last = shown(&[("$a", "hello")]).await;
    let (ignore, mut ignored) = watch::channel(IgnoredSet::default());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let (giver, changes) = crate::wakers::testing::keeper();
    let mut told = Vec::new();
    let tell = |messages| {
        told.push(messages);
        true
    };
    let turns = async {
        for turn in 1..=50 {
            ignore.send_replace(IgnoredSet::default());
            // The watch takes its turn (one task: `join!` polls both).
            tokio::task::yield_now().await;
            assert!(
                giver.kept() <= 1,
                "the changes kept {} wakers after {turn} turns",
                giver.kept()
            );
        }
        giver.give(vec![VectorDiff::Reset { values: last }]);
        giver.end();
    };
    let (followed, ()) = tokio::join!(
        follow(
            Vector::new(),
            changes,
            &own,
            &mut ignored,
            usize::MAX,
            Repeats::default(),
            tell
        ),
        turns
    );
    assert_eq!(followed, Followed::Ended);
    let told: Vec<_> = told.iter().map(|messages| said(messages)).collect();
    assert_eq!(told, [vec![], vec![("$a", "hello")]]);
}

/// A timeline is kept to twice what it was opened with, and so much as can be
/// counted at most.
#[test]
fn a_timeline_is_kept_to_twice_what_it_was_opened_with() {
    assert_eq!(kept(2000, 10), 2000);
    assert_eq!(kept(2000, 1500), 3000);
    assert_eq!(kept(2000, usize::MAX), usize::MAX);
}

/// A watched timeline that has grown beyond what a watch keeps is let go of: what
/// it held then is told, and what else came is not taken in (the new timeline
/// has it).
#[tokio::test]
async fn a_timeline_that_has_grown_beyond_what_a_watch_keeps_is_let_go_of() {
    let item = shown(&[("$a", "hello")])
        .await
        .into_iter()
        .find(|item| item.as_event().is_some())
        .expect("an event");
    let (_ignore, mut ignored) = watch::channel(IgnoredSet::default());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    // Ten thousand changes are there at once, each an item more.
    let taken = std::cell::Cell::new(0usize);
    let changes = futures::stream::iter((0..10_000).map(|_| {
        vec![VectorDiff::PushBack {
            value: item.clone(),
        }]
    }))
    .inspect(|_| taken.set(taken.get() + 1));
    let mut told = Vec::new();
    let tell = |messages| {
        told.push(messages);
        true
    };
    let followed = follow(
        Vector::new(),
        changes,
        &own,
        &mut ignored,
        50,
        Repeats::default(),
        tell,
    )
    .await;
    assert_eq!(followed, Followed::Grown);
    assert_eq!(taken.get(), 51, "taken in beyond what is kept");
    let told: Vec<_> = told.iter().map(|messages| said(messages)).collect();
    assert_eq!(told, [vec![], vec![("$a", "hello")]]);
}

/// A watched room whose timeline grew beyond what the watch keeps is followed in a
/// new timeline, and what comes after that is told as before.
#[tokio::test]
async fn a_watched_room_whose_timeline_grew_is_followed_in_a_new_one() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::config::SyncSettings;

    use crate::matrix::spaces::fake::{Answer, Reply, Request};

    const BOB: &str = "@bob:localhost";
    // Each sync after the first brings twenty more messages of Bob's.
    let syncs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&syncs);
    let answer: Answer = Box::new(move |request: &Request| {
        if !request.path.ends_with("/sync") || !request.query.contains("since=") {
            return None;
        }
        let at = counted.fetch_add(1, Ordering::SeqCst) as u64;
        let events: Vec<_> = (0..20u64)
            .map(|n| text_event(&format!("$m{at}-{n}"), BOB, "more", 100 + at * 20 + n))
            .collect();
        let sync = serde_json::json!({
            "next_batch": format!("s{}", at + 2),
            "rooms": { "join": { SAID: { "timeline": { "events": events, "limited": false } } } },
        });
        Some(Reply::Json(sync.to_string()))
    });
    let (_server, room) = room_answering(vec![text_event("$a", BOB, "hello", 10)], answer).await;
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let (_ignore, ignored) = watch::channel(IgnoredSet::default());
    let opened = Arc::new(AtomicUsize::new(0));
    let opening = {
        let opened = Arc::clone(&opened);
        move || {
            opened.fetch_add(1, Ordering::SeqCst);
        }
    };
    // It keeps less than one sync brings.
    let keep = Keep {
        items: 2,
        pause: Duration::from_millis(50),
    };
    let watching = tokio::spawn(watch_room_keeping(
        Door::default(),
        room.clone(),
        SAID.to_owned(),
        events,
        ignored,
        keep,
        opening,
    ));
    /// The next list of messages told that ends with `event_id`.
    async fn until_told(told: &mut crate::matrix::MatrixEventRx, event_id: &str) -> Vec<Msg> {
        loop {
            match next(told).await {
                AgentEvent::Watched { messages, .. }
                    if messages
                        .last()
                        .is_some_and(|last| last.event_id == event_id) =>
                {
                    return messages;
                }
                AgentEvent::Watched { .. } => {}
                other => panic!("not watched: {other:?}"),
            }
        }
    }
    until_told(&mut told, "$a").await;
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    room.client()
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    until_told(&mut told, "$m0-19").await;
    for _ in 0..500 {
        if opened.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(opened.load(Ordering::SeqCst) >= 2, "never opened anew");
    room.client()
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    let messages = until_told(&mut told, "$m1-19").await;
    assert!(messages.iter().any(|message| message.event_id == "$m1-0"));
    assert!(!watching.is_finished());
    watching.abort();
}

/// A panic inside an agent room watcher emits `AgentEvent::WatchEnded`
/// instead of silently starving `listen` / `mcp wait_for_message` forever.
#[tokio::test]
async fn panicking_agent_watch_emits_watch_ended() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let handle = spawn_guarded_watch("!watch:example.org".to_owned(), tx, async {
        panic!("synthetic watch_room panic");
    });
    let _ = handle.await;
    match rx.recv().await {
        Some(MatrixEvent::Agent(AgentEvent::WatchEnded { room_id, reason })) => {
            assert_eq!(room_id, "!watch:example.org");
            assert!(reason.contains("unexpectedly"), "{reason}");
        }
        other => panic!("expected AgentEvent::WatchEnded, got {other:?}"),
    }
}
