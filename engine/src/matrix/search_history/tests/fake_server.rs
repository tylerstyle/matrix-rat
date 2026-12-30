//! Against the fake homeserver, with a client built as the app builds it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::RoomId;
use serde_json::{Value, json};

use super::super::{
    BATCH, DONE, HistoryRun, INDEXING, MAX_BATCHES, REINDEXED, Report, SearchHistory,
};
use crate::matrix::spaces::fake::{self, Reply};
use crate::matrix::{MatrixEvent, SecretStoreMode, WorkerOptions};

const ROOM: &str = "!history:localhost";
const SOMEONE: &str = "@bob:localhost";

fn now_ms() -> u64 {
    jiff::Timestamp::now().as_millisecond() as u64
}

fn message(id: &str, sender: &str) -> Value {
    json!({
        "type": "m.room.message",
        "content": { "msgtype": "m.text", "body": "hello there" },
        "sender": sender,
        "event_id": id,
        "origin_server_ts": now_ms(),
    })
}

/// A joined room whose sync is cut short: older messages are on the server.
/// `ephemeral`: the room's receipts and the like.
fn room(timeline: Vec<Value>, ephemeral: Vec<Value>) -> Value {
    let mut room = fake::joined(false, vec![]);
    room["timeline"] = json!({
        "events": timeline,
        "limited": true,
        "prev_batch": "before-sync",
    });
    room["ephemeral"] = json!({ "events": ephemeral });
    room
}

fn rooms(timeline: Vec<Value>, ephemeral: Vec<Value>) -> Value {
    json!({ "join": { ROOM: room(timeline, ephemeral) } })
}

/// Three rooms, each with a message of ours as its latest.
fn three_rooms() -> Value {
    let join: serde_json::Map<String, Value> = ["a", "b", "c"]
        .into_iter()
        .map(|name| {
            let own = message(&format!("$own-{name}"), fake::ME);
            (format!("!{name}:localhost"), room(vec![own], vec![]))
        })
        .collect();
    json!({ "join": join })
}

/// A client signed in as `fake::ME`, synced once, with the back-pagination queue
/// as `options` say (see `session::offline_client`).
async fn signed_in(server: &fake::Server, options: WorkerOptions) -> Client {
    let client = Client::builder()
        .homeserver_url(&server.url)
        .with_enable_automatic_back_pagination(options.back_pagination)
        .build()
        .await
        .unwrap();
    restored(client).await
}

/// A client as the app builds it, with the queue, its stores and search index on
/// disk in `paths`; signed in and synced once.
async fn on_disk(server: &fake::Server, paths: &crate::paths::Paths) -> Client {
    let client = crate::matrix::session::offline_client(paths, &server.url, "fake-secret", true)
        .await
        .unwrap();
    restored(client).await
}

/// `client` signed in as `fake::ME`, synced once.
async fn restored(client: Client) -> Client {
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    let session = matrix_sdk::AuthSession::Matrix(MatrixSession {
        meta: matrix_sdk::SessionMeta {
            user_id: fake::ME.try_into().unwrap(),
            device_id: "FAKE".into(),
        },
        tokens: SessionTokens {
            access_token: "token".into(),
            refresh_token: None,
        },
    });
    client.restore_session(session).await.unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    client
}

fn app_options(search_history: bool) -> WorkerOptions {
    WorkerOptions::app(SecretStoreMode::File, search_history)
}

fn asked_for_messages(server: &fake::Server) -> usize {
    server
        .requests()
        .iter()
        .filter(|request| request.method == "GET" && request.path.ends_with("/messages"))
        .count()
}

/// Runs the session loop's part until the box shows `last`; what it showed on
/// the way, in order.
async fn until(
    history: &mut SearchHistory,
    events: &mut crate::matrix::MatrixEventRx,
    last: fn(&HistoryRun) -> bool,
) -> Vec<HistoryRun> {
    let mut shown = Vec::new();
    let wait = async {
        loop {
            tokio::select! {
                report = history.next() => history.on_report(report),
                Some(event) = events.recv() => {
                    let MatrixEvent::SearchHistory(run) = event else { continue };
                    let end = last(&run);
                    shown.push(run);
                    if end {
                        return;
                    }
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap_or_else(|_| panic!("the box never got there: {shown:?}"));
    shown
}

/// `/messages` of the room's start: no `end`, nothing more to fetch.
fn at_the_start(request: &fake::Request) -> Option<Reply> {
    request
        .path
        .ends_with("/messages")
        .then(|| Reply::Json(r#"{"chunk":[],"start":"before-sync"}"#.to_owned()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_fetches_and_says_how_far() {
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(at_the_start),
    )
    .await;
    let client = signed_in(&server, app_options(true)).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, None);
    assert_eq!(
        asked_for_messages(&server),
        0,
        "not before the room list is in"
    );
    history.caught_up();
    let seen = until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    let back_to = super::back_to(crate::time::Zone::Local.now().date());
    assert_eq!(
        seen,
        [
            HistoryRun::Waiting,
            HistoryRun::Running {
                back_to: back_to.clone()
            },
            HistoryRun::Done { back_to }
        ]
    );
    assert_eq!(asked_for_messages(&server), 1);
    // Done for the session: on again starts nothing.
    history.set_enabled(true);
    assert!(shown.try_recv().is_err());
}

/// Off in the settings at the start, on later: the app's client has the queue,
/// so it really fetches (with `serve`'s it could not).
#[tokio::test(flavor = "multi_thread")]
async fn switched_on_in_the_middle_of_a_session_it_fetches() {
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(at_the_start),
    )
    .await;
    let client = signed_in(&server, app_options(false)).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, false, None);
    history.caught_up();
    assert_eq!(
        shown.try_recv().ok().map(|event| event.describe()),
        Some("SearchHistory(Off)".to_owned())
    );
    assert!(shown.try_recv().is_err());
    history.set_enabled(true);
    let seen = until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    assert!(
        matches!(
            seen.as_slice(),
            [
                HistoryRun::Waiting,
                HistoryRun::Running { .. },
                HistoryRun::Done { .. }
            ]
        ),
        "{seen:?}"
    );
    assert_eq!(asked_for_messages(&server), 1);

    // `serve`'s client has no queue: the run gives up at once, having asked
    // nothing.
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(at_the_start),
    )
    .await;
    let client = signed_in(&server, WorkerOptions::agent(SecretStoreMode::File)).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, None);
    history.caught_up();
    let seen = until(&mut history, &mut shown, |run| *run == HistoryRun::Stopped).await;
    assert_eq!(seen, [HistoryRun::Waiting, HistoryRun::Stopped]);
    assert_eq!(asked_for_messages(&server), 0);
}

/// The setting off (or the session's end) stops the run at once: nothing more is
/// asked of the server. (Unstopped, the run would ask for the next room a second
/// later.)
#[tokio::test(flavor = "multi_thread")]
async fn stopped_it_asks_nothing_more() {
    let server = fake::Server::answering(
        three_rooms(),
        Box::new(|request| request.path.ends_with("/messages").then_some(Reply::Never)),
    )
    .await;
    let client = signed_in(&server, app_options(true)).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, None);
    history.caught_up();
    tokio::time::timeout(Duration::from_secs(10), async {
        while asked_for_messages(&server) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run asked for older messages");
    history.set_enabled(false);
    // Our task ends within a second (its end is reported as it goes).
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Report::Ended { finished, .. } = history.next().await {
                assert!(!finished);
                return;
            }
        }
    })
    .await
    .expect("the run ended");
    // Well past that second.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(asked_for_messages(&server), 1);
    let last = std::iter::from_fn(|| shown.try_recv().ok()).last();
    assert_eq!(
        last.map(|event| event.describe()),
        Some("SearchHistory(Off)".to_owned())
    );
    // The request on its way stays parked inside the queue until the client goes.
    drop(history);
    drop(client);
}

/// A busy room: every `/messages` brings 30 more events, each batch a day older
/// than the one before. The SDK's sweep stops after its first 10 batches (each
/// week's request reads those back from the store first and counts them); our
/// walk goes on to 13 weeks, and no further.
#[tokio::test(flavor = "multi_thread")]
async fn the_walk_goes_back_13_weeks_where_the_sdk_stops_short() {
    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    let older: fake::Answer = {
        let next = AtomicU64::new(1);
        Box::new(move |request| {
            if !request.path.ends_with("/messages") {
                return None;
            }
            let day = next.fetch_add(1, Ordering::Relaxed);
            let ts = now_ms() - day * DAY_MS;
            let chunk: Vec<Value> = (0..30)
                .map(|i| {
                    let mut event = message(&format!("$d{day}e{i}"), SOMEONE);
                    event["origin_server_ts"] = json!(ts - i);
                    event
                })
                .collect();
            let body = json!({ "chunk": chunk, "start": format!("t{day}"), "end": format!("t{}", day + 1) });
            Some(Reply::Json(body.to_string()))
        })
    };
    let server =
        fake::Server::answering(rooms(vec![message("$own", fake::ME)], vec![]), older).await;
    let client = signed_in(&server, app_options(true)).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, None);
    history.caught_up();
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    // One request a day back: day 91 is the first that is 13 weeks old.
    let asked = asked_for_messages(&server);
    assert!((88..=92).contains(&asked), "{asked} requests");
}

/// A very busy room is fetched as far as our limit and no further, also at a later
/// start that has the SDK index the stored events again: its sweep would fetch up to
/// 130 batches more each time.
#[tokio::test(flavor = "multi_thread")]
async fn indexing_again_fetches_no_further_back_in_a_very_busy_room() {
    let only = rooms(vec![message("$own", fake::ME)], vec![]);
    let server = fake::Server::answering(only, very_busy()).await;
    let (root, paths) = super::server::profile("history-again");
    let dir = paths.search_dir();
    let mut asked = Vec::new();
    for _ in 0..2 {
        let client = on_disk(&server, &paths).await;
        let (events, mut shown) = crate::matrix::matrix_event_channel();
        let mut history = SearchHistory::new(client.clone(), events, true, Some(dir.clone()));
        history.settle = Duration::ZERO;
        history.caught_up();
        until(&mut history, &mut shown, |run| {
            matches!(run, HistoryRun::Done { .. })
        })
        .await;
        until_present(&dir, DONE).await;
        assert!(dir.join(REINDEXED).exists());
        until_gone(&dir, INDEXING).await;
        asked.push(asked_for_messages(&server));
        drop(history);
        drop(client);
        tokio::time::sleep(Duration::from_millis(500)).await;
        // As after a session that ended before the index had settled.
        std::fs::write(dir.join(INDEXING), b"").unwrap();
    }
    assert!((125..=135).contains(&asked[0]), "{asked:?}");
    // A batch can still be on its way when the sweep is stopped.
    assert!(asked[1] <= asked[0] + 1, "{asked:?}");
    let _ = std::fs::remove_dir_all(root);
}

/// `/messages` of a room that never ends: 30 messages a batch, each a minute older
/// than the one before.
fn very_busy() -> fake::Answer {
    let next = AtomicU64::new(1);
    Box::new(move |request| {
        if !request.path.ends_with("/messages") {
            return None;
        }
        let batch = next.fetch_add(1, Ordering::Relaxed);
        let ts = now_ms() - batch * 60_000;
        let chunk: Vec<Value> = (0..30)
            .map(|i| {
                let mut event = message(&format!("$b{batch}e{i}"), SOMEONE);
                event["origin_server_ts"] = json!(ts - i);
                event
            })
            .collect();
        let body = json!({
            "chunk": chunk, "start": format!("t{batch}"), "end": format!("t{}", batch + 1),
        });
        Some(Reply::Json(body.to_string()))
    })
}

/// What a room has loaded already (it is open, and somebody read back in it) counts
/// towards the limit: the walk goes on from there.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_room_has_loaded_already_counts_towards_the_limit() {
    let only = rooms(vec![message("$own", fake::ME)], vec![]);
    let server = fake::Server::answering(only, very_busy()).await;
    let client = signed_in(&server, app_options(true)).await;
    let cache = crate::matrix::cache::of(&client).unwrap();
    let room_id = <&RoomId>::try_from(ROOM).unwrap();
    let (room, _handles) = cache.room(room_id).await.unwrap();
    let _open = room.subscribe().await.unwrap();
    for _ in 0..20 {
        room.pagination().run_backwards_once(BATCH).await.unwrap();
    }
    assert_eq!(asked_for_messages(&server), 20);

    let (root, dir) = marked("history-open", &[DONE, REINDEXED]);
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, Some(dir));
    history.caught_up();
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    assert_eq!(asked_for_messages(&server), MAX_BATCHES);
    let _ = std::fs::remove_dir_all(root);
}

/// How many messages of the room a search of the index finds.
async fn found(client: &Client, word: &str) -> usize {
    let room = client.get_room(ROOM.try_into().unwrap()).expect("the room");
    room.search(word, 10, None)
        .await
        .map_or(0, |result| result.total_count)
}

/// Until a search finds `word`, within 10 s.
async fn until_found(client: &Client, word: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while found(client, word).await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the index never found it"));
}

/// Until `mark` in `dir` is gone, within 5 s.
async fn until_gone(dir: &std::path::Path, mark: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while dir.join(mark).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{mark} stayed"));
}

/// Until `mark` in `dir` is present, within 5 s (marks such as `DONE` are written
/// on a background blocking task after `HistoryRun::Done` is emitted).
async fn until_present(dir: &std::path::Path, mark: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dir.join(mark).exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{mark} never appeared"));
}

/// A session that ends before the index has settled leaves `history-indexing`, and
/// the next start has the SDK index the stored events again: what the index lost
/// is found, though the server sends it no more. With no mark left, a later start
/// reads the store alone and indexes nothing again (the SDK's `reindexed-v1`
/// contract, which this pins). The index losing a room's part is done by hand: it
/// is what a quit does to what is still queued for it.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_index_missed_is_indexed_at_the_next_start() {
    const WORD: &str = "mooncake";
    // The old message comes once; after that the room's start, empty.
    let older: fake::Answer = {
        let first = std::sync::atomic::AtomicBool::new(true);
        Box::new(move |request| {
            if !request.path.ends_with("/messages") {
                return None;
            }
            let mut chunk = Vec::new();
            if first.swap(false, Ordering::Relaxed) {
                let mut old = message("$old", SOMEONE);
                old["content"]["body"] = json!(format!("a {WORD} from before"));
                old["origin_server_ts"] = json!(now_ms() - 60_000);
                chunk.push(old);
            }
            let body = json!({ "chunk": chunk, "start": "before-sync" });
            Some(Reply::Json(body.to_string()))
        })
    };
    let server =
        fake::Server::answering(rooms(vec![message("$own", fake::ME)], vec![]), older).await;
    let (root, paths) = super::server::profile("history-marks");
    let dir = paths.search_dir();
    let session = |client: &Client, settle: Duration| {
        let (events, shown) = crate::matrix::matrix_event_channel();
        let mut history = SearchHistory::new(client.clone(), events, true, Some(dir.clone()));
        history.settle = settle;
        history.caught_up();
        (history, shown)
    };
    let end = |history: SearchHistory, client: Client| async move {
        drop(history);
        drop(client);
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let done = |run: &HistoryRun| matches!(run, HistoryRun::Done { .. });

    // 1. The first run fetches it; the session ends before the index settles.
    let client = on_disk(&server, &paths).await;
    let (mut history, mut shown) = session(&client, Duration::from_secs(3600));
    until(&mut history, &mut shown, done).await;
    until_found(&client, WORD).await;
    for mark in [INDEXING, DONE, REINDEXED] {
        until_present(&dir, mark).await;
    }
    end(history, client).await;
    assert!(dir.join(ROOM).is_dir(), "the room's index");
    std::fs::remove_dir_all(dir.join(ROOM)).unwrap();

    // 2. The next start indexes the stored events again.
    let client = on_disk(&server, &paths).await;
    assert_eq!(found(&client, WORD).await, 0, "the index lost it");
    let (mut history, mut shown) = session(&client, Duration::ZERO);
    until(&mut history, &mut shown, done).await;
    until_found(&client, WORD).await;
    until_gone(&dir, INDEXING).await;
    assert!(dir.join(REINDEXED).exists());
    end(history, client).await;
    std::fs::remove_dir_all(dir.join(ROOM)).unwrap();

    // 3. Nothing left over: the store alone, not indexed again.
    let client = on_disk(&server, &paths).await;
    let (mut history, mut shown) = session(&client, Duration::ZERO);
    until(&mut history, &mut shown, done).await;
    until_gone(&dir, INDEXING).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(found(&client, WORD).await, 0, "indexed again with no mark");
    end(history, client).await;
    let _ = std::fs::remove_dir_all(root);
}

/// The session's first run looks for what an earlier session left unindexed once
/// it has waited its start delay. Stopped while it waits (the setting off and on
/// again in those seconds), it has not looked, and the next run of the session
/// does: otherwise that run would take the earlier session's mark over, skip the
/// index of the stored events, and remove the mark, and what the index missed
/// would stay missed. (The SDK's index of a client without stores is not in
/// `dir`, so `reindexed-v1` there goes only by the look for leftovers.)
#[tokio::test(flavor = "multi_thread")]
async fn a_first_run_stopped_while_it_waits_leaves_the_leftovers_to_the_next() {
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(at_the_start),
    )
    .await;
    let client = signed_in(&server, app_options(true)).await;
    let (root, paths) = super::server::profile("history-leftovers");
    let dir = paths.search_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for mark in [INDEXING, DONE, REINDEXED] {
        std::fs::write(dir.join(mark), b"").unwrap();
    }
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, Some(dir.clone()));
    history.start_delay = Duration::from_secs(3600);
    history.settle = Duration::from_secs(3600);
    history.caught_up();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(dir.join(REINDEXED).exists(), "looked while it waited");
    history.set_enabled(false);
    history.set_enabled(true);
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    assert!(
        !dir.join(REINDEXED).exists(),
        "the leftovers were not looked for"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A batch that fails may have come from the server, so the walk waits its second
/// before the next room all the same: a failing server is not asked room after
/// room at once. With the marks of a run that went through, it walks alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_server_is_asked_a_room_a_second() {
    let server = fake::Server::answering(three_rooms(), Box::new(failing)).await;
    let client = signed_in(&server, app_options(true)).await;
    let (root, dir) = marked("history-failing", &[DONE, REINDEXED]);
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, Some(dir));
    let started = std::time::Instant::now();
    history.caught_up();
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    // Three rooms, a second after each of the first two.
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(1900), "{took:?}");
    assert!(asked_for_messages(&server) >= 3);
    let _ = std::fs::remove_dir_all(root);
}

/// Stopped while the first batch of a later start is on its way (the session ends),
/// the run leaves `history-indexing`: the batch can still be stored and queued for
/// the index as the session ends, and the run would not have heard of it.
#[tokio::test(flavor = "multi_thread")]
async fn stopped_with_a_batch_on_its_way_it_leaves_the_mark() {
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(|request| request.path.ends_with("/messages").then_some(Reply::Never)),
    )
    .await;
    let client = signed_in(&server, app_options(true)).await;
    let (root, dir) = marked("history-stopped", &[DONE, REINDEXED]);
    let (events, _shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, Some(dir.clone()));
    history.caught_up();
    tokio::time::timeout(Duration::from_secs(10), async {
        while asked_for_messages(&server) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run asked for older messages");
    assert!(
        !dir.join(INDEXING).exists(),
        "marked before it heard of a batch"
    );
    drop(history);
    assert!(
        dir.join(INDEXING).exists(),
        "no mark for the batch on its way"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// `/messages` fails: the server refuses it (a 5xx the SDK would try again, with
/// a wait that grows).
fn failing(request: &fake::Request) -> Option<Reply> {
    request.path.ends_with("/messages").then(|| {
        let body = json!({ "errcode": "M_UNKNOWN", "error": "no" });
        Reply::Status(400, body.to_string())
    })
}

/// A temporary profile's search index folder, with these marks in it.
fn marked(tag: &str, marks: &[&str]) -> (std::path::PathBuf, std::path::PathBuf) {
    let (root, paths) = super::server::profile(tag);
    let dir = paths.search_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for mark in marks {
        std::fs::write(dir.join(mark), b"").unwrap();
    }
    (root, dir)
}

/// A profile's first run whose rooms failed (the server refused) is done for the
/// session, but the profile has not had its run: the next start's is paced as a
/// first run again, with the SDK's sweep.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_run_whose_rooms_failed_is_not_the_profiles_run() {
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(failing),
    )
    .await;
    let client = signed_in(&server, app_options(true)).await;
    let (root, dir) = marked("history-failed-first", &[]);
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, Some(dir.clone()));
    history.caught_up();
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    assert!(asked_for_messages(&server) > 0);
    assert!(
        !dir.join(DONE).exists(),
        "a failed run counted as the profile's"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A run that saw an outage is not the profile's run either, though its rooms
/// came through; its catch-up, without an outage, is.
#[tokio::test(flavor = "multi_thread")]
async fn the_profiles_run_is_one_without_an_outage() {
    let server = fake::Server::answering(
        rooms(vec![message("$own", fake::ME)], vec![]),
        Box::new(at_the_start),
    )
    .await;
    let client = signed_in(&server, app_options(true)).await;
    let (root, dir) = marked("history-outage-first", &[]);
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut history = SearchHistory::new(client.clone(), events, true, Some(dir.clone()));
    history.caught_up();
    history.offline();
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Running { .. })
    })
    .await;
    // Ended while the sync is offline: the catch-up waits for it.
    until(&mut history, &mut shown, |run| *run == HistoryRun::Waiting).await;
    assert!(!dir.join(DONE).exists(), "a run with an outage counted");
    history.online();
    until(&mut history, &mut shown, |run| {
        matches!(run, HistoryRun::Done { .. })
    })
    .await;
    until_present(&dir, DONE).await;
    let _ = std::fs::remove_dir_all(root);
}

/// The read-receipt backfill, which comes with the queue: a receipt pointing at an
/// event the server never returns is chased at most 20 batches, and the room's
/// unread dot is what it is without the queue.
#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_that_is_never_found_costs_at_most_20_requests() {
    let receipt = json!({
        "type": "m.receipt",
        "content": { "$gone": { "m.read": { fake::ME: { "ts": 1 } } } },
    });
    let sync = || {
        rooms(
            vec![message("$new1", SOMEONE), message("$new2", SOMEONE)],
            vec![receipt.clone()],
        )
    };
    // Always two more older messages, never the one the receipt is for.
    let older = || -> fake::Answer {
        let next = AtomicU64::new(0);
        Box::new(move |request| {
            if !request.path.ends_with("/messages") {
                return None;
            }
            let n = next.fetch_add(1, Ordering::Relaxed);
            let chunk = [
                message(&format!("$old{n}a"), SOMEONE),
                message(&format!("$old{n}b"), SOMEONE),
            ];
            let body =
                json!({ "chunk": chunk, "start": format!("t{n}"), "end": format!("t{}", n + 1) });
            Some(Reply::Json(body.to_string()))
        })
    };
    let unread = |client: &Client| {
        let room = client.get_room(ROOM.try_into().unwrap()).expect("the room");
        room.num_unread_notifications() > 0 || room.num_unread_messages() > 0
    };

    let server = fake::Server::answering(sync(), older()).await;
    let client = signed_in(&server, app_options(false)).await;
    // Until no more is asked for in a second.
    let mut asked = 0;
    let mut quiet = 0;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let now = asked_for_messages(&server);
        quiet = if now > 0 && now == asked {
            quiet + 1
        } else {
            0
        };
        asked = now;
        if quiet == 4 {
            break;
        }
    }
    assert!((1..=20).contains(&asked), "{asked} requests");

    let plain = fake::Server::answering(sync(), older()).await;
    let without = signed_in(&plain, WorkerOptions::agent(SecretStoreMode::File)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(asked_for_messages(&plain), 0);
    assert_eq!(unread(&client), unread(&without));
    assert!(unread(&client));
}
