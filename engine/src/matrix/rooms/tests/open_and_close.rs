//! A room is opened and closed: beside the worker's loop, not for a room that was left, and what
//! ends with it. Also what happens when the task of a room fails, or the session ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{
    app_in, asks_for_older, live_timelines_of, opened_with, said, timelines_of, wait_for_timeline,
};
use crate::matrix::MatrixEvent;

/// Timelines dropped by a panic's unwind (a worker that crashes) tell the app so
/// before the work they hold answers what it owed: the message parked behind a build
/// answers after the word that the worker crashes, and the crash's rescue gives it
/// back with the others. Dropped without a panic, they say nothing of a crash.
#[tokio::test]
async fn timelines_dropped_by_a_panic_tell_of_the_crash_before_their_work_answers() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    for panics in [true, false] {
        let server = fake::Server::answering(
            serde_json::json!({ "join": { "!a:localhost": fake::joined(false, vec![]) } }),
            Box::new(|_| None),
        )
        .await;
        let client = fake::client(&server).await;
        let (mut timelines, mut events) =
            timelines_of(client, &crate::matrix::left::LeftRooms::default());
        timelines
            .handle(MatrixCmd::Send {
                send: 4,
                room_id: "!a:localhost".to_owned(),
                message: crate::format::parse("hello"),
                reply_to: None,
            })
            .await;
        assert!(timelines.pending_builds.contains_key("!a:localhost"));
        if panics {
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _held = timelines;
                panic!("synthetic worker panic");
            }));
            assert!(unwound.is_err());
        } else {
            drop(timelines);
        }

        // (The message is in its room's lane, which answers by itself.)
        let mut told = Vec::new();
        let answered = async {
            while !matches!(told.last(), Some(MatrixEvent::TextNotSent { .. })) {
                told.push(events.recv().await.expect("an answer"));
            }
        };
        let answered = tokio::time::timeout(Duration::from_secs(10), answered).await;
        assert!(answered.is_ok(), "{told:?}");
        if panics {
            assert!(
                matches!(
                    told.as_slice(),
                    [
                        MatrixEvent::WorkerCrashing,
                        MatrixEvent::TextNotSent { send: 4, .. }
                    ]
                ),
                "{told:?}"
            );
        } else {
            assert!(
                matches!(told.as_slice(), [MatrixEvent::TextNotSent { send: 4, .. }]),
                "{told:?}"
            );
        }
    }
}

/// A worker that panics drops its timelines without stopping them first: the tasks
/// they hold by a handle alone (the threads popup's list, an edit's history) end all
/// the same, and do not run on against the session that is gone.
#[tokio::test]
async fn timelines_dropped_without_a_stop_end_the_tasks_they_started() {
    struct Ends(Arc<AtomicBool>);
    impl Drop for Ends {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let waits_for_ever = |ended: &Arc<AtomicBool>| {
        let ends = Ends(Arc::clone(ended));
        crate::rt::spawn(async move {
            let _ends = ends;
            std::future::pending::<()>().await;
        })
    };
    // Nothing is asked of the server.
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (mut timelines, _events) = timelines_of(client, &crate::matrix::left::LeftRooms::default());
    let lister = Arc::new(AtomicBool::new(false));
    let history = Arc::new(AtomicBool::new(false));
    timelines.thread_lister = Some(waits_for_ever(&lister));
    timelines.edit_history = Some(waits_for_ever(&history));

    drop(timelines);

    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while !(lister.load(Ordering::SeqCst) && history.load(Ordering::SeqCst)) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        ended.is_ok(),
        "a task of the dropped timelines runs on: list {}, history {}",
        lister.load(Ordering::SeqCst),
        history.load(Ordering::SeqCst)
    );
}

/// A4-8: On a cache miss, `OpenRoom` starts building the SDK timeline off the worker
/// loop (`room_opener`) and returns immediately; `CloseRoom` cancels an in-flight open,
/// and a subsequent `OpenRoom` for the now-cached room hits cache synchronously.
#[tokio::test]
async fn open_room_cache_miss_runs_off_loop_and_cancels_on_close() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::{LeftRooms, testing::Server};
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!offloop:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let (mut timelines, _events) = timelines_of(client, &left);

    // 1. Cache miss returns immediately with `room_opener` in flight and `active` still None.
    timelines
        .handle_in_session(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 1,
        })
        .await;
    assert!(
        timelines.room_opener.is_some(),
        "cache-miss OpenRoom must offload timeline build to room_opener"
    );
    assert!(timelines.active.is_none());

    // 2. Cancelling with CloseRoom clears `room_opener` and drops any stale reply.
    timelines.handle_in_session(MatrixCmd::CloseRoom).await;
    assert!(timelines.room_opener.is_none());
    assert!(timelines.pending_open_room.is_none());

    // 3. Re-opening and settling caches the timeline and starts the live forwarder.
    timelines
        .handle_in_session(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 2,
        })
        .await;
    assert!(timelines.room_opener.is_some());
    assert_eq!(timelines.view(), crate::matrix::rooms::View::Opening);
    timelines.settle_open().await;
    assert!(timelines.room_opener.is_none());
    assert_eq!(timelines.view(), crate::matrix::rooms::View::Open);
    // Older messages of it are on their way, or there; a page of the view before it does not
    // count.
    let page = || crate::matrix::rooms::Paging::spawn_with((), std::future::pending(), |()| {});
    timelines.paginator = Some((2, page()));
    assert_eq!(timelines.view(), crate::matrix::rooms::View::Older);
    timelines
        .paginator
        .as_ref()
        .expect("just set")
        .1
        .task
        .abort();
    while timelines.view() == crate::matrix::rooms::View::Older {
        tokio::task::yield_now().await;
    }
    assert_eq!(timelines.view(), crate::matrix::rooms::View::Filled);
    timelines.paginator = Some((1, page()));
    assert_eq!(timelines.view(), crate::matrix::rooms::View::Open);
    timelines.paginator = None;
    assert!(
        timelines
            .active
            .as_ref()
            .is_some_and(|a| a.room_id == room.as_str() && a.generation == 2)
    );
    assert!(timelines.forwarder.is_some());

    // 4. Second open for the same room hits the cache synchronously without `room_opener`.
    timelines
        .handle_in_session(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 3,
        })
        .await;
    assert!(
        timelines.room_opener.is_none(),
        "cache-hit OpenRoom must start synchronously without spawning room_opener"
    );
    assert!(
        timelines
            .active
            .as_ref()
            .is_some_and(|a| a.room_id == room.as_str() && a.generation == 3)
    );
}

/// `next_background` observes a panicking timeline forwarder,
/// `ForwarderPanicked` / `ForwarderRestartDue` restarts it with bounded retries, and
/// exhausting the budget reports `MatrixEvent::ActionFailed` visibly.
#[tokio::test]
async fn forwarder_panic_restarts_and_reports_exhaustion() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::{LeftRooms, testing::Server};
    use crate::matrix::rooms::TimelineBackground;
    use crate::rt;
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!fwdpanic:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let (mut timelines, mut events) = timelines_of(client, &left);

    timelines
        .handle_in_session(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 1,
        })
        .await;
    timelines.settle_open().await;
    assert!(timelines.forwarder.is_some());

    // Replace forwarder with a panicking task and verify `next_background` catches it.
    if let Some(old) = timelines.forwarder.take() {
        old.abort();
    }
    timelines.forwarder = Some(rt::spawn(async {
        panic!("synthetic forwarder panic");
    }));
    let bg = timelines.next_background().await;
    assert!(matches!(bg, TimelineBackground::ForwarderPanicked));

    timelines.on_background(bg).await;
    assert_eq!(timelines.forwarder_restarts, 1);
    assert!(timelines.forwarder_restart_at.is_some());

    // Simulate restart timer firing: forwarder is restored and restart count kept.
    timelines.forwarder_restart_at = None;
    timelines
        .on_background(TimelineBackground::ForwarderRestartDue)
        .await;
    assert!(timelines.forwarder.is_some());
    assert_eq!(timelines.forwarder_restarts, 1);

    // Drive past the 3-restart budget and assert visible `ActionFailed`.
    timelines
        .on_background(TimelineBackground::ForwarderPanicked)
        .await;
    timelines
        .on_background(TimelineBackground::ForwarderPanicked)
        .await;
    assert_eq!(timelines.forwarder_restarts, 3);
    timelines
        .on_background(TimelineBackground::ForwarderPanicked)
        .await;

    let mut saw_stopped = false;
    while let Ok(ev) = events.try_recv() {
        if let MatrixEvent::ActionFailed(msg) = ev
            && msg.contains("Live updates stopped")
        {
            saw_stopped = true;
        }
    }
    assert!(
        saw_stopped,
        "exhausting forwarder restarts must emit ActionFailed"
    );
}

#[tokio::test]
async fn a_room_left_here_is_not_opened_whatever_it_looks_like() {
    use crate::matrix::left::{LeftRooms, testing::Server};
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!gone:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    left.mark(room);
    let (mut timelines, mut events) = timelines_of(client, &left);
    // Jumping to a message in it (a link, a search hit) fails at once.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room.to_string(),
            event_id: "$message:localhost".to_owned(),
            thread_root: None,
            generation: 7,
        })
        .await;
    match events.try_recv() {
        Ok(MatrixEvent::JumpFailed { generation, reason }) => {
            assert_eq!(generation, 7);
            assert!(reason.contains("not in this room"), "{reason}");
        }
        other => panic!("expected the jump to fail, got {other:?}"),
    }
    // Opening it fails too, as does anything else done in it.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 8,
        })
        .await;
    match events.try_recv() {
        Ok(MatrixEvent::ActionFailed(text)) => assert!(text.contains("not in this room")),
        other => panic!("expected opening to fail, got {other:?}"),
    }
}

#[tokio::test]
async fn closing_the_room_stops_its_timeline() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::{LeftRooms, testing::Server};
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!open:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let (mut timelines, _events) = timelines_of(client, &left);
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_string(),
            generation: 1,
        })
        .await;
    let forwarder = timelines.forwarder.as_ref().map(|task| task.abort_handle());
    let forwarder = forwarder.expect("the open room's timeline is forwarded");
    // The UI shows no room any more.
    timelines.handle(MatrixCmd::CloseRoom).await;
    assert!(timelines.forwarder.is_none());
    assert!(
        timelines.paginator.is_none()
            && timelines.active.is_none()
            && timelines.before_jump.is_none()
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while !forwarder.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the forwarder ends");
    // The room's timeline stays cached for the next time it is opened.
    assert_eq!(timelines.cache.len(), 1);
    // Nothing to hide, nothing shown: the command names no room.
    assert_eq!(format!("{:?}", MatrixCmd::CloseRoom), "CloseRoom");
    assert_eq!(MatrixCmd::CloseRoom.describe(), "CloseRoom");
}

/// The thread shown is never dropped from the cache for another thread. A command for
/// a thread other than the one shown comes when the UI has not yet heard that a jump
/// to a message took it to another thread: it marks read, or asks for older messages,
/// in the thread it still shows. The thread jumped to keeps its timeline (the one its
/// forwarder watches); a thread not shown still makes room for the next one.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_for_another_thread_keeps_the_shown_thread() {
    use std::sync::Arc;

    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, Client, SessionMeta};
    use serde_json::json;

    let room = "!threads:localhost";
    let roots = [
        "$root-a:localhost",
        "$root-b:localhost",
        "$root-c:localhost",
    ];
    let [a, b, c] = roots;
    let event = |root: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": root,
            "sender": fake::ME,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "a thread starts here" }
        })
    };
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = json!(roots.map(event));
    let events_json = roots.map(|root| (root.to_owned(), event(root).to_string()));
    let server = fake::Server::answering(
        json!({ "join": { room: joined } }),
        Box::new(move |request| {
            if request.path.contains("/relations/") {
                return Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()));
            }
            if request.path.contains("/event/") {
                let (_, json) = events_json.iter().find(|(root, _)| {
                    let name = root.trim_start_matches('$').split(':').next();
                    name.is_some_and(|name| request.path.contains(name))
                })?;
                return Some(fake::Reply::Json(json.clone()));
            }
            None
        }),
    )
    .await;
    let client = Client::builder()
        .homeserver_url(&server.url)
        .with_threading_support(crate::matrix::rooms::threads::SUPPORT)
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: fake::ME.try_into().unwrap(),
                device_id: "FAKE".into(),
            },
            tokens: SessionTokens {
                access_token: "token".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();

    let (event_tx, _events) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored) =
        tokio::sync::watch::channel(crate::matrix::rooms::IgnoredSet::default());
    let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
    let mut timelines = crate::matrix::rooms::Timelines::new(
        client,
        event_tx,
        ignored,
        own_refresh,
        crate::matrix::people::OwnRoomNames::default(),
        LeftRooms::default(),
    );
    let in_thread = |root: &str| MatrixCmd::InThread {
        root: root.to_owned(),
        command: Box::new(MatrixCmd::MarkRead {
            room_id: room.to_owned(),
            public: false,
        }),
    };
    let threads = |timelines: &crate::matrix::rooms::Timelines| -> Vec<String> {
        let keys = timelines.cache.iter().map(|cached| cached.key.clone());
        keys.filter(|key| crate::matrix::rooms::threads::is_thread(key))
            .collect()
    };
    let timeline_of = |timelines: &crate::matrix::rooms::Timelines, root: &str| {
        let key = crate::matrix::rooms::threads::key(room, Some(root));
        let cached = timelines.cache.iter().find(|cached| cached.key == key);
        cached.map(|cached| cached.timeline.clone())
    };
    let key = |root: &str| crate::matrix::rooms::threads::key(room, Some(root));

    // Thread B is what is shown now (as after the jump); the UI still shows A.
    timelines
        .handle(MatrixCmd::OpenThread {
            room_id: room.to_owned(),
            root: b.to_owned(),
            generation: 1,
        })
        .await;
    let shown = timeline_of(&timelines, b).expect("the thread shown is cached");
    timelines.handle(in_thread(a)).await;
    assert_eq!(threads(&timelines), [key(b), key(a)]);
    // The UI hears of the jump: B's commands go to the timeline B was shown with.
    timelines.handle(in_thread(b)).await;
    let now = timeline_of(&timelines, b).expect("the thread shown is still cached");
    assert!(
        Arc::ptr_eq(&shown, &now),
        "the thread shown was opened anew"
    );

    // One more thread that is not shown takes the place of the one before it.
    timelines.handle(in_thread(c)).await;
    assert_eq!(threads(&timelines), [key(b), key(c)]);
    let now = timeline_of(&timelines, b).expect("the thread shown is still cached");
    assert!(Arc::ptr_eq(&shown, &now));
    drop(server);
}

/// Ignoring or unignoring someone has the SDK clear every room's event cache in place
/// (`EventCache::clear_all_rooms`, from its task that watches the ignore list). The
/// timelines on it, shown or kept, start over from the same empty cache a new one
/// would, so the session keeps them; the shown one is told to start over.
#[tokio::test(flavor = "multi_thread")]
async fn a_cleared_event_cache_starts_the_timelines_over_in_place() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let (kept, shown) = ("!kept:localhost", "!shown:localhost");
    let mut joined_kept = fake::joined(false, vec![]);
    joined_kept["timeline"]["events"] =
        serde_json::json!([said(kept, "$k:localhost", fake::ME, "in kept", None)]);
    let mut joined_shown = fake::joined(false, vec![]);
    joined_shown["timeline"]["events"] =
        serde_json::json!([said(shown, "$s:localhost", fake::ME, "in shown", None)]);
    let (server, client, mut timelines, mut events, _watches) =
        opened_with(serde_json::json!({ kept: joined_kept, shown: joined_shown })).await;
    for (room, generation, body) in [(kept, 1, "in kept"), (shown, 2, "in shown")] {
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room.to_owned(),
                generation,
            })
            .await;
        wait_for_timeline(&mut events, room, generation, body).await;
    }
    let kept_key = crate::matrix::rooms::threads::key(kept, None);
    let shown_key = crate::matrix::rooms::threads::key(shown, None);
    let before = [&kept_key, &shown_key].map(|key| timelines.cached(key).unwrap());

    client
        .event_cache()
        .expect("the event cache is on")
        .clear_all_rooms()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::TimelineReset {
                    room_id,
                    generation: 2,
                }) if room_id == shown => return,
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("the shown timeline was told to start over");
    let after = [&kept_key, &shown_key].map(|key| timelines.cached(key).unwrap());
    for (before, after) in before.iter().zip(&after) {
        assert!(
            std::sync::Arc::ptr_eq(before, after),
            "the same timeline, kept"
        );
        // What the cache had is gone from it too (the stand-in server has nothing
        // older to page back to).
        tokio::time::timeout(Duration::from_secs(10), async {
            while after.items().await.iter().any(|item| {
                item.as_event()
                    .and_then(|event| event.content().as_message())
                    .is_some_and(|message| message.body().starts_with("in "))
            }) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the timeline started over");
    }
    drop(server);
}

/// The SDK clears its event cache by itself when a sync brings a new login the account's ignore
/// list, an empty one too. A room that had its messages before that and is opened after it opens
/// empty, and stays so: a sync brings only what is new. What was said in it comes with the page
/// that the app asks for when it shows an empty room.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_cleared_before_it_is_opened_is_empty_until_older_messages_are_asked_for() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    /// The room and the view whose older messages are asked for.
    fn older_of(command: &MatrixCmd) -> Option<(&str, u64)> {
        match command {
            MatrixCmd::Paginate {
                room_id,
                generation,
            } => Some((room_id, *generation)),
            _ => None,
        }
    }

    let room = "!cleared:localhost";
    let message = said(room, "$c:localhost", fake::ME, "said before", None);
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = serde_json::json!([message.clone()]);
    joined["timeline"]["limited"] = true.into();
    joined["timeline"]["prev_batch"] = "before".into();
    let page = serde_json::json!({ "start": "end", "chunk": [message] }).to_string();
    let nobody_ignored = serde_json::json!({
        "next_batch": "s2",
        "account_data": { "events": [{
            "type": "m.ignored_user_list",
            "content": { "ignored_users": {} },
        }] },
    })
    .to_string();
    let server = fake::Server::answering(
        serde_json::json!({ "join": { room: joined } }),
        Box::new(move |request| {
            if request.method == "GET" && request.path.ends_with("/messages") {
                return Some(fake::Reply::Json(page.clone()));
            }
            // The second sync: the list, and nothing new in the room.
            (request.path.ends_with("/sync") && request.query.contains("since=s1"))
                .then(|| fake::Reply::Json(nobody_ignored.clone()))
        }),
    )
    .await;
    let client = super::fake_client_with_cache(&server.url).await;
    let left = crate::matrix::left::LeftRooms::default();
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);

    // The first sync's messages are in the cache when it is cleared.
    let id = matrix_sdk::ruma::RoomId::parse(room).unwrap();
    let synced = client.get_room(&id).expect("the sync told of the room");
    let (cache, _running) = crate::matrix::cache::room(&synced).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while cache.events().await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the room was filled");
    client
        .sync_once(SyncSettings::default().token("s1"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !cache.events().await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("an empty ignore list has the SDK clear the room");

    let (mut app, mut commands) = app_in(room);
    let mut asked = std::iter::from_fn(|| commands.try_recv().ok());
    let opens = asked.find(|command| matches!(command, MatrixCmd::OpenRoom { .. }));
    timelines.handle(opens.expect("the app opens it")).await;
    let shown = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("the worker runs");
            if let MatrixEvent::Timeline { messages, .. } = &event {
                assert!(messages.is_empty(), "the room was cleared");
                return event;
            }
        }
    })
    .await
    .expect("the room was opened");
    let as_the_app = asks_for_older(&shown).expect("a test asks here");
    let (_, generation) = older_of(&as_the_app).expect("for older messages");
    let waited = tokio::time::timeout(
        Duration::from_millis(500),
        wait_for_timeline(&mut events, room, generation, "said before"),
    );
    assert!(waited.await.is_err(), "nobody asked, and it came by itself");

    // The app asks once it has drawn the empty room, and for what `asks_for_older` says.
    app.on_matrix(shown);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    app.after_draw();
    let mut asked = std::iter::from_fn(|| commands.try_recv().ok());
    let ask = asked.find(|command| older_of(command).is_some());
    let ask = ask.expect("the app asks for older messages");
    assert_eq!(older_of(&ask), older_of(&as_the_app));
    timelines.handle(ask).await;
    wait_for_timeline(&mut events, room, generation, "said before").await;
    drop(server);
}

/// What a command left running (a send, a reaction, a lookup) holds the session's
/// client: it is given up when the session ends, so that nothing of the session
/// outlives it (a logout clears its stores right after).
#[tokio::test]
async fn work_left_running_ends_with_the_session() {
    use crate::matrix::left::{LeftRooms, testing::Server};

    let client = Server::default().client().await;
    let (mut timelines, _events) = timelines_of(client, &LeftRooms::default());
    let (held, released) = tokio::sync::oneshot::channel::<()>();
    timelines.spawn("never done", async move {
        let _held = held;
        std::future::pending::<()>().await;
        Ok(())
    });
    timelines.stop().await;
    let outcome = tokio::time::timeout(Duration::from_secs(10), released)
        .await
        .expect("the work was given up");
    assert!(outcome.is_err(), "it ended without finishing");
}

/// At a shutdown, a change on its way is given a moment, and a lookup none: after
/// them the sync is stopped and the session saved, all within the three seconds the
/// app waits for the worker.
#[tokio::test]
async fn a_shutdown_waits_briefly_for_changes_and_not_for_lookups() {
    use crate::matrix::left::{LeftRooms, testing::Server};

    let client = Server::default().client().await;
    let (mut timelines, _events) = timelines_of(client, &LeftRooms::default());
    timelines.spawn_lookup(std::future::pending());
    let started = tokio::time::Instant::now();
    timelines
        .finish_uploads(crate::matrix::upload::SHUTDOWN_WAIT)
        .await;
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_millis(500),
        "waited for a lookup: {waited:?}"
    );
    timelines.spawn("never done", std::future::pending());
    let started = tokio::time::Instant::now();
    timelines
        .finish_uploads(crate::matrix::upload::SHUTDOWN_WAIT)
        .await;
    let waited = started.elapsed();
    assert!(
        waited >= crate::matrix::rooms::ACTIONS_WAIT,
        "gave a change no time: {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(2),
        "waited too long: {waited:?}"
    );
    timelines.stop().await;
}
