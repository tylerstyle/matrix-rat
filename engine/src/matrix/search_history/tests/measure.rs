//! What the run costs, on the dev server: `search_history_cost`, run by hand with
//! `MATRIX_RAT_MEASURE=1`. The search history is on by default as long as 100,000
//! messages in 100 rooms cost at most 1 GB on disk, and an hour at half a second a
//! request; measured for 1.1.0: 236 MB and 29 minutes (about 3,400 requests), plus up
//! to 23 minutes of pauses.
//!
//! Never measure with a copy of a profile that is logged in: to the server it is the
//! same device, and it would take the room keys meant for the real one.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

use super::super::HistoryRun;
use super::server::{
    account, found, homeserver, password, profile, read_up_to, say, set_topic, shut_down, size,
    stamp, until,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, spawn_app};
use crate::time::Instant;

/// What went through the relay so far: requests by kind and bytes each way, and
/// the `/messages` of each room of [`PLANS`], in its order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Tally {
    messages: u64,
    /// How long the server took for them, up to the first byte of each answer.
    messages_ms: u64,
    sync: u64,
    keys: u64,
    other: u64,
    up: u64,
    down: u64,
    per_room: Vec<u64>,
}

impl Tally {
    fn since(&self, before: &Tally) -> Tally {
        Tally {
            messages: self.messages - before.messages,
            messages_ms: self.messages_ms - before.messages_ms,
            sync: self.sync - before.sync,
            keys: self.keys - before.keys,
            other: self.other - before.other,
            up: self.up - before.up,
            down: self.down - before.down,
            per_room: self
                .per_room
                .iter()
                .zip(&before.per_room)
                .map(|(now, then)| now - then)
                .collect(),
        }
    }

    /// How long the server took for a `/messages`, on average.
    fn seconds_each(&self) -> f64 {
        self.messages_ms as f64 / 1000.0 / self.messages.max(1) as f64
    }

    fn line(&self) -> String {
        format!(
            "messages {} {:?} ({:.2} s each) sync {} keys {} other {} | up {} KB down {} KB",
            self.messages,
            self.per_room,
            self.seconds_each(),
            self.sync,
            self.keys,
            self.other,
            self.up / 1024,
            self.down / 1024
        )
    }
}

#[derive(Default)]
struct Counts {
    messages: AtomicU64,
    messages_ms: AtomicU64,
    sync: AtomicU64,
    keys: AtomicU64,
    other: AtomicU64,
    up: AtomicU64,
    down: AtomicU64,
    /// Connections whose requests could no longer be told apart (a body sent in
    /// chunks): their requests are not counted.
    lost: AtomicU64,
    /// The rooms of [`PLANS`] (their ids, in memory only) and their `/messages`.
    rooms: std::sync::Mutex<Vec<(String, u64)>>,
}

impl Counts {
    fn tally(&self) -> Tally {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        Tally {
            messages: get(&self.messages),
            messages_ms: get(&self.messages_ms),
            sync: get(&self.sync),
            keys: get(&self.keys),
            other: get(&self.other),
            up: get(&self.up),
            down: get(&self.down),
            per_room: self.rooms.lock().unwrap().iter().map(|r| r.1).collect(),
        }
    }

    /// Counts a request by its head; the length of its body (`None` if it cannot
    /// be known) and whether it is a `/messages`. Only the kind (and the room of a
    /// `/messages`) is kept, never the path.
    fn request(&self, head: &[u8]) -> Option<(u64, bool)> {
        let head = String::from_utf8_lossy(head);
        let mut lines = head.split("\r\n").filter(|line| !line.is_empty());
        let mut first = lines.next()?.split(' ');
        let (_method, target) = (first.next()?, first.next()?);
        let path = target.split('?').next().unwrap_or_default();
        let kind = if path.ends_with("/messages") {
            let room = path
                .rsplit('/')
                .nth(1)
                .unwrap_or_default()
                .replace("%21", "!")
                .replace("%3A", ":")
                .replace("%3a", ":");
            if let Some(entry) = self.rooms.lock().unwrap().iter_mut().find(|r| r.0 == room) {
                entry.1 += 1;
            }
            &self.messages
        } else if path.contains("/sync") {
            &self.sync
        } else if path.contains("/keys/") || path.contains("/room_keys/") {
            &self.keys
        } else {
            &self.other
        };
        kind.fetch_add(1, Ordering::Relaxed);
        let messages = std::ptr::eq(kind, &self.messages);
        let mut length = 0;
        for line in lines {
            let line = line.to_ascii_lowercase();
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse().ok()?;
            } else if line.starts_with("transfer-encoding:") {
                return None;
            }
        }
        Some((length, messages))
    }
}

/// A test-only TCP relay in front of the dev server that counts what goes through.
struct Relay {
    url: String,
    counts: Arc<Counts>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start(upstream: &str) -> Self {
        let upstream = upstream
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let counts = Arc::new(Counts::default());
        let task = tokio::spawn({
            let counts = counts.clone();
            async move {
                while let Ok((client, _)) = listener.accept().await {
                    let counts = counts.clone();
                    let upstream = upstream.clone();
                    tokio::spawn(async move {
                        let Ok(server) = TcpStream::connect(&upstream).await else {
                            return;
                        };
                        let (from_client, to_client) = client.into_split();
                        let (from_server, to_server) = server.into_split();
                        let asked = Asked::default();
                        tokio::join!(
                            pump(from_client, to_server, counts.clone(), asked.clone(), true),
                            pump(from_server, to_client, counts, asked, false),
                        );
                    });
                }
            }
        });
        Self { url, counts, task }
    }

    fn tally(&self) -> Tally {
        self.counts.tally()
    }
}

/// The requests of a connection whose answers have not begun yet, in order:
/// when each `/messages` went (`None` for the others).
type Asked = Arc<std::sync::Mutex<std::collections::VecDeque<Option<Instant>>>>;

/// Copies one way; `up`: from the client, whose requests are counted. A client
/// asks again on a connection only once it has the whole answer, so what comes
/// from the server while a request waits is the start of its answer.
async fn pump(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    counts: Arc<Counts>,
    asked: Asked,
    up: bool,
) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut head = Vec::new();
    let mut body_left = 0u64;
    let mut lost = false;
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if up {
            counts.up.fetch_add(n as u64, Ordering::Relaxed);
            let mut data = &buf[..n];
            while !data.is_empty() && !lost {
                if body_left > 0 {
                    let take = data.len().min(body_left as usize);
                    body_left -= take as u64;
                    data = &data[take..];
                    continue;
                }
                head.push(data[0]);
                data = &data[1..];
                if head == b"\r\n" {
                    head.clear();
                } else if head.ends_with(b"\r\n\r\n") {
                    match counts.request(&head) {
                        Some((length, messages)) => {
                            body_left = length;
                            asked.lock().unwrap().push_back(messages.then(Instant::now));
                        }
                        None => {
                            lost = true;
                            counts.lost.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    head.clear();
                } else if head.len() > 64 * 1024 {
                    lost = true;
                    counts.lost.fetch_add(1, Ordering::Relaxed);
                }
            }
        } else {
            counts.down.fetch_add(n as u64, Ordering::Relaxed);
            if let Some(Some(went)) = asked.lock().unwrap().pop_front() {
                let ms = u64::try_from(went.elapsed().as_millis()).unwrap_or(u64::MAX);
                counts.messages_ms.fetch_add(ms, Ordering::Relaxed);
            }
        }
        if to.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}

#[test]
fn the_relay_counts_requests_by_kind_and_skips_bodies() {
    let counts = Counts::default();
    let body = "{\"a\":\"GET /x/messages HTTP/1.1\"}";
    let head = format!(
        "POST /_matrix/client/v3/keys/query HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    assert_eq!(
        counts.request(head.as_bytes()),
        Some((body.len() as u64, false))
    );
    let head = "GET /_matrix/client/v3/rooms/x/messages?dir=b HTTP/1.1\r\nhost: h\r\n\r\n";
    assert_eq!(counts.request(head.as_bytes()), Some((0, true)));
    let head = "PUT /_matrix/client/v3/x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
    assert_eq!(counts.request(head.as_bytes()), None);
    let tally = counts.tally();
    assert_eq!((tally.messages, tally.keys, tally.other), (1, 1, 1));
    // `/messages` of a room of the plan are counted for it too.
    *counts.rooms.lock().unwrap() = vec![("!a:x".to_owned(), 0), ("!b:x".to_owned(), 0)];
    let head = "GET /_matrix/client/v3/rooms/%21b%3Ax/messages?dir=b HTTP/1.1\r\n\r\n";
    counts.request(head.as_bytes());
    assert_eq!(counts.tally().per_room, [0, 1]);
}

/// A room of the measurement: `messages` messages, then `topics` topic changes.
/// `marks`: depths (counted in messages from the newest) whose message holds a
/// word of its own, to tell by searching how far back the run reached. `read`: the
/// worker's user has read it to the end (a lurker has no receipt in it).
struct Plan {
    name: &'static str,
    messages: usize,
    topics: usize,
    marks: &'static [usize],
    read: bool,
}

const PLANS: &[Plan] = &[
    Plan {
        name: "busy",
        messages: 5000,
        topics: 0,
        marks: &[100, 1000, 2000, 3000, 4000, 5000],
        read: true,
    },
    Plan {
        name: "mediuma",
        messages: 1000,
        topics: 0,
        marks: &[100, 500, 1000],
        read: true,
    },
    Plan {
        name: "mediumb",
        messages: 1000,
        topics: 0,
        marks: &[100, 500, 1000],
        read: false,
    },
    Plan {
        name: "quieta",
        messages: 20,
        topics: 0,
        marks: &[20],
        read: true,
    },
    Plan {
        name: "quietb",
        messages: 20,
        topics: 0,
        marks: &[20],
        read: true,
    },
    Plan {
        name: "quietc",
        messages: 20,
        topics: 0,
        marks: &[20],
        read: true,
    },
    Plan {
        name: "quietd",
        messages: 20,
        topics: 0,
        marks: &[20],
        read: true,
    },
    Plan {
        name: "quiete",
        messages: 20,
        topics: 0,
        marks: &[20],
        read: true,
    },
    Plan {
        name: "stateonly",
        messages: 1,
        topics: 2000,
        marks: &[1],
        read: true,
    },
];

fn mark(plan: &Plan, depth: usize, stamp: u128) -> String {
    format!("m{}d{depth}x{stamp}", plan.name)
}

const FILLER: &str = "The quick brown fox jumps over the lazy dog while the rat \
    reads its messages in the terminal, one line after another, and keeps an eye on \
    the clock because the night is long and the queue is longer still.";

/// The text of message `i` (0 is the oldest): 100 to 200 characters.
fn text(plan: &Plan, i: usize, stamp: u128) -> String {
    let depth = plan.messages - i;
    let mark = if plan.marks.contains(&depth) {
        format!("{} ", mark(plan, depth, stamp))
    } else {
        String::new()
    };
    let filler = &FILLER[..60 + (i * 37) % 90];
    format!("{mark}message {i} of the {} room. {filler}", plan.name)
}

/// A fills the room, which B has joined already, so all of it is older than B's
/// join. The room and its last event.
async fn fill(
    a: &matrix_sdk::Client,
    plan: &Plan,
    room_id: OwnedRoomId,
    stamp: u128,
) -> (OwnedRoomId, OwnedEventId) {
    let room = a.get_room(&room_id).expect("A's room");
    let ahead = 4;
    futures::stream::iter(0..plan.messages.saturating_sub(1))
        .map(|i| say(&room, text(plan, i, stamp)))
        .buffer_unordered(ahead)
        .collect::<Vec<_>>()
        .await;
    let mut last = say(&room, text(plan, plan.messages - 1, stamp)).await;
    if plan.topics > 0 {
        futures::stream::iter(0..plan.topics - 1)
            .map(|n| set_topic(&room, n))
            .buffer_unordered(ahead)
            .collect::<Vec<_>>()
            .await;
        last = set_topic(&room, plan.topics).await;
    }
    (room_id, last)
}

/// For each room, the deepest of its marks that a search finds (0: none).
async fn reached(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    generation: &mut u64,
    stamp: u128,
) -> Vec<usize> {
    let mut deepest = Vec::new();
    for plan in PLANS {
        let mut depth = 0;
        for &mark_depth in plan.marks {
            *generation += 1;
            if found(handle, events, *generation, &mark(plan, mark_depth, stamp)).await > 0 {
                depth = depth.max(mark_depth);
            }
        }
        deepest.push(depth);
    }
    deepest
}

/// The marks a run should reach: the busy room's 3 000th message (of 3 900 fetched),
/// the others' oldest.
fn deepest_due(plan: &Plan) -> usize {
    if plan.messages > 130 * 30 {
        3000
    } else {
        plan.messages
    }
}

/// Until a search finds the mark each room's walk should reach, up to 5 minutes:
/// how long after the run's end that was. The SDK indexes what is fetched one batch
/// at a time, in a task of its own, so the index can lag behind the run.
async fn until_indexed(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    generation: &mut u64,
    stamp: u128,
) -> String {
    let start = Instant::now();
    let mut due: Vec<&Plan> = PLANS.iter().collect();
    while start.elapsed() < Duration::from_secs(300) {
        let mut left = Vec::new();
        for plan in due {
            *generation += 1;
            let word = mark(plan, deepest_due(plan), stamp);
            if found(handle, events, *generation, &word).await == 0 {
                left.push(plan);
            }
        }
        if left.is_empty() {
            return format!("{} s after the run", start.elapsed().as_secs());
        }
        due = left;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let names: Vec<&str> = due.iter().map(|plan| plan.name).collect();
    format!("not after 300 s ({names:?} short)")
}

/// Until no `/messages` has gone out for `quiet`; when the last one went, from
/// `start`. Other events are dropped meanwhile.
async fn until_quiet(
    relay: &Relay,
    events: &mut crate::matrix::MatrixEventRx,
    start: Instant,
    quiet: Duration,
) -> Duration {
    let mut last = relay.tally().messages;
    let mut since = Instant::now();
    while start.elapsed() < Duration::from_secs(30 * 60) {
        tokio::time::sleep(Duration::from_millis(250)).await;
        while events.try_recv().is_ok() {}
        let now = relay.tally().messages;
        if now != last {
            last = now;
            since = Instant::now();
        } else if since.elapsed() >= quiet {
            break;
        }
    }
    since.duration_since(start)
}

/// Until the run is done; how long it went from `Running`.
async fn until_done(events: &mut crate::matrix::MatrixEventRx) -> Duration {
    let mut running = None;
    until(events, 60 * 60, "the run's end", |event| match event {
        MatrixEvent::SearchHistory(HistoryRun::Running { .. }) => {
            running.get_or_insert_with(Instant::now);
            None
        }
        MatrixEvent::SearchHistory(HistoryRun::Done { .. }) => {
            Some(running.expect("Running before Done").elapsed())
        }
        MatrixEvent::SearchHistory(HistoryRun::Stopped) => panic!("the run stopped"),
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures, with MATRIX_RAT_MEASURE=1 and a local homeserver"]
async fn search_history_cost() {
    if std::env::var("MATRIX_RAT_MEASURE").as_deref() != Ok("1") {
        return;
    }
    let homeserver = homeserver();
    let stamp = stamp();
    let a = account(&homeserver, &format!("costa{stamp}")).await;
    let b_name = format!("costb{stamp}");
    let b = account(&homeserver, &b_name).await;
    let filling = Instant::now();
    // One after another: a room's id is the hash of its create event, and two made
    // by A in the same millisecond would be the same room.
    let mut made = Vec::new();
    for _ in PLANS {
        made.push(super::server::shared_room(&a, &b).await);
    }
    let filled = futures::future::join_all(
        PLANS
            .iter()
            .zip(made)
            .map(|(plan, room_id)| fill(&a, plan, room_id, stamp)),
    )
    .await;
    let room_ids: Vec<(String, u64)> = filled
        .iter()
        .map(|(room_id, _)| (room_id.to_string(), 0))
        .collect();
    for (plan, (room_id, last)) in PLANS.iter().zip(filled) {
        if plan.read {
            read_up_to(&b, &room_id, last).await;
        }
    }
    let fill_s = filling.elapsed().as_secs();
    let events_sent: usize = PLANS.iter().map(|p| p.messages + p.topics).sum();
    drop(b);

    let relay = Relay::start(&homeserver).await;
    *relay.counts.rooms.lock().unwrap() = room_ids;
    let (root, paths) = profile("history-cost");
    let mut generation = 0;

    // 1. Search history off: what the latest-event and read-receipt backfills
    //    cost at the start, with previews on as the app has them.
    let start = Instant::now();
    let (handle, mut events) = spawn_app(paths.clone(), false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: relay.url.clone(),
        username: b_name.clone(),
        password: password(&b_name).into(),
    });
    until(&mut events, 60, "the login", |event| {
        matches!(event, MatrixEvent::LoggedIn { .. }).then_some(())
    })
    .await;
    handle.send(MatrixCmd::Previews(true));
    until(&mut events, 120, "the room list", |event| {
        matches!(event, MatrixEvent::CaughtUp).then_some(())
    })
    .await;
    let side_s = until_quiet(&relay, &mut events, start, Duration::from_secs(10)).await;
    let step1 = relay.tally();
    let disk1 = size(&root);
    let reached1 = reached(&handle, &mut events, &mut generation, stamp).await;

    // 2. Switched on in the middle of the session.
    let before = relay.tally();
    handle.send(MatrixCmd::SearchHistory { enabled: true });
    let run2 = until_done(&mut events).await;
    let step2 = relay.tally().since(&before);
    let indexed = until_indexed(&handle, &mut events, &mut generation, stamp).await;
    let disk2 = size(&root);
    let reached2 = reached(&handle, &mut events, &mut generation, stamp).await;
    // The index has settled: its mark goes (`SETTLE` after the run).
    let mark = paths.search_dir().join(super::super::INDEXING);
    let settling = Instant::now();
    while mark.exists() && settling.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(!mark.exists(), "the mark stayed");
    shut_down(handle, events).await;

    // 3. A later start on the same profile: the store alone, without the SDK's
    //    sweep.
    let before = relay.tally();
    let (handle, mut events) = spawn_app(paths.clone(), true);
    let run3 = until_done(&mut events).await;
    let step3 = relay.tally().since(&before);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let disk3 = size(&root);
    let reached3 = reached(&handle, &mut events, &mut generation, stamp).await;
    shut_down(handle, events).await;

    // 4. A start after a session that ended before the index settled: the SDK
    //    indexes the stored events again, and its sweep is stopped there.
    std::fs::write(&mark, b"").unwrap();
    let before = relay.tally();
    let (handle, mut events) = spawn_app(paths, true);
    let run4 = until_done(&mut events).await;
    let step4 = relay.tally().since(&before);
    let reached4 = reached(&handle, &mut events, &mut generation, stamp).await;
    shut_down(handle, events).await;
    let lost = relay.counts.lost.load(Ordering::Relaxed);
    drop(relay);
    let _ = std::fs::remove_dir_all(root);

    // The estimate for 100 000 events in 100 rooms (see the design). A request
    // brings 30 events, and each room ends with one that brings fewer; the gate
    // counts them at 0.5 s each, one after another (our walk takes one room at a
    // time). Apart from that, the pacing: the SDK's sweep waits 1 s between the
    // rooms it has yet to finish, each week, and our walk 1 s between rooms. The
    // disk: what step 2 added, per event it fetched (full batches, so a little
    // low).
    let fetched2 = (step2.messages * 30).max(1);
    let per_event = disk2.saturating_sub(disk1) as f64 / fetched2 as f64;
    let down_per_event = step2.down as f64 / fetched2 as f64;
    let requests_100k = 100_000.0 / 30.0 + 100.0;
    let minutes = |s_each: f64| requests_100k * s_each / 60.0;
    let pacing_100k = (13.0 * 99.0 + 99.0) / 60.0;
    let disk_100k_mb = 100_000.0 * per_event / 1e6;
    println!(
        "search_history_cost: filled {events_sent} events in {} rooms in {fill_s} s; \
         step 1 (off, previews on) {} in {:.0} s, disk {} KB, reached {reached1:?}; \
         step 2 (on) {} in {:.0} s, all indexed {indexed}, disk +{} KB, \
         reached {reached2:?}, \
         {per_event:.0} B on disk and {down_per_event:.0} B down per event fetched; \
         step 3 (restart) {} in {:.0} s, disk +{} KB, reached {reached3:?}; \
         step 4 (restart, index redone) {} in {:.0} s, reached {reached4:?}; \
         lost connections {lost}",
        PLANS.len(),
        step1.line(),
        side_s.as_secs_f64(),
        disk1 / 1024,
        step2.line(),
        run2.as_secs_f64(),
        disk2.saturating_sub(disk1) / 1024,
        step3.line(),
        run3.as_secs_f64(),
        disk3.saturating_sub(disk2) / 1024,
        step4.line(),
        run4.as_secs_f64(),
    );
    println!(
        "search_history_cost: 100k events in 100 rooms: about {requests_100k:.0} \
         requests, {disk_100k_mb:.0} MB, {:.0} min at 0.5 s/request ({:.0} min at the \
         measured {:.2} s), plus up to {pacing_100k:.0} min of pacing; \
         gate (1 GB, 60 min): {}",
        minutes(0.5),
        minutes(step2.seconds_each()),
        step2.seconds_each(),
        if disk_100k_mb > 1000.0 || minutes(0.5) > 60.0 {
            "OVER, the default goes back to the user"
        } else {
            "within"
        }
    );
    // Loose bounds only: times on a shared dev server vary.
    let rooms = PLANS.len() as u64;
    assert!(step1.messages <= rooms * 20 + 2000 / 30 + 10, "{step1:?}");
    assert!(step2.messages <= rooms * (10 + 130), "{step2:?}");
    assert!(step2.messages > 0, "{step2:?}");
    // Our walk reaches what the SDK's sweep alone does not.
    assert!(reached2[0] >= 3000, "{reached2:?}");
    assert!(step3.messages <= rooms, "{step3:?}");
    assert!(step4.messages <= rooms, "{step4:?}");
    assert_eq!(reached4, reached2);
    assert_eq!(lost, 0);
}
