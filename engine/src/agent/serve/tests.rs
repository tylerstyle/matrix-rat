//! `serve` with the test in the worker's place: a pair of channels instead of the SDK,
//! and a real socket in a folder of the test's own.

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::{AsyncWriteExt, Interest};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::listeners::News;
use super::*;
use crate::agent::client::{ClientError, Conn, Listener};
use crate::agent::proto::{self, Code, LineReader, Msg, Read, Refusal, Request, Upload};
use crate::agent::testing::{BOT, Dir, Fake, ROOM, ROOM_NAME, quick, room};
use crate::matrix::{AgentCmd, AgentEvent, MatrixEvent};

/// The refusal a request ended with.
pub(super) fn refusal<T>(result: Result<T, ClientError>) -> Refusal {
    match result {
        Err(ClientError::Refused(refusal)) => refusal,
        Err(other) => panic!("not a refusal: {other:?}"),
        Ok(_) => panic!("not refused"),
    }
}

pub(super) async fn next(listener: &mut Listener) -> Result<Msg, ClientError> {
    tokio::time::timeout(Duration::from_secs(10), listener.next())
        .await
        .expect("the stream says something in time")
}

/// A listener on the room, with `there` as what the room held before it listened.
pub(super) async fn listening(fake: &mut Fake, there: Vec<Msg>) -> Listener {
    let socket = fake.socket.clone();
    let (listener, ()) = tokio::join!(
        async move { Conn::open(&socket).await.unwrap().listen(ROOM).await },
        async {
            match fake.asked().await {
                AgentCmd::Watch { room_id } => assert_eq!(room_id, ROOM),
                other => panic!("not a watch: {other:?}"),
            }
            fake.watched(there);
        }
    );
    listener.expect("listening")
}

/// A connection that speaks the protocol by hand.
pub(super) struct Raw {
    pub(super) lines: LineReader<OwnedReadHalf>,
    pub(super) writer: OwnedWriteHalf,
}

impl Raw {
    pub(super) async fn open(socket: &Path) -> Self {
        let (reader, writer) = UnixStream::connect(socket).await.unwrap().into_split();
        Self {
            lines: LineReader::new(reader, proto::MAX_REPLY_LINE),
            writer,
        }
    }

    pub(super) async fn say(&mut self, line: &str) {
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    pub(super) async fn hear(&mut self) -> Read {
        tokio::time::timeout(Duration::from_secs(10), self.lines.next(None, None))
            .await
            .expect("an answer in time")
            .unwrap_or(Read::Eof)
    }

    pub(super) async fn line(&mut self) -> String {
        match self.hear().await {
            Read::Line(line) => line,
            other => panic!("not a line: {other:?}"),
        }
    }

    /// Waits until `serve` has closed the connection. Nothing is read for it: whoever reads
    /// makes room for `serve` to go on writing.
    pub(super) async fn hung_up(&self) {
        let closed = async {
            let ready = async || self.writer.ready(Interest::WRITABLE).await.unwrap();
            while !ready().await.is_write_closed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), closed)
            .await
            .expect("the connection is closed in time");
    }

    /// The next so many bytes, which are no line.
    pub(super) async fn bytes(&mut self, count: usize) -> std::io::Result<Vec<u8>> {
        self.lines.bytes(count, Duration::from_secs(10)).await
    }

    /// Asks for the file of a message and hears which message that is.
    pub(super) async fn offered(&mut self, event_id: &str) -> Map<String, Value> {
        let request = Request::Download {
            room: ROOM.into(),
            event_id: event_id.into(),
        };
        self.say(&request.line()).await;
        self.header().await
    }

    /// Says that it has a file, and hears that its bytes are wanted.
    pub(super) async fn announce(&mut self, about: Upload) {
        let count = about.bytes;
        self.say(&Request::Upload(about).line()).await;
        let header = self.header().await;
        assert_eq!(
            (&header["room"], &header["wants"]),
            (&ROOM.into(), &count.into())
        );
    }

    /// The next bytes, which are no line.
    pub(super) async fn give(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
    }

    /// The next line, which has to say that all is well.
    pub(super) async fn header(&mut self) -> Map<String, Value> {
        let line = self.line().await;
        match proto::parse_header(&line) {
            Some(Ok(header)) => header,
            _ => panic!("refused: {line}"),
        }
    }

    /// The refusal the next line holds.
    pub(super) async fn refused(&mut self) -> Refusal {
        let line = self.line().await;
        match proto::parse_header(&line) {
            Some(Err(refusal)) => refusal,
            _ => panic!("not a refusal: {line}"),
        }
    }
}

#[tokio::test]
async fn one_connection_too_many_is_told_so_and_a_free_place_is_used_again() {
    let limits = Limits {
        connections: 2,
        ..quick()
    };
    let mut fake = Fake::ready("many", limits).await;
    let mut first = Conn::open(&fake.socket).await.unwrap();
    first.rooms().await.unwrap();
    let mut second = Conn::open(&fake.socket).await.unwrap();
    second.rooms().await.unwrap();
    for _ in 0..3 {
        let third = Conn::open(&fake.socket).await.unwrap().rooms().await;
        assert_eq!(refusal(third).code, Code::Busy);
    }
    // Those who are in go on.
    first.rooms().await.unwrap();
    second.rooms().await.unwrap();
    drop(second);
    // A place is free once `serve` has seen the other one go.
    let again = async {
        loop {
            match Conn::open(&fake.socket).await.unwrap().rooms().await {
                Ok(rooms) => return rooms,
                Err(ClientError::Refused(refusal)) if refusal.code == Code::Busy => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(other) => panic!("{other:?}"),
            }
        }
    };
    let rooms = tokio::time::timeout(Duration::from_secs(5), again)
        .await
        .expect("a free place is used again");
    assert_eq!(rooms.len(), 1);
    assert!(fake.asked_nothing());
    fake.stop().await;
}

#[tokio::test]
async fn without_a_session_serve_does_not_start_and_tries_no_login() {
    for (name, event) in [
        ("nologin", Some(MatrixEvent::NeedLogin { reason: None })),
        (
            "damaged",
            Some(MatrixEvent::NeedLogin {
                reason: Some("The saved session file is damaged".into()),
            }),
        ),
        (
            "locked",
            Some(MatrixEvent::Blocked {
                hold: crate::matrix::Hold::Keyring,
                reason: "System keyring is locked.".into(),
            }),
        ),
        (
            "unusable",
            Some(MatrixEvent::Blocked {
                hold: crate::matrix::Hold::Unusable,
                reason: "The saved session file is damaged".into(),
            }),
        ),
        (
            "reauth",
            Some(MatrixEvent::NeedReauth {
                target: crate::matrix::ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: BOT.into(),
                    device_id: "DEVICE".into(),
                    kind: crate::matrix::ReauthKind::Password,
                    client_id: None,
                },
                reason: "expired".into(),
            }),
        ),
        ("gone", None),
    ] {
        let dir = Dir::new(name);
        let socket = dir.path().join("run").join("t.sock");
        let (matrix, mut commands) = MatrixHandle::for_test();
        let (events, received) = crate::matrix::matrix_event_channel();
        let expected = match event {
            Some(MatrixEvent::Blocked { hold, reason }) => {
                events.send(MatrixEvent::Blocked { hold, reason }).unwrap();
                End::Held(hold)
            }
            Some(event) => {
                events.send(event).unwrap();
                End::NeedLogin
            }
            None => End::WorkerGone,
        };
        drop(events);
        let outcome = Served::begin(matrix, received, &socket, quick()).await;
        match outcome {
            Err(StartError::Session(end)) => assert_eq!(end, expected, "{name}"),
            Err(other) => panic!("{name}: {other:?}"),
            Ok(_) => panic!("{name}: serve started without a session"),
        }
        // The worker is told to stop, and nothing else: no login is ever tried.
        assert!(
            matches!(commands.try_recv(), Ok(MatrixCmd::Shutdown)),
            "{name}"
        );
        assert!(commands.try_recv().is_err(), "{name}");
        // No socket was made, nor its folder.
        assert!(!socket.parent().unwrap().exists(), "{name}");
    }
    let told = End::NeedLogin.message("bot");
    assert!(told.contains("matrix-rat --profile bot"), "{told}");
    assert!(told.contains("matrix-rat --profile bot serve"), "{told}");
}

#[tokio::test]
async fn a_socket_that_cannot_be_made_stops_the_worker() {
    let dir = Dir::new("nosock");
    // A file where the socket's folder should be.
    std::fs::write(dir.path().join("run"), "in the way").unwrap();
    let socket = dir.path().join("run").join("t.sock");
    let (matrix, mut commands) = MatrixHandle::for_test();
    let (events, received) = crate::matrix::matrix_event_channel();
    events
        .send(MatrixEvent::LoggedIn {
            user_id: BOT.into(),
        })
        .unwrap();
    let outcome = Served::begin(matrix, received, &socket, quick()).await;
    assert!(matches!(outcome, Err(StartError::Socket(_))));
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Shutdown)));
}

#[tokio::test]
async fn when_the_session_ends_everyone_is_told_and_stopping_removes_the_socket() {
    let mut fake = Fake::ready("ends", quick()).await;
    let mut listener = listening(&mut fake, Vec::new()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    let (sent, ()) = tokio::join!(conn.send(ROOM, "hello", None), async {
        assert!(matches!(fake.asked().await, AgentCmd::Send { .. }));
        // The server no longer takes the session.
        fake.tell(MatrixEvent::NeedLogin {
            reason: Some("Your session has expired".into()),
        });
    });
    assert_eq!(refusal(sent).code, Code::Stopping);
    // The listener is told that this is the end, in so many words.
    match next(&mut listener).await {
        Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::Stopping),
        other => panic!("{other:?}"),
    }
    let mut served = fake.served.take().unwrap();
    let end = tokio::time::timeout(Duration::from_secs(5), served.ended())
        .await
        .expect("serve notices the end of the session");
    assert_eq!(end, End::NeedLogin);
    // Asked again, it says the same.
    assert_eq!(served.ended().await, End::NeedLogin);
    assert!(fake.socket.exists());
    served.stop().await;
    assert!(
        !fake.socket.exists(),
        "the socket is removed on the way out"
    );
    assert!(matches!(
        Conn::open(&fake.socket).await,
        Err(ClientError::NotRunning)
    ));
    // The worker is told to stop, as the app tells it on quitting; it was never
    // asked to log in again.
    let mut last = None;
    while let Ok(command) = fake.commands.try_recv() {
        assert!(
            matches!(command, MatrixCmd::Agent(_) | MatrixCmd::Shutdown),
            "{}",
            command.describe()
        );
        last = Some(command);
    }
    assert!(matches!(last, Some(MatrixCmd::Shutdown)));
}

#[tokio::test]
async fn stopping_closes_the_connections_and_removes_the_socket() {
    let mut fake = Fake::ready("stop", quick()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    conn.rooms().await.unwrap();
    let socket = fake.socket.clone();
    assert!(socket.exists());
    fake.stop().await;
    assert!(!socket.exists());
    assert!(conn.rooms().await.is_err());
    assert!(matches!(
        Conn::open(&socket).await,
        Err(ClientError::NotRunning)
    ));
    assert!(matches!(fake.commands.try_recv(), Ok(MatrixCmd::Shutdown)));
    assert!(fake.commands.try_recv().is_err());
}

/// Stopping (a signal) is told to everyone who is connected before the connections
/// are closed: nobody is left with a connection that just ends.
#[tokio::test]
async fn stopping_tells_those_who_wait_and_those_who_listen() {
    let mut fake = Fake::ready("told", quick()).await;
    let mut listener = listening(&mut fake, Vec::new()).await;
    let mut asking = Conn::open(&fake.socket).await.unwrap();
    let mut idle = Conn::open(&fake.socket).await.unwrap();
    idle.rooms().await.unwrap();
    let socket = fake.socket.clone();
    let began = std::time::Instant::now();
    let (sent, ()) = tokio::join!(asking.send(ROOM, "hello", None), async {
        // The worker has the send and never answers it; then `serve` is stopped.
        assert!(matches!(fake.asked().await, AgentCmd::Send { .. }));
        fake.stop().await;
    });
    assert_eq!(refusal(sent).code, Code::Stopping);
    match next(&mut listener).await {
        Err(ClientError::Refused(refusal)) => assert_eq!(refusal.code, Code::Stopping),
        other => panic!("{other:?}"),
    }
    // Nobody was waited for longer than it took to tell them.
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );
    // A connection on which nothing was being asked is closed without a word.
    assert!(idle.rooms().await.is_err());
    assert!(!socket.exists());
    assert!(matches!(
        Conn::open(&socket).await,
        Err(ClientError::NotRunning)
    ));
}

/// A `Served` that is dropped without being stopped leaves nothing running behind a
/// socket whose file is gone.
#[tokio::test]
async fn a_serve_that_is_dropped_leaves_nothing_running() {
    let mut fake = Fake::ready("dropped", quick()).await;
    let mut conn = Conn::open(&fake.socket).await.unwrap();
    conn.rooms().await.unwrap();
    let mut listener = listening(&mut fake, Vec::new()).await;
    drop(fake.served.take());
    assert!(!fake.socket.exists());
    // The connections are cut off...
    assert!(conn.rooms().await.is_err());
    assert!(next(&mut listener).await.is_err());
    // ...and the hub is gone: with it the last handle to the worker, which is how a
    // worker learns that it has to end.
    let gone = async {
        while let Some(command) = fake.commands.recv().await {
            assert!(
                matches!(command, MatrixCmd::Agent(_)),
                "{}",
                command.describe()
            );
        }
    };
    tokio::time::timeout(Duration::from_secs(5), gone)
        .await
        .expect("the hub lets go of the worker");
}

/// Terminal N1: connection tasks spawned via `connections.spawn` inside `accept` execute
/// inside `crash::scope_survivable_task` so a survived connection panic never latches the
/// process's fatal crash note.
#[tokio::test]
async fn accepted_connections_run_inside_survivable_task_scope() {
    assert!(!crate::crash::is_survivable_task_for_test());
    let mut fake = Fake::start("serve-survivable", quick()).await;
    fake.tell(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]));
    let _ = Conn::open(&fake.socket)
        .await
        .unwrap()
        .rooms()
        .await
        .unwrap();
    assert!(
        fake.served.as_ref().unwrap().saw_survivable(),
        "serve connections.spawn must wrap connection tasks in crash::scope_survivable_task"
    );
    fake.stop().await;
}

/// When the worker crashes (`MatrixEvent::WorkerCrashed`) or its event channel ends
/// unexpectedly (`None`), `serve` notifies active listeners and pending requests with
/// `Code::Stopping` (never `Code::TooSlow`) and returns `End::WorkerGone` (`A7-6`, `A4-1`).
#[tokio::test]
async fn worker_crashed_and_eof_refuse_listeners_and_requests_with_stopping() {
    for send_crash_event in [true, false] {
        let (matrix, _commands) = MatrixHandle::for_test();
        let (events_tx, events_rx) = crate::matrix::matrix_event_channel();
        let (_closing, closed) = watch::channel(false);
        let (mut hub, handle) = Hub::new(matrix, events_rx, quick(), closed);

        events_tx
            .send(MatrixEvent::LoggedIn {
                user_id: "@bot:example.org".into(),
            })
            .unwrap();
        events_tx
            .send(MatrixEvent::Rooms(vec![room(ROOM, ROOM_NAME)]))
            .unwrap();
        events_tx.send(MatrixEvent::CaughtUp).unwrap();

        let hub_task = tokio::spawn(async move {
            hub.logged_in().await.unwrap();
            hub.run().await
        });

        // Start a listener and wait for its baseline so it is live when the worker dies.
        let listen_fut = tokio::spawn({
            let handle = handle.clone();
            async move { handle.listen(ROOM.to_owned()).await }
        });
        // Feed baseline watch snapshot so `listen` completes.
        tokio::time::sleep(Duration::from_millis(20)).await;
        events_tx
            .send(MatrixEvent::Agent(AgentEvent::Watched {
                room_id: ROOM.into(),
                messages: Vec::new(),
            }))
            .unwrap();
        let mut listener = listen_fut.await.unwrap().expect("listener started");

        // Also put an in-flight read request on the hub.
        let read_fut = tokio::spawn({
            let handle = handle.clone();
            async move { handle.read(ROOM.to_owned(), 5).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        if send_crash_event {
            events_tx.send(MatrixEvent::WorkerCrashed).unwrap();
        }
        drop(events_tx);

        let end = hub_task.await.unwrap();
        assert_eq!(end, Some(End::WorkerGone));

        let read_res = read_fut.await.unwrap();
        let err = read_res.expect_err("in-flight read must fail with Stopping");
        assert_eq!(err.code, Code::Stopping);

        let heard = listener.news.recv().await;
        match heard {
            Some(News::End(refusal)) => assert_eq!(refusal.code, Code::Stopping),
            Some(News::Message(_)) => panic!("expected News::End(Code::Stopping), got Message"),
            Some(News::Changed(_)) => panic!("expected News::End(Code::Stopping), got Changed"),
            Some(News::Gap) => panic!("expected News::End(Code::Stopping), got Gap"),
            None => panic!("expected News::End(Code::Stopping), got channel close"),
        }
    }
}
