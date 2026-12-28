//! What is written in a room goes out in the order it was written in, whatever each piece needs
//! on its way into the send queue: at a stand-in server that notes what comes when.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::tests::{fake_client_with_cache, live_timelines_of, timeline_where};
use crate::format::Outgoing;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixEventRx};

const ROOM: &str = "!order:localhost";
/// A message of ours that is not at hand: the user jumps to it.
const OLD: &str = "$old:localhost";
const ROUNDS: usize = 20;
/// How long the first of two texts is held right before the send queue: long enough for the second
/// to get there, if it can. (By itself it does so once in some ten or twenty times.)
const HELD: Duration = Duration::from_millis(50);
/// What the second message of a pair says.
const THEN: &str = "and then this";

struct Stage {
    server: fake::Server,
    timelines: super::Timelines,
    events: MatrixEventRx,
    _watches: (
        tokio::sync::watch::Sender<super::IgnoredSet>,
        tokio::sync::watch::Sender<u64>,
    ),
    /// The messages the server took, in order.
    taken: Arc<Mutex<Vec<String>>>,
}

impl Stage {
    async fn new() -> Self {
        let taken = Arc::new(Mutex::new(Vec::new()));
        let log = taken.clone();
        let answer = move |request: &fake::Request| {
            let path = request.path.as_str();
            if request.method == "GET" && path.contains("/state/m.room.encryption") {
                let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                return Some(fake::Reply::Status(404, none.to_string()));
            }
            // Of a message from before what the app has loaded.
            let old = super::tests::said(ROOM, OLD, fake::ME, "older", None);
            if path.contains("/context/") {
                let around = json!({
                    "event": old, "events_before": [], "events_after": [], "state": [],
                    "start": "before", "end": "after",
                });
                return Some(fake::Reply::Json(around.to_string()));
            }
            if path.contains("/event/") {
                return Some(fake::Reply::Late(old.to_string()));
            }
            if fake::asks_for_the_limit(request) {
                return Some(fake::Reply::Json(fake::UPLOADS.to_owned()));
            }
            if path.ends_with("/upload") {
                let kept = json!({ "content_uri": "mxc://localhost/picture" });
                return Some(fake::Reply::Json(kept.to_string()));
            }
            if request.method != "PUT" || !path.contains("/send/") {
                return None;
            }
            let mut log = log.lock().unwrap();
            log.push(request.body.clone());
            let sent = json!({ "event_id": format!("$sent{}:localhost", log.len()) });
            Some(fake::Reply::Json(sent.to_string()))
        };
        let rooms = json!({ "join": { ROOM: fake::joined(false, vec![]) } });
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let client = fake_client_with_cache(&server.url).await;
        let (timelines, events, watches) =
            live_timelines_of(client, &crate::matrix::left::LeftRooms::default());
        Self {
            server,
            timelines,
            events,
            _watches: watches,
            taken,
        }
    }

    /// [`Self::new`] with the room open.
    async fn open() -> Self {
        let mut stage = Self::new().await;
        stage.timelines.handle(opens()).await;
        timeline_where(&mut stage.events, ROOM, 1, |_| true).await;
        stage
    }

    /// Hands the timelines one command after the other, as the session loop does, and says
    /// whether the server took the second, which is [`THEN`], first.
    async fn overtaken(&mut self, first: MatrixCmd) -> bool {
        self.taken.lock().unwrap().clear();
        self.timelines.handle_in_session(first).await;
        self.timelines.handle_in_session(says(THEN)).await;
        self.second_was_first().await
    }

    async fn second_was_first(&mut self) -> bool {
        let both = async {
            while self.taken.lock().unwrap().len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let both = tokio::time::timeout(Duration::from_secs(20), both).await;
        if both.is_err() {
            let mut why = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                match event {
                    MatrixEvent::TextNotSent { reason, .. }
                    | MatrixEvent::FilesNotSent { reason, .. }
                    | MatrixEvent::ActionFailed(reason) => why.push(reason),
                    _ => {}
                }
            }
            for request in self.server.requests() {
                eprintln!("{} {} {}", request.method, request.path, request.query);
            }
            panic!("not both went out: {why:?}");
        }
        let taken = self.taken.lock().unwrap();
        assert_eq!(taken.iter().filter(|text| text.contains(THEN)).count(), 1);
        taken[0].contains(THEN)
    }
}

fn opens() -> MatrixCmd {
    MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 1,
    }
}

fn text(text: &str) -> Outgoing {
    crate::format::parse(text)
}

fn says(what: &str) -> MatrixCmd {
    MatrixCmd::Send {
        send: 0,
        room_id: ROOM.to_owned(),
        message: text(what),
        reply_to: None,
    }
}

/// As much as fits on two screens, with some words of it in bold.
fn long() -> String {
    "This goes on for a **while**. ".repeat(80)
}

/// Fails if the second of two was ever first, and says how often.
fn never(overtaken: usize) {
    assert_eq!(overtaken, 0, "overtaken {overtaken} times out of {ROUNDS}");
}

/// The first of two texts is long, the second is short, and they are written right after each
/// other (or both waited until the session went on).
#[tokio::test(flavor = "multi_thread")]
async fn a_long_text_goes_out_before_the_short_one_written_after_it() {
    let mut stage = Stage::open().await;
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        stage.timelines.late_members.hold_next(HELD);
        overtaken += usize::from(stage.overtaken(says(&long())).await);
    }
    never(overtaken);
}

/// The same with two short ones.
#[tokio::test(flavor = "multi_thread")]
async fn a_short_text_goes_out_before_the_one_written_after_it() {
    let mut stage = Stage::open().await;
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        stage.timelines.late_members.hold_next(HELD);
        overtaken += usize::from(stage.overtaken(says("first this")).await);
    }
    never(overtaken);
}

/// The first is written while the room is being opened, the second right as it is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_written_while_the_room_opens_goes_out_before_the_next() {
    let mut overtaken = 0;
    for _ in 0..ROUNDS {
        let mut stage = Stage::new().await;
        stage.timelines.late_members.hold_next(HELD);
        stage.timelines.handle_in_session(opens()).await;
        stage.timelines.handle_in_session(says(&long())).await;
        stage.timelines.settle_open().await;
        stage.timelines.handle_in_session(says(THEN)).await;
        overtaken += usize::from(stage.second_was_first().await);
        stage.timelines.stop().await;
    }
    never(overtaken);
}
