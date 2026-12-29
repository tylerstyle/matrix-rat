use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::config::SyncSettings;

use crate::complete::MentionMark;
use crate::format::parse_with_mentions;
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;

/// Panics inside cache-miss room/standalone/event openers and edit-history,
/// thread-list, and date-lookup tasks emit their failure replies instead of wedging UI
/// loading states.
#[tokio::test]
async fn panicking_room_open_event_open_edit_history_threads_and_date_lookup_emit_fallbacks() {
    let (open_tx, mut open_rx) = tokio::sync::mpsc::unbounded_channel();
    super::run_guarded_open_room(open_tx.clone(), 42, "!a:x".to_owned(), |_, _| async {
        panic!("synthetic room_opener panic");
    })
    .await;
    assert!(matches!(
        open_rx.try_recv(),
        Ok(super::OpenedTimeline::LiveFailed {
            generation: 42,
            ref key,
            ..
        }) if key == "!a:x"
    ));

    super::run_guarded_standalone_build(open_tx.clone(), "!b:x".to_owned(), |_, _| async {
        panic!("synthetic standalone_build panic");
    })
    .await;
    assert!(matches!(
        open_rx.try_recv(),
        Ok(super::OpenedTimeline::CachedFailed { ref key, .. }) if key == "!b:x"
    ));

    super::run_guarded_open_event(open_tx, 99, |_| async {
        panic!("synthetic event_opener panic");
    })
    .await;
    assert!(matches!(
        open_rx.try_recv(),
        Ok(super::OpenedTimeline::Failed { generation: 99, .. })
    ));

    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    super::run_guarded_edit_history(11, events_tx.clone(), || async {
        panic!("synthetic edit_history panic");
    })
    .await;
    assert!(matches!(
        events_rx.try_recv(),
        Ok(crate::matrix::MatrixEvent::EditHistory {
            request: 11,
            result: Err(_),
        })
    ));

    super::run_guarded_date_lookup(12, "!a:x".to_owned(), events_tx.clone(), || async {
        panic!("synthetic date_lookup panic");
    })
    .await;
    assert!(matches!(
        events_rx.try_recv(),
        Ok(crate::matrix::MatrixEvent::DateEvent {
            request: 12,
            ref room_id,
            result: Err(crate::matrix::DateJumpError::Failed),
        }) if room_id == "!a:x"
    ));

    super::run_guarded_list_threads("!a:x".to_owned(), 13, events_tx, || async {
        panic!("synthetic list_threads panic");
    })
    .await;
    assert!(matches!(
        events_rx.try_recv(),
        Ok(crate::matrix::MatrixEvent::ThreadsFailed {
            ref room_id,
            generation: 13,
        }) if room_id == "!a:x"
    ));
}

/// The session's timelines, for a client of the stand-in server.
pub(super) fn timelines_of(
    client: matrix_sdk::Client,
    left: &crate::matrix::left::LeftRooms,
) -> (super::Timelines, crate::matrix::MatrixEventRx) {
    let (events, received) = crate::matrix::matrix_event_channel();
    let (_, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
    let (_, own_refresh) = tokio::sync::watch::channel(0);
    let timelines = super::Timelines::new(
        client,
        events,
        ignored,
        own_refresh,
        crate::matrix::people::OwnRoomNames::default(),
        left.clone(),
    );
    (timelines, received)
}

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

/// The futures of handling a command stay small, and with them the stack it takes.
/// Whatever `Timelines::handle` waits for inline is part of its future, and, in a
/// build without optimisation (the tests', and the one the server suite runs), each
/// place that waits holds copies of it on the function's stack as well: nothing
/// there is shared between the arms. A command in a thread (`InThread`,
/// `OpenThread`) is handled inside another, with that stack twice.
///
/// Measured in 1.6 (debug, x86-64): the SDK's timeline build was a future of 13.4
/// KB inside every wait for a timeline; `handle` waited for one at fifteen places,
/// a future of 14.8 KB and 484 KB of stack, and the big uploads' wait, the
/// fifteenth, took the server suite's thread test past the 2 MiB of the worker's
/// thread. With the build on the heap (`room_timeline`, `threads::open`): 2.8 KB,
/// a timeline's 216 bytes, 139 KB of stack. The budgets leave room to grow, and
/// fail well before a wait of that size comes back.
#[tokio::test]
async fn the_futures_of_handling_a_command_stay_small() {
    use crate::matrix::MatrixCmd;
    use std::mem::size_of_val;

    const HANDLE: usize = 4096;
    const TIMELINE: usize = 1024;
    // Only measured: nothing is polled, so nothing is asked of the server.
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (mut timelines, _events) = timelines_of(client, &crate::matrix::left::LeftRooms::default());

    let handle = timelines.handle_in_session(MatrixCmd::InThread {
        root: "$root:localhost".into(),
        command: Box::new(MatrixCmd::CloseRoom),
    });
    let size = size_of_val(&handle);
    drop(handle);
    assert!(
        size <= HANDLE,
        "the future of Timelines::handle is {size} bytes, over {HANDLE}: put what it waits for on the heap"
    );
    let timeline = size_of_val(&timelines.timeline("!room:localhost"));
    let active = size_of_val(&timelines.active_timeline("!room:localhost"));
    for (what, size) in [("timeline", timeline), ("active_timeline", active)] {
        assert!(
            size <= TIMELINE,
            "the future of Timelines::{what} is {size} bytes, over {TIMELINE}: is the SDK's build on the heap?"
        );
    }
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
    assert_eq!(timelines.view(), super::View::Opening);
    timelines.settle_open().await;
    assert!(timelines.room_opener.is_none());
    assert_eq!(timelines.view(), super::View::Open);
    // Older messages of it are on their way, or there; a page of the view before it does not
    // count.
    let page = || super::Paging::spawn_with(std::future::pending(), |(): ()| {});
    timelines.paginator = Some((2, page()));
    assert_eq!(timelines.view(), super::View::Older);
    timelines
        .paginator
        .as_ref()
        .expect("just set")
        .1
        .task
        .abort();
    while timelines.view() == super::View::Older {
        tokio::task::yield_now().await;
    }
    assert_eq!(timelines.view(), super::View::Filled);
    timelines.paginator = Some((1, page()));
    assert_eq!(timelines.view(), super::View::Open);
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
    use super::TimelineBackground;
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::{LeftRooms, testing::Server};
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

#[tokio::test(flavor = "multi_thread")]
async fn accepting_an_invitation_to_a_room_left_before_brings_it_back_only_when_it_works() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::ruma::room_id;

    let (asked, refused, gone) = (
        room_id!("!asked:localhost"),
        room_id!("!refused:localhost"),
        room_id!("!gone:localhost"),
    );
    // Only the one invitation can be accepted: any other join gets no room back.
    let server = fake::Server::answering(
        serde_json::json!({
            "join": { "!gone:localhost": fake::joined(false, vec![]) },
            "invite": {
                "!asked:localhost": fake::invited(false),
                "!refused:localhost": fake::invited(false),
            },
        }),
        Box::new(|request| {
            (request.path == "/_matrix/client/v3/rooms/!asked:localhost/join")
                .then(|| fake::Reply::Json(r#"{"room_id":"!asked:localhost"}"#.to_owned()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    for room in [asked, refused, gone] {
        left.mark(room);
    }
    let (mut timelines, mut events) = timelines_of(client, &left);
    let mut failure = async || {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::ActionFailed(text)) => return text,
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("expected the join to fail")
    };
    // Accepting fails: still a room that was left.
    timelines
        .handle(MatrixCmd::Join {
            room_id: refused.to_string(),
        })
        .await;
    assert!(failure().await.starts_with("Could not join"));
    assert!(left.is_left(refused));
    // A room left here that looks joined has no invitation to accept: it stays gone.
    timelines
        .handle(MatrixCmd::Join {
            room_id: gone.to_string(),
        })
        .await;
    assert!(failure().await.contains("not in this room"));
    assert!(left.is_left(gone));
    // Accepted: a room like any other.
    timelines
        .handle(MatrixCmd::Join {
            room_id: asked.to_string(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while left.is_left(asked) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the room is back once joined");
}

/// An invitation that is accepted, and nobody says whether that worked.
#[tokio::test]
async fn a_join_without_an_answer_is_told_as_not_known_and_not_waited_for_for_ever() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::ruma::room_id;

    let joins = |request: &fake::Request| request.path.ends_with("/join");
    let room = room_id!("!asked:localhost");
    let server = fake::Server::answering(
        serde_json::json!({ "invite": { room.as_str(): fake::invited(false) } }),
        Box::new(move |request| joins(request).then_some(fake::Reply::Never)),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let left = LeftRooms::default();
    left.mark(room);
    let (mut timelines, mut events) = timelines_of(client, &left);
    let began = tokio::time::Instant::now();
    timelines
        .handle(MatrixCmd::Join {
            room_id: room.to_string(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !server.requests().iter().any(joins) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it asks");
    // Nothing answers from here on: the clock goes straight to the next limit.
    tokio::time::pause();
    let told = tokio::time::timeout(Duration::from_secs(3600), async {
        loop {
            if let MatrixEvent::ActionFailed(told) = events.recv().await.unwrap() {
                return told;
            }
        }
    })
    .await
    .expect("waited for ever");
    assert_eq!(
        told,
        "It is not known whether you joined the room: the server did not answer in time"
    );
    assert!(began.elapsed() < Duration::from_secs(201));
    assert!(left.is_left(room), "still a room that was left");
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
        .with_threading_support(super::threads::SUPPORT)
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
    let (_ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
    let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
    let mut timelines = super::Timelines::new(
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
    let threads = |timelines: &super::Timelines| -> Vec<String> {
        let keys = timelines.cache.iter().map(|cached| cached.key.clone());
        keys.filter(|key| super::threads::is_thread(key)).collect()
    };
    let timeline_of = |timelines: &super::Timelines, root: &str| {
        let key = super::threads::key(room, Some(root));
        let cached = timelines.cache.iter().find(|cached| cached.key == key);
        cached.map(|cached| cached.timeline.clone())
    };
    let key = |root: &str| super::threads::key(room, Some(root));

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

/// A jump that finishes on the fast path switches the worker before the UI's
/// `CancelOpenEvent` arrives. Once the cancel arrives, the worker must restore the
/// room the UI still shows (under its original generation and back in `shown`), so
/// subsequent synced messages keep reaching it.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_after_a_fast_path_jump_restores_the_open_room() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, Client, SessionMeta};
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let msg = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([msg(room_a, "$a1:localhost", 1_000, "in a")]);
    let mut joined_b = fake::joined(false, vec![]);
    joined_b["timeline"]["events"] = json!([msg(room_b, "$b1:localhost", 1_000, "in b")]);
    let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({ "join": { room_a: joined_a, room_b: joined_b } }),
        Box::new(move |request| {
            if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                return None;
            }
            let sync = json!({
                "next_batch": "s2",
                "rooms": {
                    "join": {
                        room_a: {
                            "timeline": { "events": [later_a], "limited": false }
                        }
                    }
                }
            });
            Some(fake::Reply::Json(sync.to_string()))
        }),
    )
    .await;
    let client = Client::builder()
        .homeserver_url(&server.url)
        .with_threading_support(super::threads::SUPPORT)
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

    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    let wait_body = async |events: &mut crate::matrix::MatrixEventRx,
                           want_room: &str,
                           want_gen: u64,
                           needle: &str| {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::Timeline {
                        room_id,
                        generation,
                        messages,
                        ..
                    }) if room_id == want_room
                        && generation == want_gen
                        && messages.iter().any(|m| m.body == needle) =>
                    {
                        return;
                    }
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("timed out waiting for {needle:?} in {want_room} gen {want_gen}")
        });
    };

    // Warm room B in cache, then open room A (gen 2).
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_b.to_owned(),
            generation: 1,
        })
        .await;
    wait_body(&mut events, room_b, 1, "in b").await;
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 2,
        })
        .await;
    wait_body(&mut events, room_a, 2, "in a").await;

    // Jump to $b1 in warm room B: the fast path switches the worker to gen 3 at once.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: "$b1:localhost".to_owned(),
            thread_root: None,
            generation: 3,
        })
        .await;
    wait_body(&mut events, room_b, 3, "in b").await;
    assert_eq!(timelines.shown, [room_b]);

    // Cancel arrives late, after the worker already switched to room B.
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 3 })
        .await;
    assert_eq!(
        timelines.shown,
        [room_a],
        "late cancel must put the old room back in shown"
    );

    // Expect TimelineReset then Timeline for room A under gen 2.
    let mut saw_reset = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::TimelineReset {
                    room_id,
                    generation,
                }) if room_id == room_a && generation == 2 => {
                    saw_reset = true;
                }
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation,
                    messages,
                    ..
                }) if room_id == room_a
                    && generation == 2
                    && messages.iter().any(|m| m.body == "in a") =>
                {
                    assert!(saw_reset, "restored timeline must follow TimelineReset");
                    return;
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("late cancel must restore room A under gen 2");

    // Live sync updates in room A must keep arriving under gen 2.
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_body(&mut events, room_a, 2, "later in a").await;

    // `drop_idle` drops unshown room B while keeping restored room A.
    timelines
        .drop_idle(crate::time::Instant::now() + super::IDLE_TIMELINE + Duration::from_secs(1));
    let cached: Vec<&str> = timelines.cache.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(cached, [room_a]);
    drop(server);
}

/// Like [`timelines_of`], keeping the `ignored` and `own_refresh` watch senders
/// alive so `forward` stays in its select loop across subsequent syncs and pages.
pub(in crate::matrix) fn live_timelines_of(
    client: matrix_sdk::Client,
    left: &crate::matrix::left::LeftRooms,
) -> (
    super::Timelines,
    crate::matrix::MatrixEventRx,
    (
        tokio::sync::watch::Sender<super::IgnoredSet>,
        tokio::sync::watch::Sender<u64>,
    ),
) {
    let (events, received) = crate::matrix::matrix_event_channel();
    let (ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
    let (own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
    let timelines = super::Timelines::new(
        client,
        events,
        ignored,
        own_refresh,
        crate::matrix::people::OwnRoomNames::default(),
        left.clone(),
    );
    (timelines, received, (ignored_tx, own_refresh_tx))
}

pub(in crate::matrix) async fn fake_client_with_cache(url: &str) -> matrix_sdk::Client {
    use crate::matrix::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::{AuthSession, Client, SessionMeta};

    let client = Client::builder()
        .homeserver_url(url)
        .with_threading_support(super::threads::SUPPORT)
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
    client
}

pub(super) async fn wait_for_timeline(
    events: &mut crate::matrix::MatrixEventRx,
    want_room: &str,
    want_gen: u64,
    needle: &str,
) -> (bool, Option<crate::matrix::DetachedTimeline>) {
    use crate::matrix::MatrixEvent;

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation,
                    messages,
                    reached_start,
                    detached,
                }) if room_id == want_room
                    && generation == want_gen
                    && messages.iter().any(|m| m.body == needle) =>
                {
                    return (reached_start, detached);
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {needle:?} in {want_room} gen {want_gen}"))
}

async fn wait_for_restored_timeline(
    events: &mut crate::matrix::MatrixEventRx,
    want_room: &str,
    want_gen: u64,
    needle: &str,
) -> (bool, Option<crate::matrix::DetachedTimeline>) {
    use crate::matrix::MatrixEvent;

    let mut saw_reset = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::TimelineReset {
                    room_id,
                    generation,
                }) if room_id == want_room && generation == want_gen => {
                    saw_reset = true;
                }
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation,
                    messages,
                    reached_start,
                    detached,
                }) if room_id == want_room
                    && generation == want_gen
                    && messages.iter().any(|m| m.body == needle) =>
                {
                    assert!(saw_reset, "restored timeline must follow TimelineReset");
                    return (reached_start, detached);
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out waiting for restored {needle:?} in {want_room} gen {want_gen}")
    })
}

/// A `/context` jump that finishes (`on_opened`) before a late `CancelOpenEvent`
/// arrives must restore the open thread (back in `shown`, with `TimelineReset` ahead
/// of its timeline) so newly synced replies keep arriving in the thread.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_after_context_switch_restores_a_thread() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let root_a = "$roota:localhost";
    let event_b = "$targetb:localhost";
    let root_ev = json!({
        "type": "m.room.message",
        "room_id": room_a,
        "event_id": root_a,
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "thread root" }
    });
    let target_ev = json!({
        "type": "m.room.message",
        "room_id": room_b,
        "event_id": event_b,
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "in b via context" }
    });
    let thread_reply = json!({
        "type": "m.room.message",
        "room_id": room_a,
        "event_id": "$reply1:localhost",
        "sender": fake::ME,
        "origin_server_ts": 2_000,
        "content": {
            "msgtype": "m.text",
            "body": "reply after restore",
            "m.relates_to": {
                "rel_type": "m.thread",
                "event_id": root_a,
                "is_falling_back": true,
                "m.in_reply_to": { "event_id": root_a }
            }
        }
    });
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([root_ev.clone()]);
    let joined_b = fake::joined(false, vec![]);
    let root_json = root_ev.to_string();
    let target_json = target_ev.to_string();
    let context_b = json!({
        "event": target_ev,
        "events_before": [],
        "events_after": [],
        "start": "prev_b",
        "end": "next_b",
        "state": []
    })
    .to_string();
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({ "join": { room_a: joined_a, room_b: joined_b } }),
        Box::new(move |request| {
            if request.path.ends_with("/sync") {
                if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let sync = json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            room_a: {
                                "timeline": { "events": [thread_reply], "limited": false }
                            }
                        }
                    }
                });
                return Some(fake::Reply::Json(sync.to_string()));
            }
            if request.path.contains("/relations/") {
                return Some(fake::Reply::Json(r#"{"chunk":[]}"#.to_owned()));
            }
            if request.path.contains("/context/") && request.path.contains("targetb") {
                return Some(fake::Reply::Json(context_b.clone()));
            }
            if request.path.contains("/event/") {
                if request.path.contains("roota") {
                    return Some(fake::Reply::Json(root_json.clone()));
                }
                if request.path.contains("targetb") {
                    return Some(fake::Reply::Json(target_json.clone()));
                }
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    // Open the thread in room A under gen 1.
    timelines
        .handle(MatrixCmd::OpenThread {
            room_id: room_a.to_owned(),
            root: root_a.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 1, "thread root").await;
    assert_eq!(
        timelines.shown,
        [room_a.to_owned(), super::threads::key(room_a, Some(root_a))]
    );

    // Start a `/context` jump to room B (not in cache) and let `on_opened` switch.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: event_b.to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .expect("context jump finished")
        .expect("open channel stayed open");
    timelines.on_opened(opened).await;
    wait_for_timeline(&mut events, room_b, 2, "in b via context").await;
    assert_eq!(timelines.shown, [room_b]);

    // Cancel arrives late: worker restores thread A under gen 1 and puts it back in shown.
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert_eq!(
        timelines.shown,
        [room_a.to_owned(), super::threads::key(room_a, Some(root_a))]
    );
    wait_for_restored_timeline(&mut events, room_a, 1, "thread root").await;

    // A reply synced into the thread reaches gen 1.
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_for_timeline(&mut events, room_a, 1, "reply after restore").await;
    drop(server);
}

/// A late cancel while viewing a detached `/context` slice restores that slice under
/// its original generation, resets its `reached_start`/`reached_end` flags (so
/// pagination works again), and keeps `PaginateForwards` wired to it. When a jump is
/// accepted instead of cancelled, `drop_idle` and matching `Paginate` clear the
/// stashed slice so it is never leaked.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_from_a_detached_slice_restores_the_slice_and_forgets_its_bounds() {
    use std::sync::atomic::Ordering;

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let a_old = "$aold:localhost";
    let b_old = "$bold:localhost";
    let ev = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let a_old_ev = ev(room_a, a_old, 1_000, "old in a");
    let a_newer_ev = ev(room_a, "$anewer:localhost", 1_500, "newer in a");
    let b_old_ev = ev(room_b, b_old, 1_000, "old in b");
    let a_old_json = a_old_ev.to_string();
    let b_old_json = b_old_ev.to_string();
    let ctx_a = json!({
        "event": a_old_ev,
        "events_before": [],
        "events_after": [],
        "start": "prev_a",
        "end": "next_a",
        "state": []
    })
    .to_string();
    let ctx_b = json!({
        "event": b_old_ev,
        "events_before": [],
        "events_after": [],
        "start": "prev_b",
        "end": "next_b",
        "state": []
    })
    .to_string();
    let fwd_a = json!({ "chunk": [a_newer_ev], "start": "next_a" }).to_string();
    let empty_page = json!({ "chunk": [], "start": "prev_a" }).to_string();
    let server = fake::Server::answering(
        json!({
            "join": {
                room_a: fake::joined(false, vec![]),
                room_b: fake::joined(false, vec![]),
            }
        }),
        Box::new(move |request| {
            if request.path.contains("/context/") {
                if request.path.contains("aold") {
                    return Some(fake::Reply::Json(ctx_a.clone()));
                }
                if request.path.contains("bold") {
                    return Some(fake::Reply::Json(ctx_b.clone()));
                }
            }
            if request.path.contains("/event/") {
                if request.path.contains("aold") {
                    return Some(fake::Reply::Json(a_old_json.clone()));
                }
                if request.path.contains("bold") {
                    return Some(fake::Reply::Json(b_old_json.clone()));
                }
            }
            if request.path.contains("/messages") {
                if request.query.contains("dir=f") {
                    return Some(fake::Reply::Json(fwd_a.clone()));
                }
                return Some(fake::Reply::Json(empty_page.clone()));
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) = live_timelines_of(client, &LeftRooms::default());

    // Jump 1: open detached slice `$aold` in room A (gen 1).
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_a.to_owned(),
            event_id: a_old.to_owned(),
            thread_root: None,
            generation: 1,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    let (_, detached) = wait_for_timeline(&mut events, room_a, 1, "old in a").await;
    assert_eq!(
        detached.as_ref().map(|d| d.target_event.as_str()),
        Some(a_old)
    );
    // Simulate that both bounds had been marked reached before the next jump.
    if let Some(super::ActiveStream {
        kind:
            super::StreamKind::Detached {
                reached_start,
                reached_end,
                ..
            },
        ..
    }) = &timelines.active
    {
        reached_start.store(true, Ordering::Release);
        reached_end.store(true, Ordering::Release);
    } else {
        panic!("expected active detached slice");
    }

    // Jump 2: switch to detached slice `$bold` in room B (gen 2), stashing slice 1.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: b_old.to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    wait_for_timeline(&mut events, room_b, 2, "old in b").await;
    assert!(timelines.before_jump.is_some());
    assert!(timelines.next_idle().is_some());

    // Late cancel of gen 2 restores slice 1 with fresh bounds and `shown == [room_a]`.
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert_eq!(timelines.shown, [room_a]);
    let (reached_start, detached) =
        wait_for_restored_timeline(&mut events, room_a, 1, "old in a").await;
    assert!(!reached_start);
    let detached = detached.expect("restored view stays detached");
    assert_eq!(detached.target_event, a_old);
    assert!(!detached.reached_end);

    // Forward pagination still works on the restored slice.
    timelines
        .handle(MatrixCmd::PaginateForwards {
            room_id: room_a.to_owned(),
            generation: 1,
        })
        .await;
    let mut saw_newer = false;
    let mut saw_done = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !(saw_newer && saw_done) {
            match events.recv().await {
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation: 1,
                    messages,
                    ..
                }) if room_id == room_a && messages.iter().any(|m| m.body == "newer in a") => {
                    saw_newer = true;
                }
                Some(MatrixEvent::PaginatedForwards {
                    generation: 1,
                    reached_end: true,
                }) => {
                    saw_done = true;
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("forward pagination worked on the restored detached slice");

    // An accepted jump drops `before_jump` on `drop_idle`...
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: b_old.to_owned(),
            thread_root: None,
            generation: 3,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    assert!(timelines.before_jump.is_some());
    timelines
        .drop_idle(crate::time::Instant::now() + super::IDLE_TIMELINE + Duration::from_secs(1));
    assert!(timelines.before_jump.is_none());

    // ...and drops it immediately when the UI paginates the jump's generation.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_a.to_owned(),
            event_id: a_old.to_owned(),
            thread_root: None,
            generation: 4,
        })
        .await;
    let opened = tokio::time::timeout(Duration::from_secs(10), timelines.next_opened())
        .await
        .unwrap()
        .unwrap();
    timelines.on_opened(opened).await;
    assert!(timelines.before_jump.is_some());
    timelines
        .handle(MatrixCmd::Paginate {
            room_id: room_a.to_owned(),
            generation: 4,
        })
        .await;
    assert!(timelines.before_jump.is_none());
    drop(server);
}

/// A late cancel when no room was open stops the jump's forwarder and empties `shown`.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_cancel_with_no_room_open_stops_the_jumps_forwarder() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let room_a = "!a:localhost";
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([{
        "type": "m.room.message",
        "room_id": room_a,
        "event_id": "$a1:localhost",
        "sender": fake::ME,
        "origin_server_ts": 1_000,
        "content": { "msgtype": "m.text", "body": "in a" }
    }]);
    let server = fake::Server::start(json!({ "join": { room_a: joined_a } })).await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) = live_timelines_of(client, &LeftRooms::default());

    // Warm room A, then close the chat so no room is open.
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 1, "in a").await;
    timelines.handle(MatrixCmd::CloseRoom).await;
    assert!(timelines.active.is_none() && timelines.shown.is_empty());

    // Fast-path jump switches to room A under gen 2, then cancel arrives late.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_a.to_owned(),
            event_id: "$a1:localhost".to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 2, "in a").await;
    let jump_forwarder = timelines
        .forwarder
        .as_ref()
        .expect("jump forwarder running")
        .abort_handle();

    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert!(timelines.forwarder.is_none());
    assert!(timelines.active.is_none());
    assert!(timelines.before_jump.is_none());
    assert!(timelines.shown.is_empty());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !jump_forwarder.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("jump forwarder stopped");
    drop(server);
}

/// A cancel that arrives while the jump is still pending (or after a jump failed)
/// leaves the open room's forwarder running without restarting or resetting it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_in_time_and_a_cancel_after_failure_leave_the_open_room_alone() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use serde_json::json;

    let room_a = "!a:localhost";
    let room_b = "!b:localhost";
    let msg = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let mut joined_a = fake::joined(false, vec![]);
    joined_a["timeline"]["events"] = json!([msg(room_a, "$a1:localhost", 1_000, "in a")]);
    let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({
            "join": {
                room_a: joined_a,
                room_b: fake::joined(false, vec![]),
            }
        }),
        Box::new(move |request| {
            if request.path.ends_with("/sync") {
                if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                    return None;
                }
                let sync = json!({
                    "next_batch": "s2",
                    "rooms": {
                        "join": {
                            room_a: {
                                "timeline": { "events": [later_a], "limited": false }
                            }
                        }
                    }
                });
                return Some(fake::Reply::Json(sync.to_string()));
            }
            if request.path.contains("/event/") {
                // Hold `/event/` indefinitely so the jump stays pending.
                return Some(fake::Reply::Never);
            }
            None
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 1, "in a").await;
    let original = timelines
        .forwarder
        .as_ref()
        .expect("room A forwarder running")
        .abort_handle();

    // 1. Cancel arrives in time while `/event/` is still in flight.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: "$b1:localhost".to_owned(),
            thread_root: None,
            generation: 2,
        })
        .await;
    assert_eq!(timelines.pending_open_event_gen, Some(2));
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert!(timelines.pending_open_event_gen.is_none());
    assert!(!original.is_finished(), "original forwarder stayed running");
    assert_eq!(timelines.shown, [room_a]);

    // 2. Jump fails (`JumpFailed`), then a late cancel arrives for it.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: "!missing:localhost".to_owned(),
            event_id: "$x:localhost".to_owned(),
            thread_root: None,
            generation: 3,
        })
        .await;
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 3 })
        .await;
    assert!(!original.is_finished(), "original forwarder stayed running");
    assert_eq!(timelines.shown, [room_a]);

    // Drain queued events: we saw JumpFailed(3), and no TimelineReset was emitted.
    let mut saw_failed = false;
    while let Ok(event) = events.try_recv() {
        match event {
            MatrixEvent::JumpFailed { generation: 3, .. } => saw_failed = true,
            MatrixEvent::TimelineReset { .. } => {
                panic!("in-time / post-failure cancel must not reset the open room")
            }
            _ => {}
        }
    }
    assert!(saw_failed);

    // Live updates keep flowing on the original forwarder.
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_for_timeline(&mut events, room_a, 1, "later in a").await;
    drop(server);
}

/// Two jumps in a row that both switch before the UI cancels them still restore the
/// original room the UI never left.
#[tokio::test(flavor = "multi_thread")]
async fn chained_jumps_cancelled_late_restore_the_original_room() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::MatrixCmd;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let (room_a, room_b, room_c) = ("!a:localhost", "!b:localhost", "!c:localhost");
    let msg = |room: &str, id: &str, ts: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "room_id": room,
            "event_id": id,
            "sender": fake::ME,
            "origin_server_ts": ts,
            "content": { "msgtype": "m.text", "body": body }
        })
    };
    let joined = |room: &str, id: &str, body: &str| {
        let mut j = fake::joined(false, vec![]);
        j["timeline"]["events"] = json!([msg(room, id, 1_000, body)]);
        j
    };
    let later_a = msg(room_a, "$a2:localhost", 2_000, "later in a");
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        json!({
            "join": {
                room_a: joined(room_a, "$a1:localhost", "in a"),
                room_b: joined(room_b, "$b1:localhost", "in b"),
                room_c: joined(room_c, "$c1:localhost", "in c"),
            }
        }),
        Box::new(move |request| {
            if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                return None;
            }
            let sync = json!({
                "next_batch": "s2",
                "rooms": {
                    "join": {
                        room_a: {
                            "timeline": { "events": [later_a], "limited": false }
                        }
                    }
                }
            });
            Some(fake::Reply::Json(sync.to_string()))
        }),
    )
    .await;

    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    // Warm B and C, then open A (gen 3).
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_b.to_owned(),
            generation: 1,
        })
        .await;
    wait_for_timeline(&mut events, room_b, 1, "in b").await;
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_c.to_owned(),
            generation: 2,
        })
        .await;
    wait_for_timeline(&mut events, room_c, 2, "in c").await;
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room_a.to_owned(),
            generation: 3,
        })
        .await;
    wait_for_timeline(&mut events, room_a, 3, "in a").await;

    // Jump 1 (gen 4) switches to B; before the UI hears it, jump 2 cancels gen 4 and
    // asks for C (gen 5), which also switches fast; then the UI cancels gen 5 late.
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_b.to_owned(),
            event_id: "$b1:localhost".to_owned(),
            thread_root: None,
            generation: 4,
        })
        .await;
    wait_for_timeline(&mut events, room_b, 4, "in b").await;
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 4 })
        .await;
    let mid_forwarder = timelines
        .forwarder
        .as_ref()
        .expect("mid-restore forwarder running")
        .abort_handle();
    timelines
        .handle(MatrixCmd::OpenEvent {
            room_id: room_c.to_owned(),
            event_id: "$c1:localhost".to_owned(),
            thread_root: None,
            generation: 5,
        })
        .await;
    wait_for_timeline(&mut events, room_c, 5, "in c").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !mid_forwarder.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("superseded forwarder finished");
    while events.try_recv().is_ok() {}
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 5 })
        .await;

    assert_eq!(timelines.shown, [room_a]);
    wait_for_restored_timeline(&mut events, room_a, 3, "in a").await;
    client.sync_once(SyncSettings::default()).await.unwrap();
    wait_for_timeline(&mut events, room_a, 3, "later in a").await;
    drop(server);
}

/// A message of the stand-in server's rooms: `sender` said `body` in `room`;
/// `thread`: as a reply in the thread that starts at that event.
pub(in crate::matrix) fn said(
    room: &str,
    id: &str,
    sender: &str,
    body: &str,
    thread: Option<&str>,
) -> serde_json::Value {
    let mut content = serde_json::json!({ "msgtype": "m.text", "body": body });
    if let Some(root) = thread {
        content["m.relates_to"] = serde_json::json!({
            "rel_type": "m.thread", "event_id": root, "is_falling_back": true,
            "m.in_reply_to": { "event_id": root },
        });
    }
    serde_json::json!({
        "type": "m.room.message", "room_id": room, "event_id": id,
        "sender": sender, "origin_server_ts": 1_000, "content": content,
    })
}

/// The timelines of a client of a stand-in server whose one sync brings `rooms`
/// (as the `join` of a sync); and the server, to be kept while they are used.
pub(super) async fn opened_with(
    rooms: serde_json::Value,
) -> (
    crate::matrix::spaces::fake::Server,
    matrix_sdk::Client,
    super::Timelines,
    crate::matrix::MatrixEventRx,
    (
        tokio::sync::watch::Sender<super::IgnoredSet>,
        tokio::sync::watch::Sender<u64>,
    ),
) {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;

    let server = fake::Server::start(serde_json::json!({ "join": rooms })).await;
    let client = fake_client_with_cache(&server.url).await;
    let (timelines, events, watches) = live_timelines_of(client.clone(), &LeftRooms::default());
    (server, client, timelines, events, watches)
}

/// The first timeline of `room` under `generation` that `ready` accepts.
pub(in crate::matrix) async fn timeline_where(
    events: &mut crate::matrix::MatrixEventRx,
    room: &str,
    generation: u64,
    ready: impl Fn(&[crate::model::Message]) -> bool,
) -> Vec<crate::model::Message> {
    use crate::matrix::MatrixEvent;

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation: shown,
                    messages,
                    ..
                }) if room_id == room && shown == generation && ready(&messages) => {
                    return messages;
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("timed out waiting for the timeline")
}

pub(super) fn message_of<'a>(
    messages: &'a [crate::model::Message],
    event: &str,
) -> Option<&'a crate::model::Message> {
    use crate::model::ItemRef;
    messages
        .iter()
        .find(|message| message.item == Some(ItemRef::Event(event.to_owned())))
}

/// A request to verify says so in our words, and what became of it: where it is over
/// already, and as soon as it is over where it was open.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_to_verify_says_what_became_of_it() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;
    use matrix_sdk::config::SyncSettings;
    use serde_json::json;

    const ROOM: &str = "!chat:localhost";
    let bob = "@bob:localhost";
    let event = |kind: &str, id: &str, sender: &str, content: serde_json::Value| {
        json!({
            "type": kind, "room_id": ROOM, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let request = |id: &str, sender: &str, to: &str| {
        let content = json!({
            "msgtype": "m.key.verification.request", "from_device": "THEIRS", "to": to,
            "body": "your client does not support in-chat key verification",
            "methods": ["m.sas.v1"],
        });
        event("m.room.message", id, sender, content)
    };
    let step = |kind: &str, id: &str, sender: &str, of: &str, code: Option<&str>| {
        let mut content = json!({
            "m.relates_to": { "rel_type": "m.reference", "event_id": of },
        });
        if let Some(code) = code {
            content["code"] = code.into();
            content["reason"] = "".into();
        }
        let kind = format!("m.key.verification.{kind}");
        event(&kind, id, sender, content)
    };
    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = json!([
        request("$first:localhost", bob, fake::ME),
        step("done", "$1:localhost", bob, "$first:localhost", None),
        step("done", "$2:localhost", fake::ME, "$first:localhost", None),
        request("$second:localhost", fake::ME, bob),
    ]);
    let mut later = fake::joined(false, vec![]);
    later["timeline"]["events"] = json!([step(
        "cancel",
        "$3:localhost",
        bob,
        "$second:localhost",
        Some("m.mismatched_sas")
    )]);
    let later = json!({ "next_batch": "s2", "rooms": { "join": { ROOM: later } } }).to_string();
    let server = fake::Server::answering(
        json!({ "join": { ROOM: chat } }),
        Box::new(move |request| {
            (request.path.ends_with("/sync") && request.query.contains("since=s1"))
                .then(|| fake::Reply::Json(later.clone()))
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (events, mut received) = crate::matrix::matrix_event_channel();
    let (_ignored, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
    let (_refresh, refresh) = tokio::sync::watch::channel(0u64);
    let mut timelines = super::Timelines::new(
        client.clone(),
        events,
        ignored,
        refresh,
        crate::matrix::people::OwnRoomNames::default(),
        crate::matrix::left::LeftRooms::default(),
    );
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    let bodies = |messages: &[crate::model::Message]| -> Vec<String> {
        messages
            .iter()
            .filter(|message| message.event_id().is_some())
            .map(|message| message.body.clone())
            .collect()
    };
    let shown = |first: &str, second: &str| {
        let wanted = [first.to_owned(), second.to_owned()];
        move |messages: &[crate::model::Message]| bodies(messages) == wanted
    };
    let completed = "Asked to verify · completed";
    let open = shown(completed, "Asked to verify");
    timeline_where(&mut received, ROOM, 1, open).await;
    let settings = SyncSettings::default().token("s1");
    client.sync_once(settings).await.unwrap();
    let over = shown(completed, "Asked to verify · ⚠ the emoji did not match");
    timeline_where(&mut received, ROOM, 1, over).await;
    drop(server);
}

/// What ends requests in other rooms, however much of it, does not touch the open room,
/// and what ends its own is not lost among it.
#[tokio::test(flavor = "multi_thread")]
async fn what_ends_a_request_is_heard_in_its_own_room_and_among_much_else() {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::config::SyncSettings;
    use serde_json::{Value, json};

    const ROOM: &str = "!chat:localhost";
    let (bob, eve) = ("@bob:localhost", "@eve:localhost");
    let event = |room: &str, kind: &str, id: String, sender: &str, content: Value| {
        json!({
            "type": kind, "room_id": room, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let step = |room: &str, kind: &str, id: String, sender: &str| {
        let content = json!({
            "code": "m.mismatched_sas", "reason": "",
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$asked:localhost" },
        });
        let kind = format!("m.key.verification.{kind}");
        event(room, &kind, id, sender, content)
    };
    let with = |events: Vec<Value>| {
        let mut chat = fake::joined(false, vec![]);
        chat["timeline"]["events"] = events.into();
        chat
    };
    let asked = json!({
        "msgtype": "m.key.verification.request", "from_device": "THEIRS", "to": fake::ME,
        "body": "", "methods": ["m.sas.v1"],
    });
    let asked = event(
        ROOM,
        "m.room.message",
        "$asked:localhost".into(),
        bob,
        asked,
    );
    let elsewhere = |batch: u32| {
        let rooms = (0..60).map(|n| {
            let room = format!("!other{n}:localhost");
            let end = step(&room, "cancel", format!("$end{batch}.{n}:localhost"), bob);
            (room, with(vec![end]))
        });
        rooms.collect::<serde_json::Map<_, _>>()
    };
    // First the other rooms alone, then all of them with the open one.
    let others = elsewhere(1);
    let mut all = elsewhere(2);
    let mut said = vec![step(ROOM, "cancel", "$over:localhost".into(), bob)];
    said.extend((0..300).map(|n| step(ROOM, "done", format!("$eve{n}:localhost"), eve)));
    all.insert(ROOM.to_owned(), with(said));
    let answer = |next: &str, rooms: serde_json::Map<String, Value>| {
        json!({ "next_batch": next, "rooms": { "join": rooms } }).to_string()
    };
    let (others, all) = (answer("s2", others), answer("s3", all));
    let server = fake::Server::answering(
        json!({ "join": { ROOM: with(vec![asked]) } }),
        Box::new(move |request| {
            let since =
                |token: &str| request.path.ends_with("/sync") && request.query.contains(token);
            if since("since=s1") {
                Some(fake::Reply::Json(others.clone()))
            } else {
                since("since=s2").then(|| fake::Reply::Json(all.clone()))
            }
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let left = crate::matrix::left::LeftRooms::default();
    let (mut timelines, mut events, _watches) = live_timelines_of(client.clone(), &left);
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    let says = |words: &'static str| {
        move |messages: &[crate::model::Message]| {
            message_of(messages, "$asked:localhost").is_some_and(|m| m.body == words)
        }
    };
    timeline_where(&mut events, ROOM, 1, says("Asked to verify")).await;
    // What opening the room brings settles.
    let quiet = Duration::from_millis(1500);
    while let Ok(Some(_)) = tokio::time::timeout(quiet, events.recv()).await {}

    let sync = |since: &str| client.sync_once(SyncSettings::default().token(since));
    sync("s1").await.unwrap();
    while let Ok(event) = tokio::time::timeout(quiet, events.recv()).await {
        let event = event.expect("the worker stopped");
        assert!(
            !matches!(event, MatrixEvent::Timeline { .. }),
            "the open room was sent again for the others"
        );
    }
    sync("s2").await.unwrap();
    let warned = says("Asked to verify · ⚠ the emoji did not match");
    timeline_where(&mut events, ROOM, 1, warned).await;
    drop(server);
}

/// The timeline is there before the store has said what became of its requests, however
/// many there are, and says it as soon as that is known.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_with_many_requests_to_verify_does_not_wait_for_the_store() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::asked::SLOW;
    use crate::matrix::spaces::fake;
    use serde_json::json;

    let bob = "@bob:localhost";
    let event = |kind: &str, id: String, sender: &str, content: serde_json::Value| {
        json!({
            "type": kind, "room_id": SLOW, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": content,
        })
    };
    let mut said = Vec::new();
    for n in 0..8 {
        let id = format!("$asked{n}:localhost");
        let content = json!({
            "msgtype": "m.key.verification.request", "from_device": "THEIRS",
            "to": fake::ME, "body": "", "methods": ["m.sas.v1"],
        });
        said.push(event("m.room.message", id.clone(), bob, content));
        let content = json!({
            "code": "m.mismatched_sas", "reason": "",
            "m.relates_to": { "rel_type": "m.reference", "event_id": id },
        });
        let id = format!("$over{n}:localhost");
        said.push(event("m.key.verification.cancel", id, bob, content));
    }
    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = said.into();
    let (_server, _client, mut timelines, mut events, _watches) =
        opened_with(json!({ SLOW: chat })).await;
    let opened = std::time::Instant::now();
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: SLOW.to_owned(),
            generation: 1,
        })
        .await;
    let saying = |messages: &[crate::model::Message], words: &str| {
        let said = messages.iter().filter(|message| message.body == words);
        said.count()
    };
    let there = |messages: &[crate::model::Message]| {
        messages.iter().filter(|m| m.event_id().is_some()).count() == 8
    };
    let first = timeline_where(&mut events, SLOW, 1, there).await;
    let waited = opened.elapsed();
    assert_eq!(saying(&first, "Asked to verify"), 8);
    // The store takes half a second for each of them.
    assert!(waited < Duration::from_secs(2), "{waited:?}");
    let warned = "Asked to verify · ⚠ the emoji did not match";
    let all = |messages: &[crate::model::Message]| saying(messages, warned) == 8;
    timeline_where(&mut events, SLOW, 1, all).await;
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
    let kept_key = super::threads::key(kept, None);
    let shown_key = super::threads::key(shown, None);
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

/// A jump cancelled after it took over goes back to the view before it, unless that
/// cannot be opened again (here: its room is gone). Then the UI is told of a reset
/// all the same: a page it asked for may have been the one stopped for the jump, and
/// it would wait for that page's answer for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_view_that_cannot_come_back_after_a_jump_is_told_of_a_reset() {
    use crate::matrix::{MatrixCmd, MatrixEvent};

    let (server, _client, mut timelines, mut events, _watches) =
        opened_with(serde_json::json!({})).await;
    let gone = "!gone:localhost";
    let earlier = super::Paging::spawn(
        timelines.events.clone(),
        std::future::pending::<MatrixEvent>(),
    );
    let earlier_ended = earlier.task.abort_handle();
    timelines.paginator = Some((1, earlier));
    timelines.before_jump = Some(super::BeforeJump {
        jump_generation: 2,
        previous: Some(super::ActiveStream {
            room_id: gone.to_owned(),
            thread: None,
            generation: 1,
            kind: super::StreamKind::Live,
        }),
        at: crate::time::Instant::now(),
    });
    timelines
        .handle(MatrixCmd::CancelOpenEvent { generation: 2 })
        .await;
    assert!(timelines.paginator.is_none());
    let told = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(
            event,
            MatrixEvent::TimelineReset { room_id, generation: 1 } if room_id == gone
        )
    });
    assert!(told, "the view before the jump is told of a reset");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !earlier_ended.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the page of the view before the jump was stopped");
    drop(server);
}

/// The newest reply of a thread that an ignored user wrote is not previewed under
/// the thread's first message, and does not make the thread unread (the number of
/// replies still counts it: the summary is the server's).
#[tokio::test(flavor = "multi_thread")]
async fn an_ignored_users_reply_neither_shows_nor_marks_a_thread_unread() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;

    let room = "!threads:localhost";
    let (bob, mallory) = ("@bob:localhost", "@mallory:localhost");
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = serde_json::json!([
        said(room, "$root1:localhost", bob, "first thread", None),
        said(room, "$root2:localhost", bob, "second thread", None),
        said(
            room,
            "$r1:localhost",
            bob,
            "bob answers",
            Some("$root1:localhost")
        ),
        said(
            room,
            "$r2:localhost",
            mallory,
            "mallory answers",
            Some("$root2:localhost")
        ),
    ]);
    let (server, _client, mut timelines, mut events, (ignored_tx, _own)) =
        opened_with(serde_json::json!({ room: joined })).await;
    ignored_tx.send_replace(std::sync::Arc::new(
        [matrix_sdk::ruma::OwnedUserId::try_from(mallory).unwrap()].into(),
    ));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_owned(),
            generation: 1,
        })
        .await;
    // Once the other thread's newest reply is known, this one's is too.
    let messages = timeline_where(&mut events, room, 1, |messages| {
        let thread = |id| message_of(messages, id).and_then(|m| m.thread.as_ref());
        thread("$root1:localhost").is_some_and(|t| t.latest.is_some())
            && thread("$root2:localhost").is_some()
    })
    .await;
    let first = message_of(&messages, "$root1:localhost").unwrap();
    let first = first.thread.as_ref().unwrap();
    assert!(first.unread, "nothing of the first thread was read");
    let second = message_of(&messages, "$root2:localhost").unwrap();
    let second = second.thread.as_ref().unwrap();
    assert_eq!(second.replies, 1);
    assert_eq!(second.latest, None, "no preview of what mallory wrote");
    assert!(!second.unread, "mallory's reply does not make it unread");
    drop(server);
}

/// A stand-in server's room `room_id` with a thread at each of `roots`, each with
/// one reply by bob (`$reply<n>`), and `receipts` (an `m.receipt` content) if any;
/// and the room's timeline once each thread's newest reply is known.
async fn with_threads(
    room_id: &str,
    roots: &[&str],
    receipts: Option<serde_json::Value>,
) -> (
    crate::matrix::spaces::fake::Server,
    matrix_sdk::Room,
    matrix_sdk_ui::eyeball_im::Vector<std::sync::Arc<matrix_sdk_ui::timeline::TimelineItem>>,
) {
    use crate::matrix::spaces::fake;
    use matrix_sdk_ui::timeline::TimelineDetails;

    let bob = "@bob:localhost";
    let mut events = Vec::new();
    for (n, root) in roots.iter().enumerate() {
        events.push(said(room_id, root, bob, "a thread", None));
        let reply = format!("$reply{n}:localhost");
        events.push(said(room_id, &reply, bob, "an answer", Some(root)));
    }
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] = serde_json::Value::Array(events);
    if let Some(content) = receipts {
        joined["ephemeral"] =
            serde_json::json!({ "events": [{ "type": "m.receipt", "content": content }] });
    }
    let (server, client, _timelines, _events, _watches) =
        opened_with(serde_json::json!({ room_id: joined })).await;
    let room = client
        .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
        .unwrap();
    let timeline = super::room_timeline(&room).await.unwrap();
    // Each thread's newest reply known.
    let items = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let items = timeline.items().await;
            let known = items
                .iter()
                .filter_map(|item| item.as_event()?.content().thread_summary())
                .filter(|summary| matches!(summary.latest_event, TimelineDetails::Ready(_)))
                .count();
            if known == roots.len() {
                return items;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the threads' newest replies are known");
    (server, room, items)
}

/// The receipts of the user's loaded from the store in the room `room_id` so far.
fn receipt_loads(room_id: &str) -> usize {
    super::threads::RECEIPT_LOADS
        .lock()
        .unwrap()
        .get(room_id)
        .copied()
        .unwrap_or(0)
}

/// Which threads have unread replies is looked at on every change of the room's
/// timeline. The user's receipts for the whole room (as clients without threads send
/// them) are the same for every thread: loaded once per look, besides each thread's.
#[tokio::test(flavor = "multi_thread")]
async fn the_room_wide_receipts_are_loaded_once_for_all_threads() {
    let room_id = "!counted:localhost";
    let roots = ["$t1:localhost", "$t2:localhost", "$t3:localhost"];
    let (server, room, items) = with_threads(room_id, &roots, None).await;
    let before = receipt_loads(room_id);
    let unread = super::threads::unread(
        &room,
        &items,
        &Default::default(),
        &Default::default(),
        &mut Default::default(),
    )
    .await;
    assert_eq!(unread.len(), roots.len(), "no thread was read");
    // Read and private receipts: of each thread, and once of the whole room.
    assert_eq!(receipt_loads(room_id) - before, 2 * roots.len() + 2);
    drop(server);
}

/// A thread found read stays read until a newer reply comes: the next look at the
/// timeline (as on its next change) loads no receipt for it. One not read is looked
/// at again, since it may be read elsewhere meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_found_read_is_not_looked_up_again() {
    use crate::matrix::spaces::fake::ME;

    let room_id = "!remembered:localhost";
    let roots = ["$t1:localhost", "$t2:localhost", "$t3:localhost"];
    // The first two threads read up to their reply, in each thread; not the third.
    let receipts = serde_json::json!({
        "$reply0:localhost": { "m.read": { ME: { "ts": 2_000, "thread_id": roots[0] } } },
        "$reply1:localhost": { "m.read": { ME: { "ts": 2_000, "thread_id": roots[1] } } },
    });
    let (server, room, items) = with_threads(room_id, &roots, Some(receipts)).await;
    let mut known = super::threads::ReadThreads::default();
    let look = async |known: &mut super::threads::ReadThreads| {
        let before = receipt_loads(room_id);
        let unread = super::threads::unread(
            &room,
            &items,
            &Default::default(),
            &Default::default(),
            known,
        )
        .await;
        assert_eq!(
            unread,
            std::collections::HashSet::from([roots[2].to_owned()])
        );
        receipt_loads(room_id) - before
    };
    // The read ones: their thread's read receipt each. The third: both of its
    // thread's and both of the whole room's.
    assert_eq!(look(&mut known).await, 2 + 2 + 2);
    // Again: only the third.
    assert_eq!(look(&mut known).await, 2 + 2);
    // Without what the last look found, all of it again.
    assert_eq!(
        look(&mut super::threads::ReadThreads::default()).await,
        2 + 2 + 2
    );
    drop(server);
}

/// Who has read a message: not someone ignored.
#[tokio::test(flavor = "multi_thread")]
async fn an_ignored_users_read_receipt_is_not_shown() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;

    let room = "!receipts:localhost";
    let (bob, carol, mallory) = ("@bob:localhost", "@carol:localhost", "@mallory:localhost");
    let mut joined = fake::joined(false, vec![]);
    joined["timeline"]["events"] =
        serde_json::json!([said(room, "$read:localhost", bob, "read by some", None)]);
    joined["ephemeral"] = serde_json::json!({ "events": [{
        "type": "m.receipt",
        "content": { "$read:localhost": { "m.read": {
            carol: { "ts": 2_000 },
            mallory: { "ts": 2_000 },
        } } },
    }] });
    let (server, _client, mut timelines, mut events, (ignored_tx, _own)) =
        opened_with(serde_json::json!({ room: joined })).await;
    ignored_tx.send_replace(std::sync::Arc::new(
        [matrix_sdk::ruma::OwnedUserId::try_from(mallory).unwrap()].into(),
    ));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_owned(),
            generation: 1,
        })
        .await;
    let messages = timeline_where(&mut events, room, 1, |messages| {
        message_of(messages, "$read:localhost").is_some_and(|m| m.read_by.total > 0)
    })
    .await;
    let read_by = &message_of(&messages, "$read:localhost").unwrap().read_by;
    let names: Vec<&str> = read_by.readers.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["carol"]);
    assert_eq!(read_by.total, 1);
    drop(server);
}

/// A deleted message says who deleted it and why: what the stored copy of the event
/// says in `unsigned.redacted_because`. The reason is made safe for one line and
/// bounded, a blank one is none; a moderator is named from the member list, though no
/// receipt changed; a deletion of ours on its way is ours. The body stays "Message
/// deleted".
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_message_says_who_deleted_it_and_why() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::spaces::fake;
    use crate::model::{DeletedBy, Deletion, ItemRef, MsgKind};
    use serde_json::json;

    let room = "!deleted:localhost";
    let (bob, carol) = ("@bob:localhost", "@carol:localhost");
    let deleted = |id: &str, sender: &str, by: Option<&str>, reason: Option<&str>| {
        let mut because = json!({
            "type": "m.room.redaction", "room_id": room, "event_id": format!("{id}-r"),
            "origin_server_ts": 2_000, "redacts": id, "content": {},
        });
        if let Some(by) = by {
            because["sender"] = by.into();
        }
        if let Some(reason) = reason {
            because["content"]["reason"] = reason.into();
        }
        json!({
            "type": "m.room.message", "room_id": room, "event_id": id, "sender": sender,
            "origin_server_ts": 1_000, "content": {},
            "unsigned": { "redacted_because": because },
        })
    };
    let long = "x".repeat(2_000);
    let mut carol_joined = fake::state(
        "m.room.member",
        carol,
        json!({ "membership": "join", "displayname": "Carol M." }),
    );
    carol_joined["sender"] = carol.into();
    // A member without a display name goes by the first part of the ID.
    let dave = "@dave:localhost";
    let mut dave_joined = fake::state("m.room.member", dave, json!({ "membership": "join" }));
    dave_joined["sender"] = dave.into();
    let mut joined = fake::joined(false, vec![carol_joined, dave_joined]);
    joined["timeline"]["events"] = json!([
        deleted(
            "$escape:localhost",
            bob,
            Some(bob),
            Some("\u{1b}[31mred\nline")
        ),
        deleted("$long:localhost", bob, Some(bob), Some(&long)),
        deleted("$blank:localhost", bob, Some(bob), Some(" \u{200b}\n\t ")),
        deleted("$carol:localhost", bob, Some(carol), Some("spam  link")),
        deleted("$dave:localhost", bob, Some(dave), None),
        deleted("$us:localhost", bob, Some(fake::ME), None),
        deleted("$own:localhost", fake::ME, Some(fake::ME), Some("typo")),
        deleted("$unknown:localhost", bob, None, Some("no sender")),
        said(room, "$pending:localhost", bob, "to be deleted", None),
    ]);
    // Our deletion goes out and is never answered: it stays on its way.
    let server = fake::Server::answering(
        json!({ "join": { room: joined } }),
        Box::new(|request| {
            request
                .path
                .contains("/redact/")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &crate::matrix::left::LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: room.to_owned(),
            generation: 1,
        })
        .await;
    let deletion = |messages: &[crate::model::Message], id: &str| {
        let message = message_of(messages, id).unwrap_or_else(|| panic!("no {id}"));
        assert_eq!(message.kind, MsgKind::Redacted, "{id}");
        assert_eq!(message.body, "Message deleted", "{id}");
        message
            .deleted
            .clone()
            .unwrap_or_else(|| panic!("{id} not deleted"))
    };
    let named = |messages: &[crate::model::Message], id: &str, wanted: &str| {
        message_of(messages, id).is_some_and(|message| {
            matches!(&message.deleted, Some(Deletion { by: DeletedBy::Other { name, .. }, .. })
                if name == wanted)
        })
    };
    let messages = timeline_where(&mut events, room, 1, |messages| {
        named(messages, "$carol:localhost", "Carol M.")
            && named(messages, "$dave:localhost", "dave")
    })
    .await;

    // No escape character, no line break: the rest of the sequence is plain text.
    let escape = deletion(&messages, "$escape:localhost");
    let reason = escape.reason.as_deref().unwrap();
    assert!(
        !reason.contains('\u{1b}') && !reason.contains('\n'),
        "{reason:?}"
    );
    assert_eq!(reason, "[31mred line");
    assert_eq!(escape.by, DeletedBy::Sender);
    let long = deletion(&messages, "$long:localhost").reason.unwrap();
    assert_eq!(crate::text::width(&long), Deletion::REASON_MAX);
    assert!(long.starts_with("xxx") && long.ends_with('…'));
    assert_eq!(deletion(&messages, "$blank:localhost").reason, None);
    assert_eq!(
        deletion(&messages, "$carol:localhost"),
        Deletion {
            reason: Some("spam link".into()),
            by: DeletedBy::Other {
                user_id: carol.into(),
                name: "Carol M.".into()
            },
        }
    );
    let us = deletion(&messages, "$us:localhost");
    assert_eq!((us.reason, us.by), (None, DeletedBy::Us));
    // Our own message, deleted by us: by its sender.
    assert_eq!(deletion(&messages, "$own:localhost").by, DeletedBy::Sender);
    // Where the server does not say who: as by the sender.
    let unknown = deletion(&messages, "$unknown:localhost");
    assert_eq!(unknown.reason.as_deref(), Some("no sender"));
    assert_eq!(unknown.by, DeletedBy::Sender);

    // Our deletion of bob's message, on its way.
    timelines
        .handle(MatrixCmd::Redact {
            room_id: room.to_owned(),
            item: ItemRef::Event("$pending:localhost".into()),
            reason: Some("off topic".into()),
        })
        .await;
    let messages = timeline_where(&mut events, room, 1, |messages| {
        message_of(messages, "$pending:localhost")
            .is_some_and(|message| message.kind == MsgKind::Redacted)
    })
    .await;
    assert_eq!(
        deletion(&messages, "$pending:localhost"),
        Deletion {
            reason: Some("off topic".into()),
            by: DeletedBy::Us,
        }
    );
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
        waited >= super::ACTIONS_WAIT,
        "gave a change no time: {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(2),
        "waited too long: {waited:?}"
    );
    timelines.stop().await;
}

/// Alice logs in, fetches room members, mentions Bob, and Bob receives the event with
/// `m.mentions` containing Bob's user id.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn alice_mentioning_bob_delivers_m_mentions() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());

    let root = std::env::temp_dir().join(format!("matrix-rat-mention-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: "alice".to_owned(),
        password: "alicepass".to_owned().into(),
    });

    let bob = matrix_sdk::Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat mention test")
        .send()
        .await
        .unwrap();
    bob.sync_once(SyncSettings::default()).await.unwrap();
    let bob_id = bob.user_id().unwrap().to_owned();
    let bob_sync = tokio::spawn({
        let bob = bob.clone();
        async move {
            let _ = bob.sync(SyncSettings::default()).await;
        }
    });

    // Wait until Alice's worker reports a joined room that Bob is already in (preferring
    // unencrypted so history queries avoid undecryptable old events; falls back if needed).
    let bob_room = tokio::time::timeout(Duration::from_secs(60), async {
        let mut fallback = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => {
                    for listed in rooms.into_iter().filter(|r| !r.is_pending()) {
                        let Ok(room_id) = <&matrix_sdk::ruma::RoomId>::try_from(listed.id.as_str())
                        else {
                            continue;
                        };
                        let joined = if let Some(room) = bob.get_room(room_id)
                            && room.state() == matrix_sdk::RoomState::Joined
                        {
                            Some(room)
                        } else {
                            bob.join_room_by_id(room_id).await.ok()
                        };
                        if let Some(room) = joined {
                            if !room.encryption_state().is_encrypted() {
                                return room;
                            }
                            fallback.get_or_insert(room);
                        }
                    }
                }
                _ => {}
            }
            if let Some(room) = fallback.take()
                && events.is_empty()
            {
                return room;
            }
        }
    })
    .await
    .expect("timed out finding a shared room between alice and bob");
    let room_id = bob_room.room_id().to_string();

    // Alice asks for the members and opens the room, in the order the UI does it
    // when switching rooms: opening must not stop the list from being loaded.
    handle.send(MatrixCmd::FetchMembers {
        room_id: room_id.clone(),
    });
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    // A list can come without Bob: his join may not have reached Alice's store yet
    // when her members already count as synced (since 1.7 the background own-member
    // fetches of a fresh login run after the first room list, while Bob joins). Then
    // she asks again, as opening the room again would; never on a timer, so a first
    // request that brings no list at all (what this test guards) still fails.
    let mut lists_without_bob = 0_u32;
    let bob_member = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                    panic!("worker error: {err}")
                }
                MatrixEvent::RoomMembers {
                    room_id: ev_room,
                    members,
                    ..
                } if ev_room == room_id => {
                    if let Some(found) = members.into_iter().find(|m| m.user_id == bob_id.as_str())
                    {
                        return found;
                    }
                    lists_without_bob += 1;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    handle.send(MatrixCmd::FetchMembers {
                        room_id: room_id.clone(),
                    });
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out waiting for Bob in RoomMembers ({lists_without_bob} lists without him)")
    });

    // Send a message using the mention completion mark and verify Bob receives m.mentions.
    let needle = format!("mention-check-{}", std::process::id());
    let text = format!("{needle} {}", bob_member.display_name);
    let expected_uid = bob_member.user_id.clone();
    let outgoing = parse_with_mentions(
        &text,
        &[MentionMark::user(
            bob_member.display_name,
            bob_member.user_id,
        )],
        false,
    );
    handle.send(MatrixCmd::Send {
        send: 0,
        room_id: room_id.clone(),
        message: outgoing,
        reply_to: None,
    });

    // Confirm Alice's worker sees the sent event on the timeline before polling Bob.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                    panic!("send failed: {err}")
                }
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    messages,
                    ..
                } if ev_room == room_id
                    && messages.iter().any(|m| {
                        m.body.contains(&needle)
                            && matches!(m.item, Some(crate::model::ItemRef::Event(_)))
                    }) =>
                {
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for Alice send confirmation");

    let received = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let page = bob_room
                .messages(matrix_sdk::room::MessagesOptions::backward())
                .await
                .unwrap();
            for event in page.chunk {
                let Ok(matrix_sdk::ruma::events::AnySyncTimelineEvent::MessageLike(
                    matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomMessage(
                        matrix_sdk::ruma::events::SyncMessageLikeEvent::Original(ev),
                    ),
                )) = event.raw().deserialize()
                else {
                    continue;
                };
                if let matrix_sdk::ruma::events::room::message::MessageType::Text(t) =
                    &ev.content.msgtype
                    && t.body.contains(&needle)
                {
                    let formatted = t.formatted.as_ref().map(|f| f.body.as_str()).unwrap_or("");
                    assert!(formatted.contains(&expected_uid), "formatted: {formatted}");
                    return ev.content.mentions;
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("timed out waiting for Bob to receive mention");
    let mentions = received.expect("message should carry m.mentions");
    assert!(mentions.user_ids.contains(&bob_id));

    bob_sync.abort();
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn alice_jumps_to_unloaded_message_across_more_than_60_events() {
    use matrix_sdk::Client;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use std::time::Duration;

    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let user = std::env::var("MATRIX_RAT_TEST_USER").unwrap_or_else(|_| "alice".to_owned());
    let password =
        std::env::var("MATRIX_RAT_TEST_PASSWORD").unwrap_or_else(|_| "alicepass".to_owned());

    let setup = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("build temp client");
    setup
        .matrix_auth()
        .login_username(&user, &password)
        .await
        .expect("login temp client");
    let created = setup
        .create_room(CreateRoom::new())
        .await
        .expect("create room");
    let room_id = created.room_id().to_string();

    let mut first_event_id = None;
    for i in 0..65 {
        let sent = created
            .send(RoomMessageEventContent::text_plain(format!("msg-{i:03}")))
            .await
            .expect("send message");
        if i == 0 {
            first_event_id = Some(sent.response.event_id.to_string());
        }
    }
    let first_event_id = first_event_id.expect("recorded msg-000 event id");
    let _ = setup.matrix_auth().logout().await;

    let root = std::env::temp_dir().join(format!("matrix-rat-jump-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username: user,
        password: password.into(),
    });

    tokio::time::timeout(Duration::from_secs(30), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker event") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Sync(crate::matrix::SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(list) if list.iter().any(|r| r.id == room_id) => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for sync and room list");

    // Open the room normally: initial live slice contains msg-064 and omits msg-000.
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 1,
                    messages,
                    detached: None,
                    ..
                } if ev_room == room_id && messages.iter().any(|m| m.body == "msg-064") => {
                    assert!(
                        !messages.iter().any(|m| m.body == "msg-000"),
                        "initial live slice should not already hold msg-000"
                    );
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial live timeline");

    // Jump to msg-000 across >60 events via /context detached timeline.
    handle.send(MatrixCmd::OpenEvent {
        room_id: room_id.clone(),
        event_id: first_event_id.clone(),
        thread_root: None,
        generation: 2,
    });
    let initial_slice_len = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::JumpFailed { reason, .. } => panic!("jump failed: {reason}"),
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 2,
                    messages,
                    detached: Some(detached),
                    ..
                } if ev_room == room_id => {
                    assert_eq!(detached.target_event, first_event_id);
                    assert!(!detached.reached_end);
                    assert!(
                        messages.iter().any(|m| m.body == "msg-000"),
                        "detached slice should load target msg-000"
                    );
                    return messages.len();
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for detached event timeline");

    // Paginate forwards from the detached slice and observe growth.
    handle.send(MatrixCmd::PaginateForwards {
        room_id: room_id.clone(),
        generation: 2,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut saw_forward_ack = false;
        let mut latest_len = initial_slice_len;
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::PaginatedForwards { generation: 2, .. } => {
                    saw_forward_ack = true;
                }
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 2,
                    messages,
                    ..
                } if ev_room == room_id => {
                    latest_len = messages.len();
                }
                _ => {}
            }
            if saw_forward_ack && latest_len > initial_slice_len {
                return;
            }
        }
    })
    .await
    .expect("timed out waiting for forward growth in detached timeline");

    // Return to the live timeline for the room.
    handle.send(MatrixCmd::OpenRoom {
        room_id: room_id.clone(),
        generation: 3,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("worker event") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Timeline {
                    room_id: ev_room,
                    generation: 3,
                    messages,
                    detached: None,
                    ..
                } if ev_room == room_id && messages.iter().any(|m| m.body == "msg-064") => {
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out returning to live timeline");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Files whose send the session stops before the first is in the send queue (here
/// it waits for the server's upload limit, which never comes) are answered as not
/// sent, so that they and their caption go back to the composer. Before, the answer
/// never came: the files were neither sent nor given back.
#[tokio::test(flavor = "multi_thread")]
async fn files_stopped_before_the_send_queue_has_them_are_answered_as_not_sent() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!stopped:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            request
                .path
                .ends_with("/media/config")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let scratch = crate::upload::tests::Scratch::new("stopped-files");
    let path = scratch.file("notes.txt", b"notes");
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 4,
            room_id: ROOM.to_owned(),
            files: vec![path.into()],
            caption: Some(crate::format::parse("the caption")),
            reply_to: None,
            noted: Vec::new(),
        })
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The session ends (stopped, as after a logout: the timelines stay until the
    // worker lets go of them).
    timelines.stop().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::FilesNotSent { send, reason }) => return (send, reason),
                Some(MatrixEvent::FilesSent(_)) => panic!("the files were not sent"),
                Some(_) => {}
                None => panic!("no answer"),
            }
        }
    })
    .await
    .expect("files stopped half-way are answered");
    drop(timelines);
    assert_eq!(answer.0, 4);
    assert_eq!(answer.1, "The connection stopped before it was sent");
}

/// Files whose send the session stops after the first, with the caption, is in the
/// send queue: the files not reached yet are answered as not sent, from the second
/// on, so that they wait in the composer again. Before, the answer said that all of
/// them were sent.
#[tokio::test(flavor = "multi_thread")]
async fn files_stopped_after_the_first_is_queued_are_answered_as_partly_sent() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!partly:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    // The second file is made ready only once the test lets it: the session ends
    // while it waits.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let made = Arc::new(AtomicUsize::new(0));
    timelines.uploads.prepare_with(Arc::new({
        let made = Arc::clone(&made);
        move |file, metadata, limit, progress| {
            if made.fetch_add(1, Ordering::SeqCst) == 1 {
                let _ = held.lock().unwrap().recv();
            }
            super::super::upload::prepare(file, metadata, limit, progress)
        }
    }));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let files = ["one.txt", "two.txt", "three.txt"].map(in_memory).into();
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 5,
            room_id: ROOM.to_owned(),
            files,
            caption: Some(crate::format::parse("the caption")),
            reply_to: None,
            noted: Vec::new(),
        })
        .await;
    // The first is in the send queue once the second is being made ready.
    tokio::time::timeout(Duration::from_secs(10), async {
        while made.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the second file is made ready");
    // The session ends (stopped, as after a logout).
    timelines.stop().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::FilesPartlySent { send, from, reason }) => {
                    return (send, from, reason);
                }
                Some(MatrixEvent::FilesSent(_)) => panic!("not all of them were sent"),
                Some(MatrixEvent::FilesNotSent { .. }) => panic!("the first was sent"),
                Some(_) => {}
                None => panic!("no answer"),
            }
        }
    })
    .await
    .expect("files stopped part-way are answered");
    drop(timelines);
    let _ = release.send(());
    assert_eq!(
        answer,
        (5, 1, "The connection stopped before it was sent".to_owned())
    );
}

/// A send is stopped, as a crash stops it, just as the note of a file that had waited its
/// turn is being taken from the store. The app was not told of that file yet, so the
/// answer that is owed says how it went: one that went is not among those not sent, and
/// one that was refused still is. Its note is still there, for the app to know it by.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_stopped_as_the_note_of_a_file_goes_counts_that_file_once() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::matrix::big_upload::{WaitingFile, take_interrupted};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!noted:localhost";
    let names = ["one.txt", "two.txt", "three.txt"];
    let stopped = "The connection stopped before it was sent";
    let partly = |from: usize| MatrixEvent::FilesPartlySent {
        send: 7,
        from,
        reason: stopped.to_owned(),
    };
    let gone = MatrixEvent::FilesNotSent {
        send: 7,
        reason: "one.txt does not exist".to_owned(),
    };
    // The file whose note goes, whether it was refused, and the answer owed then.
    for (at, refused, owed) in [
        (1, false, partly(2)),
        (2, false, MatrixEvent::FilesSent(7)),
        (1, true, partly(1)),
        (0, true, gone),
    ] {
        let server = fake::Server::start(
            serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        )
        .await;
        let client = fake_client_with_cache(&server.url).await;
        let (mut timelines, mut events, _watches) =
            live_timelines_of(client.clone(), &LeftRooms::default());
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let made = Arc::new(AtomicUsize::new(0));
        timelines.uploads.prepare_with(Arc::new({
            let made = Arc::clone(&made);
            move |file, metadata, limit, progress| {
                if made.fetch_add(1, Ordering::SeqCst) == at {
                    let _ = held.lock().unwrap().recv();
                    if refused {
                        let why = format!("{} does not exist", names[at]);
                        return Err(crate::upload::NotReady::Reason(why));
                    }
                }
                super::super::upload::prepare(file, metadata, limit, progress)
            }
        }));
        let waiting = (101..).zip(names).map(|(upload, name)| WaitingFile {
            upload,
            name: name.to_owned(),
            size: 3,
        });
        let waiting = waiting.collect();
        timelines.big_uploads.note_waiting(ROOM, waiting).await;
        timelines
            .handle(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 7,
                room_id: ROOM.to_owned(),
                files: names.map(in_memory).into(),
                caption: None,
                reply_to: None,
                noted: vec![101, 102, 103],
            })
            .await;
        timelines.settle_builds().await;
        let reaches = |count: Arc<AtomicUsize>, most: usize| async move {
            let there = async {
                while count.load(Ordering::SeqCst) < most {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), there)
                .await
                .expect("the send goes on");
        };
        reaches(Arc::clone(&made), at + 1).await;
        // Each file before it is told of, and its note gone: the next one begun says so.
        let (notes, forgets) = timelines.big_uploads.hold_notes().await;
        let so_far = forgets.load(Ordering::SeqCst);
        release.send(()).unwrap();
        reaches(forgets, so_far + 1).await;
        // Nothing is told of it as long as the note is there.
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                MatrixEvent::FileOfSend { at, .. } => told.push(at),
                MatrixEvent::FilesSent(_)
                | MatrixEvent::FilesNotSent { .. }
                | MatrixEvent::FilesPartlySent { .. } => panic!("answered before a stop"),
                _ => {}
            }
        }
        drop(timelines);
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.expect("an answer") {
                    MatrixEvent::FileOfSend { at, .. } => told.push(at),
                    answer @ (MatrixEvent::FilesSent(_)
                    | MatrixEvent::FilesNotSent { .. }
                    | MatrixEvent::FilesPartlySent { .. }) => return answer,
                    _ => {}
                }
            }
        })
        .await
        .expect("a send that was stopped is answered");
        assert_eq!(told, (0..at).collect::<Vec<_>>(), "refused: {refused}");
        assert_eq!(saying(&answer), saying(&owed));
        drop(notes);
        let cut = take_interrupted(&client, &AtomicBool::default()).await.0;
        let cut: Vec<&str> = cut.iter().map(|cut| cut.name.as_str()).collect();
        assert_eq!(cut, names[at..]);
    }
}

/// What an answer on a send says, reasons and all, which its `Debug` output leaves out.
fn saying(answer: &crate::matrix::MatrixEvent) -> (u64, Option<usize>, Option<&str>) {
    use crate::matrix::MatrixEvent;

    match answer {
        MatrixEvent::FilesSent(send) => (*send, None, None),
        MatrixEvent::FilesPartlySent { send, from, reason } => (*send, Some(*from), Some(reason)),
        MatrixEvent::FilesNotSent { send, reason } => (*send, None, Some(reason)),
        _ => panic!("no answer on a send"),
    }
}

/// An app, signed in as the client of [`fake_client_with_cache`], with `room` open, and
/// what it asks of its worker.
pub(super) fn app_in(
    room: &str,
) -> (
    crate::app::App,
    tokio::sync::mpsc::UnboundedReceiver<crate::matrix::MatrixCmd>,
) {
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let (handle, asked) = MatrixHandle::for_test();
    let mut app = crate::app::App::new_in_scheme(
        &crate::config::Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: fake::ME.to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: room.to_owned(),
        name: "Alpha".to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: false,
        call_participants: 0,
        lineage: crate::replaced::Lineage::default(),
    }]));
    (app, asked)
}

/// Of three files sent together the second is gone by the time its turn comes: the
/// others go, with the caption, and the user is told which one did not and why. It is
/// back in the composer, and what was begun there meanwhile is as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_file_that_is_refused_is_named_and_back_in_the_composer() {
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!refused:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    let (mut app, mut asked) = app_in(ROOM);
    let scratch = crate::upload::tests::Scratch::new("refused-later");
    let paths = ["one.txt", "two.txt", "three.txt"].map(|name| scratch.file(name, b"notes"));
    let pasted = paths.each_ref().map(|path| path.display().to_string());
    let typed = |app: &mut crate::app::App, text: &str| {
        for c in text.chars() {
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )));
        }
    };
    app.on_event(InputEvent::Paste(pasted.join("\n")));
    assert_eq!(app.attachments().len(), 3);
    typed(&mut app, "the caption");
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(app.attachments().is_empty());
    std::fs::remove_file(&paths[1]).unwrap();
    while let Ok(command) = asked.try_recv() {
        if matches!(command, MatrixCmd::SendFiles { .. }) {
            timelines.handle(command).await;
        }
    }
    timelines.settle_builds().await;
    typed(&mut app, "something new");
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let event = events.recv().await.expect("an answer");
            let done = matches!(event, MatrixEvent::FilesSent(_));
            assert!(!matches!(event, MatrixEvent::FilesNotSent { .. }));
            app.on_matrix(event);
            if done {
                break;
            }
        }
    })
    .await
    .expect("an answer in time");
    timelines.stop().await;
    let back: Vec<&str> = app
        .attachments()
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(back, ["two.txt"]);
    let told = app.toast.as_ref().map_or("", |(text, _)| text.as_str());
    assert_eq!(told, "two.txt does not exist. It is back in the composer");
    assert_eq!(app.composer.text(), "something new");
}

/// With the setting on none of several files goes if one is a picture whose metadata
/// cannot be removed, wherever it stands among them: all of them and the caption come
/// back. Pictures that can be cleaned go clean, from the disk as from memory; with the
/// setting off all go as they are.
#[tokio::test(flavor = "multi_thread")]
async fn no_file_of_a_send_goes_if_a_picture_among_them_cannot_be_cleaned() {
    use std::sync::{Arc, Mutex};

    use matrix_sdk_ui::timeline::AttachmentSource;

    use crate::files::Source;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent, OutgoingFile};
    use crate::picture_metadata::Metadata;
    use crate::picture_metadata::tests::{full, heic, tells};

    const ROOM: &str = "!clean:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    // What is made ready goes into the send queue as it is.
    let ready = Arc::new(Mutex::new(Vec::new()));
    timelines.uploads.prepare_with(Arc::new({
        let ready = Arc::clone(&ready);
        move |file, metadata, limit, progress| {
            let made = super::super::upload::prepare(file, metadata, limit, progress);
            if let Ok((_, AttachmentSource::Data { bytes, .. }, ..)) = &made {
                ready.lock().unwrap().push(bytes.clone());
            }
            made
        }
    }));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;

    let scratch = crate::upload::tests::Scratch::new("metadata-send");
    let on_disk = |name: &str, bytes: &[u8]| OutgoingFile::from(scratch.file(name, bytes));
    let in_memory = |name: &str, bytes: &[u8]| {
        OutgoingFile::from(Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: bytes.into(),
            video: None,
            small: None,
        })
    };
    let photo = full(image::ImageFormat::Jpeg, 6);
    let refused = [
        vec![on_disk("IMG_1.heic", &heic())],
        vec![in_memory("IMG_1.heic", &heic())],
        vec![
            on_disk("photo.jpg", &photo),
            on_disk("notes.txt", b"notes"),
            on_disk("IMG_1.heic", &heic()),
        ],
        vec![
            in_memory("photo.jpg", &photo),
            in_memory("IMG_1.heic", &heic()),
            in_memory("notes.txt", b"notes"),
        ],
    ];
    let sends = refused.len() as u64;
    for (send, files) in (1..).zip(refused) {
        timelines
            .handle(MatrixCmd::SendFiles {
                send,
                room_id: ROOM.to_owned(),
                files,
                caption: Some(crate::format::parse("the caption")),
                reply_to: None,
                metadata: Metadata::Remove,
                noted: Vec::new(),
            })
            .await;
        let answer = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match events.recv().await.expect("an answer") {
                    MatrixEvent::FilesNotSent { send, reason } => return (send, reason),
                    MatrixEvent::FilesSent(_) => panic!("something was sent"),
                    MatrixEvent::FileOfSend { .. } => panic!("only a part was sent"),
                    _ => {}
                }
            }
        })
        .await
        .expect("an answer in time");
        let why = "Not sent, its metadata could not be removed: IMG_1.heic. Turn off \
                   Remove picture metadata to send it as it is";
        assert_eq!(answer, (send, why.to_owned()));
    }
    assert!(ready.lock().unwrap().is_empty());

    let clean = crate::picture_metadata::clean("photo.jpg", None, photo.clone()).unwrap();
    assert!(tells(&photo) && !tells(&clean));
    for (n, metadata, expected) in [(1, Metadata::Remove, &clean), (2, Metadata::Keep, &photo)] {
        timelines
            .handle(MatrixCmd::SendFiles {
                send: sends + n,
                room_id: ROOM.to_owned(),
                files: vec![
                    on_disk("photo.jpg", &photo),
                    in_memory("photo.jpg", &photo),
                    on_disk("notes.txt", b"notes"),
                ],
                caption: None,
                reply_to: None,
                metadata,
                noted: Vec::new(),
            })
            .await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match events.recv().await.expect("an answer") {
                    MatrixEvent::FilesSent(send) => return assert_eq!(send, sends + n),
                    MatrixEvent::FilesNotSent { reason, .. }
                    | MatrixEvent::FileOfSend {
                        result: Err(reason),
                        ..
                    } => panic!("{reason}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("an answer in time");
        let ready = std::mem::take(&mut *ready.lock().unwrap());
        assert!(ready == [&expected[..], &expected[..], b"notes"]);
    }
    timelines.stop().await;
}

/// A file for a send that is stopped while it is made ready. Not one from the disk: a
/// read held up takes one of the few there may be at a time, and stopped before it
/// began it counts as one of a hung mount. Both hold for all reads of the process, and
/// the files of a test that runs beside this one would be refused.
pub(in crate::matrix) fn in_memory(name: &str) -> crate::matrix::OutgoingFile {
    crate::upload::Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: name.as_bytes().into(),
        video: None,
        small: None,
    }
    .into()
}

/// Files that waited their turn behind a big upload, and now go on as a send, stay
/// noted as waiting until each reaches the send queue: the worker forgets each note
/// as its file gets there, and those left when the session ends meanwhile (the app
/// is told of those not sent; what it would say back reaches a worker that has left
/// the session). The next start tells of none of them: not the file that went, nor
/// those the app told of. A file still waiting stays noted. Before, the notes were
/// the app's to forget, too late at the end of a session: the next start told every
/// file of the send as not sent, the one that went too.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_waited_their_turn_are_not_told_as_not_sent_after_the_session_ends() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::matrix::big_upload::{WaitingFile, take_interrupted};
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    const ROOM: &str = "!waited:localhost";
    let server =
        fake::Server::start(serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }))
            .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    // The second file is made ready only once the test lets it: the session ends
    // while it waits.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let made = Arc::new(AtomicUsize::new(0));
    timelines.uploads.prepare_with(Arc::new({
        let made = Arc::clone(&made);
        move |file, metadata, limit, progress| {
            if made.fetch_add(1, Ordering::SeqCst) == 1 {
                let _ = held.lock().unwrap().recv();
            }
            super::super::upload::prepare(file, metadata, limit, progress)
        }
    }));
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let names = ["one.txt", "two.txt", "three.txt", "later.txt"];
    let waiting = names
        .iter()
        .zip(101..)
        .map(|(name, upload)| WaitingFile {
            upload,
            name: (*name).to_owned(),
            size: 3,
        })
        .collect();
    timelines.big_uploads.note_waiting(ROOM, waiting).await;
    let noted = |timelines: &super::Timelines| -> Vec<String> {
        timelines
            .big_uploads
            .noted()
            .into_iter()
            .map(|(_, name)| name)
            .collect()
    };
    assert_eq!(noted(&timelines), names);
    let files = names[..3].iter().map(|name| in_memory(name)).collect();
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 6,
            room_id: ROOM.to_owned(),
            files,
            caption: None,
            reply_to: None,
            noted: vec![101, 102, 103],
        })
        .await;
    // The first is in the send queue once the second is being made ready: no longer
    // noted as waiting.
    tokio::time::timeout(Duration::from_secs(10), async {
        while made.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the second file is made ready");
    assert_eq!(noted(&timelines), ["two.txt", "three.txt", "later.txt"]);
    // The session ends (stopped, as after a soft logout, which keeps the store).
    timelines.stop().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::FilesPartlySent { send, from, .. }) => return (send, from),
                Some(MatrixEvent::FilesSent(_)) => panic!("not all of them were sent"),
                Some(MatrixEvent::FilesNotSent { .. }) => panic!("the first was sent"),
                Some(_) => {}
                None => panic!("no answer"),
            }
        }
    })
    .await
    .expect("files stopped part-way are answered");
    assert_eq!(answer, (6, 1));
    drop(timelines);
    let _ = release.send(());
    let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
        .await
        .0
        .into_iter()
        .map(|cut| cut.name)
        .collect();
    assert_eq!(told, ["later.txt"]);
}

/// A big upload under way is noted in the store of the login, so that one a
/// closed or killed page cut off is told of at the next start, once. One sent, or
/// put away by the user, is not; one that failed stays noted until it is put away.
#[tokio::test(flavor = "multi_thread")]
async fn a_big_upload_cut_off_is_told_at_the_next_start_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    use crate::files::PickedFile;
    use crate::matrix::big_upload::take_interrupted;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{BigUploadCmd, BigUploadState, MatrixCmd, MatrixEvent};

    const ROOM: &str = "!big:localhost";
    // How the server takes the file: 0 takes it, 1 never answers, 2 refuses it.
    let taking = Arc::new(AtomicU8::new(0));
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new({
            let taking = Arc::clone(&taking);
            move |request| {
                let path = request.path.as_str();
                if request.method == "GET" && path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "no" }).to_string(),
                    ));
                }
                if path.ends_with("/media/config") {
                    return Some(fake::Reply::Json(
                        serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                    ));
                }
                if request.method != "POST" || !path.ends_with("/media/v3/upload") {
                    return None;
                }
                Some(match taking.load(Ordering::SeqCst) {
                    0 => fake::Reply::Json(
                        serde_json::json!({ "content_uri": "mxc://localhost/big" }).to_string(),
                    ),
                    1 => fake::Reply::Never,
                    _ => fake::Reply::Status(
                        403,
                        serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "no" }).to_string(),
                    ),
                })
            }
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    let start = |upload: u64, name: &str| {
        MatrixCmd::BigUpload(BigUploadCmd::Start {
            metadata: crate::picture_metadata::Metadata::Keep,
            upload,
            attempt: 1,
            room_id: ROOM.to_owned(),
            file: PickedFile::from_bytes(name, "application/pdf", vec![7; 1000]),
            caption: None,
            reply_to: None,
        })
    };
    // Waits for upload `upload` to be where `at` says.
    async fn until(
        events: &mut crate::matrix::MatrixEventRx,
        upload: u64,
        at: impl Fn(&BigUploadState) -> bool,
    ) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::BigUpload(update))
                        if update.upload == upload && at(&update.state) =>
                    {
                        return;
                    }
                    Some(_) => {}
                    None => panic!("no answer"),
                }
            }
        })
        .await
        .expect("the upload gets there");
    }

    // Sent.
    timelines.handle(start(1, "one.pdf")).await;
    until(&mut events, 1, |state| *state == BigUploadState::Sent).await;
    // Refused by the server, and not put away.
    taking.store(2, Ordering::SeqCst);
    timelines.handle(start(2, "two.pdf")).await;
    until(&mut events, 2, |state| {
        matches!(state, BigUploadState::Failed(_))
    })
    .await;
    // On its way, and cancelled.
    taking.store(1, Ordering::SeqCst);
    timelines.handle(start(3, "three.pdf")).await;
    until(&mut events, 3, |state| {
        matches!(state, BigUploadState::Uploading { .. })
    })
    .await;
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 3 }))
        .await;
    // Refused, then put away by the user (the app cancels it).
    taking.store(2, Ordering::SeqCst);
    timelines.handle(start(5, "five.pdf")).await;
    until(&mut events, 5, |state| {
        matches!(state, BigUploadState::Failed(_))
    })
    .await;
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 5 }))
        .await;
    // On its way when the session ends.
    taking.store(1, Ordering::SeqCst);
    timelines.handle(start(4, "four.pdf")).await;
    until(&mut events, 4, |state| {
        matches!(state, BigUploadState::Uploading { .. })
    })
    .await;
    drop(timelines);

    // The next start: what did not go, by room, name and size.
    let (told, more) = take_interrupted(&client, &std::sync::atomic::AtomicBool::default()).await;
    assert_eq!(more, 0);
    assert_eq!(
        told.iter()
            .map(|cut| (cut.room_id.as_str(), cut.name.as_str(), cut.size))
            .collect::<Vec<_>>(),
        [(ROOM, "two.pdf", 1000), (ROOM, "four.pdf", 1000)]
    );
    // Once the app has told of them, nothing more.
    let (answers, _) = crate::matrix::matrix_event_channel();
    crate::matrix::big_upload::BigUploads::new(client.clone(), answers)
        .told()
        .await;
    assert!(
        take_interrupted(&client, &std::sync::atomic::AtomicBool::default())
            .await
            .0
            .is_empty()
    );
}

/// A big upload is noted as under way before the worker takes its next command (a
/// cancel, say), under its file's own name only: one thread, so the upload's task
/// has not run yet when that is looked at. Before, its task noted it, which could
/// come after the cancel had removed the note, and the note stayed.
#[tokio::test]
async fn a_big_upload_is_noted_under_a_clean_name_before_it_starts() {
    use crate::files::PickedFile;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{BigUploadCmd, MatrixCmd};

    const ROOM: &str = "!noted:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            let path = request.path.as_str();
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "no" }).to_string(),
                ));
            }
            if path.ends_with("/media/config") {
                return Some(fake::Reply::Json(
                    serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                ));
            }
            (request.method == "POST" && path.ends_with("/media/v3/upload"))
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Start {
            metadata: crate::picture_metadata::Metadata::Keep,
            upload: 1,
            attempt: 1,
            room_id: ROOM.to_owned(),
            file: PickedFile::from_bytes(
                "../../dir/clip\u{7}.pdf",
                "application/pdf",
                vec![7; 1000],
            ),
            caption: None,
            reply_to: None,
        }))
        .await;
    assert_eq!(timelines.big_uploads.noted(), [(1, "clip.pdf".to_owned())]);
    timelines
        .handle(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }))
        .await;
    assert!(timelines.big_uploads.noted().is_empty());
    timelines.stop().await;
}

/// A file on its way shows in the room at once as ours and being sent, with how much
/// of it has gone (what the line under it is made from), and nothing of its message
/// goes out before the file is up. The stand-in server takes the upload and never
/// answers, so the file stays on its way for as long as the test looks.
/// (`upload::tests::files_are_sent_and_arrive` cannot ask this of a real server: a
/// small file can be up and its message sent between two looks at the room, and
/// the interface is only shown the room as it is at each look.)
#[tokio::test(flavor = "multi_thread")]
async fn a_file_on_its_way_shows_as_being_sent_with_how_much_has_gone() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use crate::model::{ItemRef, SendState};

    const ROOM: &str = "!upload:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            let path = request.path.as_str();
            // The room is not encrypted: sending asks before it sends.
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "not found" })
                        .to_string(),
                ));
            }
            if path.ends_with("/media/config") {
                return Some(fake::Reply::Json(
                    serde_json::json!({ "m.upload.size": 1_000_000 }).to_string(),
                ));
            }
            // The file is taken, and never answered for. (Not the keys, which are
            // uploaded too.)
            (request.method == "POST" && path.ends_with("/media/v3/upload"))
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());
    timelines
        .handle(MatrixCmd::OpenRoom {
            room_id: ROOM.to_owned(),
            generation: 1,
        })
        .await;
    timeline_where(&mut events, ROOM, 1, |_| true).await;

    // More than one piece of the SDK's (8 KiB each): it tells how far it is after each.
    let scratch = crate::upload::tests::Scratch::new("on-its-way");
    let path = scratch.file("notes.txt", &[b'n'; 20_000]);
    timelines
        .handle(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 7,
            room_id: ROOM.to_owned(),
            files: vec![path.into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        })
        .await;
    let is_ours =
        |m: &crate::model::Message| m.file.as_ref().is_some_and(|f| f.name == "notes.txt");
    // All of it went to the server, which has not answered: how it stays.
    let all_gone = |m: &crate::model::Message| {
        m.upload
            .is_some_and(|(sent, total)| total > 0 && sent == total)
    };
    let mut handed_on = false;
    let mut on_its_way = None;
    tokio::time::timeout(Duration::from_secs(15), async {
        while !handed_on || on_its_way.is_none() {
            match events.recv().await {
                // The file was read and handed to the send queue, which keeps it
                // from here on.
                Some(MatrixEvent::FilesSent(7)) => handed_on = true,
                Some(MatrixEvent::FilesNotSent { reason, .. }) => panic!("{reason}"),
                Some(MatrixEvent::ActionFailed(reason)) => panic!("{reason}"),
                Some(MatrixEvent::Timeline {
                    room_id,
                    generation: 1,
                    messages,
                    ..
                }) if room_id == ROOM && messages.iter().any(|m| is_ours(m) && all_gone(m)) => {
                    on_its_way = Some(messages);
                }
                Some(_) => {}
                None => panic!("the worker stopped"),
            }
        }
    })
    .await
    .expect("the file never showed as on its way");
    let messages = on_its_way.unwrap();
    let file = messages.iter().find(|m| is_ours(m)).unwrap();
    assert_eq!(file.state, SendState::Sending);
    assert!(file.own);
    assert!(matches!(file.item, Some(ItemRef::Transaction(_))));
    assert_eq!(file.upload, Some((20_000, 20_000)));
    assert_eq!(messages.iter().filter(|m| is_ours(m)).count(), 1);
    // The file went to the server; its message waits for it. Waited for: the SDK
    // counts a piece as gone when it hands it to the connection, and the stand-in
    // server notes a request once it has read all of it, so the room can show the
    // whole file gone a moment before the server has it noted.
    let uploaded = |r: &fake::Request| r.method == "POST" && r.path.ends_with("/media/v3/upload");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !server.requests().iter().any(uploaded) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the file never reached the server");
    assert!(
        !server
            .requests()
            .iter()
            .any(|r| r.method == "PUT" && r.path.contains("/send/")),
        "the message went out before its file"
    );
}

#[test]
fn friendly_jump_message_recognises_ignored_sender_over_404() {
    use super::friendly_jump_message;

    // Tuwunel 2.x wraps `M_SENDER_IGNORED` inside an HTTP 404 response.
    assert_eq!(
        friendly_jump_message(
            "404 Not Found: {\"errcode\":\"M_SENDER_IGNORED\",\"error\":\"You have ignored the user that sent this event\"}"
        ),
        "That message is from an ignored user."
    );
    // Continuwuity MSC4406 wording (26.9).
    assert_eq!(
        friendly_jump_message("M_UNKNOWN: You have ignored this sender"),
        "That message is from an ignored user."
    );
    // Continuwuity 26.11: a plain 404 M_NOT_FOUND, the reason only in the words.
    assert_eq!(
        friendly_jump_message(
            "the server returned an error: [404 / M_NOT_FOUND] You have ignored the sender of this event."
        ),
        "That message is from an ignored user."
    );
    assert_eq!(
        friendly_jump_message("404 Not Found: M_NOT_FOUND"),
        "Message could not be found."
    );
    assert_eq!(
        friendly_jump_message("403 Forbidden: M_FORBIDDEN"),
        "You do not have permission to view that message."
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn reaction_senders_and_event_by_timestamp_against_server() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
    use crate::matrix::manage::{ManageCmd, ManageEvent};
    use crate::model::ItemRef;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("extras-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("extras-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let mut bob_cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat extras {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = loop {
            if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                    .await
                    .expect("timed out waiting for room creation")
                    .expect("alice worker stopped")
            {
                break result.expect("room creation failed");
            }
        };
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob.user_id.clone(),
            share: true,
            despite: None,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Invited { .. })) =
                    alice.events.recv().await
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for invite");

        // Bob waits for the invite, joins, and opens the room.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Rooms(rooms)) = bob.events.recv().await
                    && rooms.iter().any(|r| r.id == room_id)
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for invite on bob");

        bob.handle.send(MatrixCmd::Join {
            room_id: room_id.clone(),
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Rooms(rooms)) = bob.events.recv().await
                    && rooms
                        .iter()
                        .any(|r| r.id == room_id && r.category == super::super::RoomCategory::Room)
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for bob to join");
        bob_cleanup_rooms.push(room_id.clone());

        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        bob.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        // Alice sends a message.
        let body = format!("extras test message {tag}");
        alice.handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::Outgoing::Text {
                plain: body.clone(),
                html: None,
                mentions: Default::default(),
            },
            reply_to: None,
        });

        let target_item = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = alice.events.recv().await
                    && rid == room_id
                    && let Some(msg) = messages.iter().find(|m| m.body == body)
                    && let Some(ItemRef::Event(id)) = &msg.item
                {
                    break ItemRef::Event(id.clone());
                }
            }
        })
        .await
        .expect("timed out waiting for alice message");

        // Wait for Bob to see the message too, then both react with 👍.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = bob.events.recv().await
                    && rid == room_id
                    && messages
                        .iter()
                        .any(|m| m.body == body && matches!(m.item, Some(ItemRef::Event(_))))
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for bob to see message");

        alice.handle.send(MatrixCmd::ToggleReaction {
            room_id: room_id.clone(),
            item: target_item.clone(),
            key: "👍".into(),
            shortcode: None,
        });
        bob.handle.send(MatrixCmd::ToggleReaction {
            room_id: room_id.clone(),
            item: target_item.clone(),
            key: "👍".into(),
            shortcode: None,
        });

        // Wait until Alice's timeline shows count == 2 for 👍.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = alice.events.recv().await
                    && rid == room_id
                    && messages.iter().any(|m| {
                        m.item.as_ref() == Some(&target_item)
                            && m.reactions.iter().any(|r| r.key == "👍" && r.count == 2)
                    })
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for both reactions");

        // FetchSource must return EventSource.reactions naming both Alice and Bob.
        alice.handle.send(MatrixCmd::FetchSource {
            request: 77,
            room_id: room_id.clone(),
            item: target_item.clone(),
        });
        let src = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::Source {
                    request: 77,
                    result,
                }) = alice.events.recv().await
                {
                    break result.expect("FetchSource failed");
                }
            }
        })
        .await
        .expect("timed out waiting for FetchSource");
        let thumbs = src
            .reactions
            .iter()
            .find(|r| r.key == "👍")
            .expect("expected 👍 reaction senders");
        assert_eq!(thumbs.more, 0);
        assert_eq!(thumbs.senders.len(), 2, "{:?}", thumbs.senders);
        assert!(
            thumbs.senders.iter().any(|s| s
                .to_ascii_lowercase()
                .contains(&alice_user.to_ascii_lowercase())),
            "alice missing from {:?}",
            thumbs.senders
        );
        assert!(
            thumbs.senders.iter().any(|s| s
                .to_ascii_lowercase()
                .contains(&bob_user.to_ascii_lowercase())),
            "bob missing from {:?}",
            thumbs.senders
        );

        // EventByTimestamp for today's local midnight returns an event ID in the room
        // (or Err(Failed) on servers like Continuwuity 26.9.4 that omit Matrix 1.6 v1.6
        // `timestamp_to_event` and answer 404 M_UNRECOGNIZED).
        let today = crate::time::Zone::Local.now().date();
        let today_ms = crate::time::Zone::Local
            .earliest(today.to_datetime(jiff::civil::Time::midnight()))
            .unwrap()
            .as_millisecond() as u64;
        alice.handle.send(MatrixCmd::EventByTimestamp {
            request: 88,
            room_id: room_id.clone(),
            ts_ms: today_ms,
        });
        let today_res = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::DateEvent {
                    request: 88,
                    room_id: rid,
                    result,
                }) = alice.events.recv().await
                    && rid == room_id
                {
                    break result;
                }
            }
        })
        .await
        .expect("timed out waiting for EventByTimestamp today");

        // Far-future timestamp (year 2099) returns Err(NotFound) when supported,
        // or Err(Failed) when the server does not implement the endpoint.
        let future_ms = 4_070_908_800_000u64; // 2099-01-01T00:00:00Z
        alice.handle.send(MatrixCmd::EventByTimestamp {
            request: 89,
            room_id: room_id.clone(),
            ts_ms: future_ms,
        });
        let future_res = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::DateEvent {
                    request: 89,
                    room_id: rid,
                    result,
                }) = alice.events.recv().await
                    && rid == room_id
                {
                    break result;
                }
            }
        })
        .await
        .expect("timed out waiting for EventByTimestamp future");

        let found_event = today_res
            .expect("EventByTimestamp for today must succeed (via endpoint or /messages fallback)");
        assert!(found_event.starts_with('$'), "{found_event}");
        assert_eq!(future_res, Err(super::super::DateJumpError::NotFound));
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    bob.cleanup(&bob_cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn duplicate_reaction_race_against_server() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoomRequest;
    use matrix_sdk::ruma::events::reaction::ReactionEventContent;
    use matrix_sdk::ruma::events::relation::Annotation;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::manage::tests::test_server_and_accounts;
    use crate::model::{ItemRef, SendState};

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let make_client = |label: &str| {
        let hs = hs.clone();
        let user = alice_user.clone();
        let pass = alice_pass.clone();
        let label = label.to_owned();
        async move {
            let client = Client::builder()
                .homeserver_url(&hs)
                .build()
                .await
                .expect("build client");
            client
                .matrix_auth()
                .login_username(&user, &pass)
                .initial_device_display_name(&label)
                .send()
                .await
                .expect("login alice");
            client
        }
    };

    let alice1 = make_client("dup-rxn-alice1").await;
    let alice2 = make_client("dup-rxn-alice2").await;
    let mut created_room: Option<matrix_sdk::ruma::OwnedRoomId> = None;

    let outcome = AssertUnwindSafe(async {
        let mut req = CreateRoomRequest::new();
        req.name = Some(format!("matrix-rat dup-rxn {}", std::process::id()));
        let room1 = alice1.create_room(req).await.expect("create room");
        let room_id = room1.room_id().to_owned();
        created_room = Some(room_id.clone());

        let msg_ev = room1
            .send(RoomMessageEventContent::text_plain("race target"))
            .await
            .expect("alice1 send message")
            .response
            .event_id;

        // alice2 syncs once to see the message BEFORE alice1 reacts.
        let mut sync_token = alice2
            .sync_once(SyncSettings::default())
            .await
            .expect("alice2 initial sync")
            .next_batch;

        let (mut timelines, mut events, _watches) =
            live_timelines_of(alice2.clone(), &crate::matrix::left::LeftRooms::default());
        timelines
            .handle(MatrixCmd::OpenRoom {
                room_id: room_id.to_string(),
                generation: 1,
            })
            .await;

        // Wait for alice2's timeline to show "race target".
        let mut latest_messages = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = events.recv().await
                    && rid == room_id.as_str()
                {
                    let found = messages
                        .iter()
                        .any(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())));
                    latest_messages = messages;
                    if found {
                        break;
                    }
                }
            }
        })
        .await
        .expect("alice2 sees race target");

        // Device 1 reacts 👍 on the server. Device 2 has NOT synced yet.
        room1
            .send(ReactionEventContent::new(Annotation::new(
                msg_ev.clone(),
                "👍".to_owned(),
            )))
            .await
            .expect("alice1 send 👍");

        // Device 2 races to react 👍 locally before seeing Device 1's reaction.
        timelines
            .handle(MatrixCmd::ToggleReaction {
                room_id: room_id.to_string(),
                item: ItemRef::Event(msg_ev.to_string()),
                key: "👍".to_owned(),
                shortcode: None,
            })
            .await;

        // Drain events briefly so Device 2's send queue hits the server (Tuwunel replies
        // 400 M_DUPLICATE_ANNOTATION and matrix-sdk cancels the local echo quietly;
        // Continuwuity accepts the duplicate). Either way, no failed chip or toast appears
        // and the room's send queue stays enabled.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, events.recv()).await {
            match ev {
                MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } if rid == room_id.as_str() => {
                    latest_messages = messages;
                }
                MatrixEvent::ActionFailed(msg) => {
                    panic!("unexpected ActionFailed during duplicate reaction race: {msg}");
                }
                _ => {}
            }
        }
        let room2 = alice2.get_room(&room_id).expect("room2");
        assert!(
            room2.send_queue().is_enabled(),
            "send queue must stay enabled after duplicate reaction"
        );
        let phase1_msg = latest_messages
            .iter()
            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
            .expect("target message in phase 1");
        assert!(
            !phase1_msg.failed_any() && phase1_msg.reactions.iter().all(|r| !r.failed),
            "duplicate reaction must not leave a failed chip: {:?}",
            phase1_msg.reactions
        );

        // Phase 2: alice2 syncs and receives Device 1's remote 👍 reaction.
        sync_token = alice2
            .sync_once(SyncSettings::default().token(sync_token))
            .await
            .expect("alice2 sync 2")
            .next_batch;
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let ready = latest_messages.iter().any(|m| {
                m.item == Some(ItemRef::Event(msg_ev.to_string()))
                    && m.reactions
                        .iter()
                        .any(|r| r.key == "👍" && r.count == 1 && r.own && !r.failed)
            });
            if ready {
                break;
            }
            match tokio::time::timeout_at(deadline2, events.recv()).await {
                Ok(Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                })) if rid == room_id.as_str() => {
                    latest_messages = messages;
                }
                Ok(Some(MatrixEvent::ActionFailed(msg))) => {
                    panic!("unexpected ActionFailed after sync: {msg}");
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => panic!(
                    "timed out waiting for synced 👍 reaction: {:?}",
                    latest_messages
                        .iter()
                        .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
                        .map(|m| &m.reactions)
                ),
            }
        }
        let phase2_msg = latest_messages
            .iter()
            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())))
            .expect("target message in phase 2");
        assert!(!phase2_msg.failed_any());
        assert!(room2.send_queue().is_enabled());

        // Phase 3: alice2 sends a follow-up message; the send queue must not be wedged.
        timelines
            .handle(MatrixCmd::Send {
                send: 0,
                room_id: room_id.to_string(),
                message: crate::format::Outgoing::Text {
                    plain: "after dup reaction".to_owned(),
                    html: None,
                    mentions: Default::default(),
                },
                reply_to: None,
            })
            .await;
        let mut sent_ok = false;
        for _ in 0..10 {
            let _ = alice2
                .sync_once(SyncSettings::default().token(sync_token.clone()))
                .await
                .map(|res| sync_token = res.next_batch);
            let step_end = tokio::time::Instant::now() + Duration::from_millis(500);
            while let Ok(Some(ev)) = tokio::time::timeout_at(step_end, events.recv()).await {
                if let MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } = ev
                    && rid == room_id.as_str()
                {
                    latest_messages = messages;
                }
            }
            if latest_messages
                .iter()
                .any(|m| m.body == "after dup reaction" && m.state == SendState::Sent && !m.held)
            {
                sent_ok = true;
                break;
            }
        }
        let followup = latest_messages
            .iter()
            .find(|m| m.body == "after dup reaction");
        let phase3_target = latest_messages
            .iter()
            .find(|m| m.item == Some(ItemRef::Event(msg_ev.to_string())));
        assert!(
            sent_ok,
            "follow-up message was blocked by duplicate reaction: followup={:?} target={:?}",
            followup.map(|m| (m.state, m.held)),
            phase3_target.map(|m| &m.reactions),
        );
        assert!(
            phase3_target.is_some_and(|m| !m.failed_any()
                && m.reactions
                    .iter()
                    .any(|r| r.key == "👍" && r.count == 1 && r.own && !r.failed)),
            "unexpected final target reactions: {:?}",
            phase3_target.map(|m| &m.reactions),
        );
    })
    .catch_unwind()
    .await;

    if let Some(rid) = created_room
        && let Some(r) = alice1.get_room(&rid)
    {
        let _ = r.leave().await;
    }
    let _ = alice1.matrix_auth().logout().await;
    let _ = alice2.matrix_auth().logout().await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test]
async fn edit_history_task_survives_list_threads_and_aborts_on_new_lookup_or_stop() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::{LeftRooms, testing::Server};
    use crate::model::ItemRef;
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

    // 1. Listing threads must NOT abort a running edit-history lookup.
    let running = crate::rt::spawn(std::future::pending::<()>());
    let running_handle = running.abort_handle();
    timelines.edit_history = Some(running);
    timelines.list_threads(room.to_string(), None, false, 1);
    tokio::task::yield_now().await;
    assert!(
        !running_handle.is_finished(),
        "list_threads must leave an in-flight edit_history lookup running"
    );

    // 2. Starting a new FetchEditHistory aborts the earlier lookup.
    timelines
        .handle(MatrixCmd::FetchEditHistory {
            request: 2,
            room_id: room.to_string(),
            item: ItemRef::Event("$ev:localhost".into()),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !running_handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("new FetchEditHistory aborts the previous lookup");

    // 3. stop() aborts any running edit-history lookup.
    let running2 = crate::rt::spawn(std::future::pending::<()>());
    let running2_handle = running2.abort_handle();
    timelines.edit_history = Some(running2);
    timelines.stop().await;
    assert!(timelines.edit_history.is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !running2_handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stop() aborts a running edit_history lookup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn edit_history_returns_four_versions_newest_first_and_ignores_other_sender_replace() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;

    use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
    use crate::matrix::manage::{ManageCmd, ManageEvent};
    use crate::model::ItemRef;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("edithist-alice", &hs, &alice_user, &alice_pass).await;
    let bob = Client::builder()
        .homeserver_url(&hs)
        .build()
        .await
        .expect("build bob client");
    bob.matrix_auth()
        .login_username(&bob_user, &bob_pass)
        .initial_device_display_name("edithist-bob")
        .send()
        .await
        .expect("login bob");
    let bob_user_id = bob.user_id().expect("bob user_id").to_string();

    let mut cleanup_rooms = Vec::new();
    let mut bob_joined_room: Option<matrix_sdk::ruma::OwnedRoomId> = None;

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat edit-history {tag}"),
            topic: None,
            alias: None,
            encrypted: true,
        });
        let room_id = loop {
            if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                    .await
                    .expect("timed out waiting for room creation")
                    .expect("alice worker stopped")
            {
                break result.expect("room creation failed");
            }
        };
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_user_id.clone(),
            share: true,
            despite: None,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Invited { .. })) =
                    alice.events.recv().await
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for invite");

        // Bob syncs and joins the encrypted room.
        let parsed_room_id: matrix_sdk::ruma::OwnedRoomId =
            room_id.as_str().try_into().expect("valid room id");
        let mut bob_sync = bob
            .sync_once(SyncSettings::default())
            .await
            .expect("bob initial sync")
            .next_batch;
        let bob_room = loop {
            if let Some(r) = bob.get_room(&parsed_room_id) {
                break r;
            }
            bob_sync = bob
                .sync_once(SyncSettings::default().token(bob_sync))
                .await
                .expect("bob wait invite sync")
                .next_batch;
        };
        bob_room.join().await.expect("bob join room");
        bob_joined_room = Some(parsed_room_id.clone());
        let _ = bob
            .sync_once(SyncSettings::default().token(bob_sync))
            .await
            .expect("bob post-join sync");

        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        // Alice sends the original message and edits it three times.
        let orig_body = format!("v0 original {tag}");
        alice.handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::Outgoing::Text {
                plain: orig_body.clone(),
                html: None,
                mentions: Default::default(),
            },
            reply_to: None,
        });
        let (orig_item, orig_event_id) = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = alice.events.recv().await
                    && rid == room_id
                    && let Some(msg) = messages.iter().find(|m| m.body == orig_body)
                    && let Some(ItemRef::Event(id)) = &msg.item
                {
                    break (ItemRef::Event(id.clone()), id.clone());
                }
            }
        })
        .await
        .expect("timed out waiting for alice original message");

        let revisions = [
            format!("v1 first edit {tag}"),
            format!("v2 second edit {tag}"),
            format!("v3 third edit {tag}"),
        ];
        for rev in &revisions {
            // Ensure distinct server timestamps across edits even on fast local servers.
            tokio::time::sleep(Duration::from_millis(20)).await;
            alice.handle.send(MatrixCmd::Edit {
                send: 0,
                room_id: room_id.clone(),
                item: orig_item.clone(),
                message: crate::format::Outgoing::Text {
                    plain: rev.clone(),
                    html: None,
                    mentions: Default::default(),
                },
            });
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = alice.events.recv().await
                        && rid == room_id
                        && messages.iter().any(|m| {
                            m.item.as_ref() == Some(&orig_item) && m.body == *rev && m.edited
                        })
                    {
                        break;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for edit {rev}"));
        }

        // Bob sends a forged m.replace targeting Alice's event in the same encrypted room.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let bob_joined = bob.get_room(&parsed_room_id).expect("bob room after join");
        bob_joined
            .send_raw(
                "m.room.message",
                serde_json::json!({
                    "msgtype": "m.text",
                    "body": "* forged by bob",
                    "m.new_content": {
                        "msgtype": "m.text",
                        "body": "forged by bob"
                    },
                    "m.relates_to": {
                        "rel_type": "m.replace",
                        "event_id": orig_event_id
                    }
                }),
            )
            .await
            .expect("bob forged m.replace send_raw");
        // Give the homeserver a moment to index Bob's relation before Alice queries /relations.
        tokio::time::sleep(Duration::from_millis(200)).await;

        alice.handle.send(MatrixCmd::FetchEditHistory {
            request: 91,
            room_id: room_id.clone(),
            item: orig_item.clone(),
        });
        let history = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::EditHistory {
                    request: 91,
                    result,
                }) = alice.events.recv().await
                {
                    break result.expect("FetchEditHistory failed");
                }
            }
        })
        .await
        .expect("timed out waiting for FetchEditHistory");

        let bodies: Vec<&str> = history.versions.iter().map(|v| v.body.as_str()).collect();
        assert_eq!(
            bodies,
            vec![
                revisions[2].as_str(),
                revisions[1].as_str(),
                revisions[0].as_str(),
                orig_body.as_str(),
            ],
            "expected 4 versions newest first without Bob's forged edit: {bodies:?}"
        );
        assert!(!history.versions[0].original);
        assert!(!history.versions[1].original);
        assert!(!history.versions[2].original);
        assert!(history.versions[3].original);
        assert!(
            history
                .versions
                .iter()
                .all(|v| v.timestamp.is_some() && !v.undecryptable),
            "all decrypted versions should carry timestamps"
        );
        assert!(
            history.stopped.is_none(),
            "unexpected stop: {:?}",
            history.stopped
        );
    })
    .catch_unwind()
    .await;

    if let Some(rid) = bob_joined_room
        && let Some(r) = bob.get_room(&rid)
    {
        let _ = r.leave().await;
    }
    let _ = bob.matrix_auth().logout().await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

#[test]
fn timeline_cache_limits_are_tighter_on_browser_than_native() {
    assert_eq!(
        super::timeline_cache_limits(true),
        (3, Duration::from_secs(5 * 60))
    );
    assert_eq!(
        super::timeline_cache_limits(false),
        (6, Duration::from_secs(20 * 60))
    );
    #[cfg(not(target_family = "wasm"))]
    {
        assert_eq!(super::KEEP_TIMELINES, 6);
        assert_eq!(super::IDLE_TIMELINE, Duration::from_secs(20 * 60));
    }
}

/// Discriminates `L-1` / `R3-9` (`rooms.rs:1478`): `MatrixCmd::ForwardMessage` passes
/// `self.media.budget_handle()` into `moderation::forward_message`, so a cross-boundary
/// media forward waits on the shared `ByteBudget` until released and then succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn forward_message_command_hands_media_budget_handle_to_moderation() {
    use std::io::Read as _;
    use std::sync::Arc;

    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
    use matrix_sdk_base::crypto::AttachmentEncryptor;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::matrix::left::LeftRooms;

    let plain = b"forwarded-via-timelines".to_vec();
    let mut cursor = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut cursor);
    let mut ciphertext = Vec::new();
    encryptor.read_to_end(&mut ciphertext).unwrap();
    let keys = encryptor.finish();
    let enc_file = EncryptedFile::new(
        "mxc://localhost/enc-fwd".into(),
        keys.encryption_info,
        keys.hashes,
    );
    let enc_file_json = serde_json::to_value(&enc_file).unwrap();
    let event_json = json!({
        "type": "m.room.message",
        "event_id": "$src1:localhost",
        "room_id": "!src:localhost",
        "sender": "@alice:localhost",
        "origin_server_ts": 1_700_000_000_000u64,
        "content": {
            "msgtype": "m.file",
            "body": "note.bin",
            "filename": "note.bin",
            "file": enc_file_json,
            "info": { "mimetype": "application/octet-stream", "size": plain.len() }
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ct = Arc::new(ciphertext);
    let ev = Arc::new(event_json);
    let state_checked = Arc::new(tokio::sync::Notify::new());
    let enc_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let enc_hit_notify = Arc::new(tokio::sync::Notify::new());
    let state_checked_srv = Arc::clone(&state_checked);
    let enc_hit_srv = Arc::clone(&enc_hit);
    let enc_hit_notify_srv = Arc::clone(&enc_hit_notify);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let ct = Arc::clone(&ct);
            let ev = Arc::clone(&ev);
            let state_checked = Arc::clone(&state_checked_srv);
            let enc_hit = Arc::clone(&enc_hit_srv);
            let enc_hit_notify = Arc::clone(&enc_hit_notify_srv);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&chunk[..n]);
                            if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break at + 4;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                let content_len: usize = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut body_read = req.len() - head_end;
                while body_read < content_len {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => body_read += n,
                    }
                }
                let path = head.split(' ').nth(1).unwrap_or("");
                let path_only = path.split('?').next().unwrap_or("");
                let write_json = |val: serde_json::Value| -> Vec<u8> {
                    let s = val.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                        s.len()
                    )
                    .into_bytes()
                };
                let mut notify_state_checked = false;
                if path_only.ends_with("/sync") {
                    let sync = json!({
                        "next_batch": "b1",
                        "rooms": {
                            "join": {
                                "!src:localhost": { "state": { "events": [] }, "timeline": { "events": [] } },
                                "!dst:localhost": { "state": { "events": [] }, "timeline": { "events": [] } }
                            }
                        }
                    });
                    let _ = sock.write_all(&write_json(sync)).await;
                } else if path_only.ends_with("/versions") {
                    let _ = sock
                        .write_all(&write_json(json!({ "versions": ["v1.11"] })))
                        .await;
                } else if path_only.ends_with("/config") {
                    let _ = sock
                        .write_all(&write_json(json!({ "m.upload.size": 500_000_000u64 })))
                        .await;
                } else if path_only.contains("/event/") {
                    let _ = sock.write_all(&write_json((*ev).clone())).await;
                } else if path_only.contains("/relations/") {
                    let _ = sock.write_all(&write_json(json!({ "chunk": [] }))).await;
                } else if path_only.ends_with("/enc-fwd") {
                    enc_hit.store(true, std::sync::atomic::Ordering::SeqCst);
                    enc_hit_notify.notify_one();
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        ct.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&ct).await;
                } else if path_only.contains("/media/") && path_only.contains("/upload") {
                    let _ = sock
                        .write_all(&write_json(
                            json!({ "content_uri": "mxc://localhost/reup" }),
                        ))
                        .await;
                } else if path_only.contains("/send/") {
                    let _ = sock
                        .write_all(&write_json(json!({ "event_id": "$dst1:localhost" })))
                        .await;
                } else if path_only.contains("/state/m.room.encryption") {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    notify_state_checked = true;
                } else {
                    let _ = sock.write_all(&write_json(json!({}))).await;
                }
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
                if notify_state_checked {
                    state_checked.notify_one();
                }
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: "@alice:localhost".try_into().unwrap(),
                device_id: "TEST".into(),
            },
            tokens: SessionTokens {
                access_token: "tok".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();

    let (event_tx, mut events) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored) = tokio::sync::watch::channel(super::IgnoredSet::default());
    let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
    let mut timelines = super::Timelines::new(
        client.clone(),
        event_tx.clone(),
        ignored,
        own_refresh,
        crate::matrix::people::OwnRoomNames::default(),
        LeftRooms::default(),
    );
    let budget = crate::matrix::media::ByteBudget::new(128);
    timelines.media =
        crate::matrix::media::Media::with_budget_for_test(client, event_tx, budget.clone());

    let exclusive = budget.acquire(250_000_000).await.unwrap();
    timelines
        .handle(MatrixCmd::Forward {
            from_room_id: "!src:localhost".to_owned(),
            to_room_id: "!dst:localhost".to_owned(),
            event_id: "$src1:localhost".to_owned(),
            number: None,
        })
        .await;

    async fn next_forward_result(
        rx: &mut crate::matrix::MatrixEventRx,
    ) -> (String, Result<(), String>) {
        loop {
            let ev = rx.recv().await.expect("event channel open");
            if let MatrixEvent::ForwardResult {
                to_room_id, result, ..
            } = ev
            {
                return (to_room_id, result);
            }
        }
    }

    // Wait until the forward task has completed `/event/`, `/relations/`, and
    // `/state/m.room.encryption` so we know it has reached the media download step.
    tokio::time::timeout(Duration::from_secs(5), state_checked.notified())
        .await
        .expect("forward must finish room encryption check before waiting on budget");
    if tokio::time::timeout(Duration::from_millis(100), enc_hit_notify.notified())
        .await
        .is_ok()
    {
        panic!("ForwardMessage fetched encrypted media while download budget was held");
    }
    assert!(
        !enc_hit.load(std::sync::atomic::Ordering::SeqCst),
        "encrypted media endpoint must not be hit while download budget is held"
    );
    drop(exclusive);

    let (to_room_id, result) =
        tokio::time::timeout(Duration::from_secs(5), next_forward_result(&mut events))
            .await
            .expect("ForwardResult timed out after releasing budget");
    assert!(
        enc_hit.load(std::sync::atomic::Ordering::SeqCst),
        "encrypted media endpoint must be hit once budget is released"
    );
    assert_eq!(to_room_id, "!dst:localhost");
    result.expect("forwarded message must succeed once budget is released");
}
