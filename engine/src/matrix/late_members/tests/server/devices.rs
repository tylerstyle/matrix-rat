//! LOOK: whether somebody who was in the room before can read our first message after a start on
//! a device they logged in on while we were away.

use std::collections::HashMap;
use std::time::Instant;

use matrix_sdk::deserialized_responses::TimelineEventKind;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::*;

/// The way between ann's app and the server: says what was asked and when, can be cut, and slow.
struct Way {
    url: String,
    cut: watch::Sender<bool>,
    slow: Arc<Mutex<HashMap<&'static str, Duration>>>,
    asked: Arc<Mutex<Vec<Asked>>>,
}

#[derive(Clone)]
struct Asked {
    what: &'static str,
    bob: bool,
    at: Instant,
    answered: Option<Instant>,
}

fn kind(head: &str, body: &str) -> &'static str {
    let first = head.lines().next().unwrap_or_default();
    if first.contains("/sync") {
        if body.contains("\"conn_id\":\"encryption\"") {
            "encryption sync"
        } else if body.contains("\"conn_id\":\"room-list\"") {
            "room list sync"
        } else {
            "other sync"
        }
    } else if first.contains("/keys/query") {
        "keys/query"
    } else if first.contains("/keys/claim") {
        "keys/claim"
    } else if first.contains("/sendToDevice/m.room.encrypted") {
        "room key"
    } else if first.contains("/send/m.room.encrypted") {
        "message"
    } else if first.contains("/members") {
        "members"
    } else {
        "other"
    }
}

async fn carry(
    mut client: TcpStream,
    server: String,
    bob: String,
    mut cut: watch::Receiver<bool>,
    slow: Arc<Mutex<HashMap<&'static str, Duration>>>,
    asked: Arc<Mutex<Vec<Asked>>>,
) {
    let work = async {
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        let head_end = loop {
            if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            let n = client.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            data.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while data.len() < head_end + length {
            let n = client.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            data.extend_from_slice(&chunk[..n]);
        }
        let body = String::from_utf8_lossy(&data[head_end..]).into_owned();
        let what = kind(&head, &body);
        let number = {
            let mut asked = asked.lock().unwrap();
            asked.push(Asked {
                what,
                bob: body.contains(&bob),
                at: Instant::now(),
                answered: None,
            });
            asked.len() - 1
        };
        let mut request: String = head
            .trim_end()
            .lines()
            .filter(|line| !line.to_ascii_lowercase().starts_with("connection:"))
            .map(|line| format!("{line}\r\n"))
            .collect();
        request.push_str("Connection: close\r\n\r\n");
        let mut upstream = TcpStream::connect(&server).await.ok()?;
        upstream.write_all(request.as_bytes()).await.ok()?;
        upstream.write_all(&data[head_end..]).await.ok()?;
        let mut answer = Vec::new();
        upstream.read_to_end(&mut answer).await.ok()?;
        let wait = slow.lock().unwrap().get(what).copied();
        let all = slow.lock().unwrap().get("all").copied();
        tokio::time::sleep(wait.or(all).unwrap_or_default()).await;
        if let Some(asked) = asked.lock().unwrap().get_mut(number) {
            asked.answered = Some(Instant::now());
        }
        client.write_all(&answer).await.ok()?;
        client.shutdown().await.ok()
    };
    tokio::select! {
        _ = work => {}
        _ = cut.wait_for(|cut| *cut) => {}
    }
}

impl Way {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = homeserver().trim_start_matches("http://").to_owned();
        let (cut, is_cut) = watch::channel(false);
        let slow = Arc::new(Mutex::new(HashMap::new()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn({
            let (slow, asked) = (slow.clone(), asked.clone());
            async move {
                while let Ok((client, _)) = listener.accept().await {
                    tokio::spawn(carry(
                        client,
                        server.clone(),
                        "latebob".to_owned(),
                        is_cut.clone(),
                        slow.clone(),
                        asked.clone(),
                    ));
                }
            }
        });
        Self {
            url,
            cut,
            slow,
            asked,
        }
    }

    fn slow(&self, what: &[(&'static str, u64)]) {
        *self.slow.lock().unwrap() = what
            .iter()
            .map(|(what, ms)| (*what, Duration::from_millis(*ms)))
            .collect();
    }

    /// When what was asked first, and answered, since `from`, in milliseconds.
    fn first(&self, what: &str, bob: bool, from: Instant) -> String {
        let asked = self.asked.lock().unwrap();
        let ms = |at: Instant| at.saturating_duration_since(from).as_millis();
        asked
            .iter()
            .find(|asked| asked.what == what && asked.at >= from && (!bob || asked.bob))
            .map_or("never".to_owned(), |asked| {
                let answered = asked
                    .answered
                    .map_or("-".to_owned(), |at| ms(at).to_string());
                format!("{}..{answered}", ms(asked.at))
            })
    }
}

/// Bob on another device: what it reads.
struct Device {
    client: Client,
    /// The text of what came, or nothing if it could not be read.
    came: UnboundedReceiver<Option<String>>,
    syncing: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn new((name, password): &(String, String)) -> Self {
        let client = another_login(name, password).await;
        let (tell, came) = unbounded_channel();
        client.add_event_handler({
            let tell = tell.clone();
            move |event: OriginalSyncRoomMessageEvent| {
                let tell = tell.clone();
                async move {
                    let _ = tell.send(Some(event.content.body().to_owned()));
                }
            }
        });
        client.add_event_handler(move |_: OriginalSyncRoomEncryptedEvent| {
            let tell = tell.clone();
            async move {
                let _ = tell.send(None);
            }
        });
        let syncing = tokio::spawn({
            let client = client.clone();
            async move {
                let _ = client
                    .sync(matrix_sdk::config::SyncSettings::default())
                    .await;
            }
        });
        Self {
            client,
            came,
            syncing,
        }
    }

    /// How many of the encrypted messages from before it logged in it can read, and cannot.
    async fn earlier(&self, room: &RoomId) -> (usize, usize) {
        let room = self.client.get_room(room).expect("bob's room");
        let options = matrix_sdk::room::MessagesOptions::backward();
        let page = room.messages(options).await.expect("the messages");
        let count = |wanted: fn(&TimelineEventKind) -> bool| {
            page.chunk
                .iter()
                .filter(|event| wanted(&event.kind))
                .count()
        };
        (
            count(|kind| matches!(kind, TimelineEventKind::Decrypted(_))),
            count(|kind| matches!(kind, TimelineEventKind::UnableToDecrypt { .. })),
        )
    }

    /// What became of the next message, which is `text`.
    async fn gets(&mut self, text: &str) -> &'static str {
        match tokio::time::timeout(Duration::from_secs(100), self.came.recv()).await {
            Ok(Some(Some(came))) if came == text => "read",
            Ok(Some(Some(_))) => "another message",
            Ok(Some(None)) => "NOT READABLE",
            Ok(None) => "bob is gone",
            Err(_) => "did not come",
        }
    }

    async fn end(self) {
        self.syncing.abort();
        let _ = self.client.matrix_auth().logout().await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Written {
    AtOnce,
    CaughtUp,
    Waited,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Away {
    Closed,
    NoNetwork,
}

const NORMAL: &[(&str, u64)] = &[];
const SLOW: &[(&str, u64)] = &[("all", 1500)];
const LATE_ENCRYPTION: &[(&str, u64)] = &[("encryption sync", 5000)];
const NO_ENCRYPTION: &[(&str, u64)] = &[("encryption sync", 60_000)];

async fn rounds(
    name: &str,
    away: Away,
    written: Written,
    slow: &[(&'static str, u64)],
    count: usize,
) {
    let way = Way::new().await;
    let mut stage = Stage::at(&format!("dev-{name}"), way.url.clone()).await;
    let room = stage.room("Devices").await;
    let there = stage.bob_joins(&room).await;
    stage.bob_writes(&there, "bob is here", true).await;
    stage.open(&room).await;
    stage.write(&room, "before").await;
    assert!(stage.bob_reads("before").await);
    let mut could = 0;
    for n in 0..count {
        let text = format!("hello {n}");
        if written == Written::Waited || away == Away::NoNetwork {
            way.cut.send_replace(true);
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if written == Written::Waited {
            stage.write(&room, &text).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if away == Away::Closed {
            stage.stop().await;
        }
        let mut device = Device::new(&stage.bobs).await;
        // (That a device can fail to read: what was written before its login.)
        let earlier = device.earlier(&room).await;
        way.slow(slow);
        way.cut.send_replace(false);
        let from = Instant::now();
        if away == Away::Closed {
            stage.start();
        }
        match (written, away) {
            (Written::Waited, _) => {}
            (Written::AtOnce, Away::Closed) => {
                wait_for(&mut stage.events, "ann's session", |e| {
                    matches!(e, MatrixEvent::LoggedIn { .. })
                })
                .await;
            }
            (Written::AtOnce, Away::NoNetwork) => {
                // As soon as anything is answered.
                let began = Instant::now();
                while began.elapsed() < Duration::from_secs(120)
                    && !way.asked.lock().unwrap().iter().any(|asked| {
                        asked.what == "room list sync"
                            && asked.answered.is_some_and(|at| at >= from)
                    })
                {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
            (Written::CaughtUp, _) => stage.caught_up().await,
        }
        if written != Written::Waited {
            stage.write(&room, &text).await;
        }
        let got = device.gets(&text).await;
        could += usize::from(got == "read");
        println!(
            "LOOK {name} {n}: {got}; earlier ones (read, not) {earlier:?}; asked..answered in ms: room list {}, encryption {}, bob's keys {}, room key {}, message {}",
            way.first("room list sync", false, from),
            way.first("encryption sync", false, from),
            way.first("keys/query", true, from),
            way.first("room key", false, from),
            way.first("message", false, from),
        );
        way.slow(NORMAL);
        device.end().await;
        // Ann knows of the logout, and has nothing under way.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("LOOK {name}: {could} of {count} could be read on the new device");
    stage.end().await;
}

fn count() -> usize {
    std::env::var("LOOK_ROUNDS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(10)
}

macro_rules! looks {
    ($($name:ident: $away:expr, $written:expr, $slow:expr;)*) => {$(
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "needs a local homeserver"]
        async fn $name() {
            rounds(stringify!($name), $away, $written, $slow, count()).await;
        }
    )*};
}

looks! {
    look_closed_at_once: Away::Closed, Written::AtOnce, NORMAL;
    look_closed_caught_up: Away::Closed, Written::CaughtUp, NORMAL;
    look_closed_waited: Away::Closed, Written::Waited, NORMAL;
    look_closed_at_once_slow: Away::Closed, Written::AtOnce, SLOW;
    look_closed_waited_slow: Away::Closed, Written::Waited, SLOW;
    look_closed_at_once_late_encryption: Away::Closed, Written::AtOnce, LATE_ENCRYPTION;
    look_closed_at_once_no_encryption: Away::Closed, Written::AtOnce, NO_ENCRYPTION;
    look_closed_waited_no_encryption: Away::Closed, Written::Waited, NO_ENCRYPTION;
    look_network_at_once: Away::NoNetwork, Written::AtOnce, NORMAL;
    look_network_waited: Away::NoNetwork, Written::Waited, NORMAL;
    look_network_waited_slow: Away::NoNetwork, Written::Waited, SLOW;
    look_network_waited_late_encryption: Away::NoNetwork, Written::Waited, LATE_ENCRYPTION;
}
