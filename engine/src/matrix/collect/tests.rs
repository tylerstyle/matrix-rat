//! Tests of what is collected of a room: summaries, archives and the gallery.
//!
//! | File | Tests |
//! |---|---|
//! | `twice.rs` | events that the timeline holds twice |
//! | `loading.rs` | asking for older messages, page by page |
//! | `summaries.rs` | what is unread, and the last messages asked for |
//! | `writing.rs` | an archive written into a file or into memory |
//! | `both_ways.rs` | a message is the same from the timeline and from its events alone |
//! | `server.rs` | against a homeserver: rooms larger than what is loaded |
//! | `as_the_timeline.rs` | against a homeserver: an archive says what the SDK's timeline would |
//! | `keys.rs` | against a homeserver: an archive whose keys come late, or never |
//!
//! Here is what several of them use. The steps of an archive have tests of their own in
//! `matrix/collect/archive/`.

mod as_the_timeline;
mod both_ways;
mod keys;
mod loading;
mod server;
mod summaries;
mod twice;
mod writing;

use std::path::PathBuf;

use super::*;
use crate::collect::tests::said;
use crate::files::NewFile;

/// Writes `messages`, those since `since`, into `out`, as an archive is written.
#[allow(clippy::too_many_arguments)]
pub(in crate::matrix) fn write_to<W: std::io::Write, I: Iterator<Item = Message>>(
    out: W,
    messages: impl Fn() -> I,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(W, usize)> {
    let kept = keep_after_since(messages(), since);
    archive::at_once(write_slice_marked(
        out,
        &kept,
        members,
        cut,
        room_name,
        now,
        stop,
        &mut archive::Yielder::new(),
        |_| {},
    ))
}

/// Writes `messages` into the file `file`, as the terminal's archive is written.
#[allow(clippy::too_many_arguments)]
fn write<I: Iterator<Item = Message>>(
    file: NewFile,
    messages: impl Fn() -> I,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(PathBuf, usize)> {
    archive::at_once(write_slice(
        file,
        messages().collect(),
        members,
        since,
        cut,
        room_name,
        now,
        stop,
        &mut archive::Yielder::new(),
    ))
}

/// Writes `messages` into memory, at most `cap` bytes, as the browser's archive is
/// written.
#[allow(clippy::too_many_arguments)]
fn write_bytes<I: Iterator<Item = Message>>(
    cap: usize,
    messages: impl Fn() -> I,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(Vec<u8>, usize, Option<Cut>)> {
    archive::at_once(write_bytes_slice(
        cap,
        messages().collect(),
        members,
        since,
        cut,
        room_name,
        now,
        stop,
        &mut archive::Yielder::new(),
    ))
}

fn line() -> Slot {
    Slot {
        id: None,
        line: true,
        message: None,
    }
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matrix-rat-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Two people of one name, as the SDK may not tell apart (both without a display
/// name, say): one by the timeline's `sender` and `sender_id`.
fn namesakes() -> [Message; 2] {
    let named = |id: &str, body: &str| Message {
        sender_id: Some(id.to_owned()),
        ..said("bob", body)
    };
    [
        named("@bob:example.org", "here"),
        named("@bob:elsewhere.org", "there"),
    ]
}

/// A line about someone who wrote nothing loaded (banned, say) and goes by the name
/// of one of the room's members, and the member's.
fn ban_and_member() -> (Message, Vec<(String, String)>) {
    let mut ban = said("carol", "bob was banned by carol");
    ban.kind = crate::model::MsgKind::System;
    ban.sender_id = Some("@carol:example.org".into());
    ban.subject = Some(("bob".into(), "@bob:elsewhere.org".into()));
    let members = vec![
        ("carol".to_owned(), "@carol:example.org".to_owned()),
        ("bob".to_owned(), "@bob:example.org".to_owned()),
    ];
    (ban, members)
}

/// What the server tests here share: a room of a second user's, without encryption
/// (theirs is a plain client), that our worker, logged in, has joined.
struct Joined {
    handle: crate::matrix::MatrixHandle,
    events: crate::matrix::MatrixEventRx,
    other: matrix_sdk::Client,
    other_room: matrix_sdk::Room,
    room_id: String,
    room_name: String,
    root: std::path::PathBuf,
    run: u32,
}

async fn joined_room(tag: &str) -> Joined {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;

    use crate::matrix::{MatrixCmd, RoomCategory, spawn};

    let var = |name: &str| std::env::var(name).ok();
    let homeserver =
        var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
    let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
    let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());
    let run = std::process::id();
    let within = Duration::from_secs;

    let other = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client");
    other
        .matrix_auth()
        .login_username(&other_name, &other_password)
        .initial_device_display_name("matrix-rat collect test")
        .send()
        .await
        .expect("login of the second user");
    other
        .sync_once(SyncSettings::default())
        .await
        .expect("sync");

    let root = std::env::temp_dir().join(format!("matrix-rat-collect-{tag}-{run}"));
    let _ = std::fs::remove_dir_all(&root);
    let paths = crate::paths::Paths {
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
        username,
        password: password.into(),
    });
    let logged_in = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::LoggedIn { user_id } => return user_id,
                _ => {}
            }
        }
    };
    let own_id = tokio::time::timeout(within(30), logged_in)
        .await
        .expect("login in time");

    // A room of the other's, without encryption (theirs is a plain client), that
    // we are invited to and join.
    let room_name = format!("collect {tag} {run}");
    let mut create = CreateRoom::new();
    create.invite = vec![UserId::parse(&own_id).expect("a user id")];
    create.name = Some(room_name.clone());
    let other_room = other.create_room(create).await.expect("room");
    let room_id = other_room.room_id().to_string();
    let joined = async {
        let mut asked = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => match rooms.iter().find(|room| room.id == room_id) {
                    Some(room) if room.category == RoomCategory::Invite => {
                        if !asked {
                            asked = true;
                            handle.send(MatrixCmd::Join {
                                room_id: room_id.clone(),
                            });
                        }
                    }
                    Some(_) => return,
                    None => {}
                },
                _ => {}
            }
        }
    };
    tokio::time::timeout(within(60), joined)
        .await
        .expect("the invitation arrives and is accepted");
    Joined {
        handle,
        events,
        other,
        other_room,
        room_id,
        room_name,
        root,
        run,
    }
}

// The answer to a collection, whatever else the worker says meanwhile.
async fn answer(events: &mut crate::matrix::MatrixEventRx, request: u64) -> CollectEvent {
    let wait = async {
        loop {
            let MatrixEvent::Collect(event) = events.recv().await.expect("worker stopped") else {
                continue;
            };
            let of = match &event {
                CollectEvent::Unread { request, .. }
                | CollectEvent::Archived { request, .. }
                | CollectEvent::GalleryDone { request, .. } => Some(*request),
                CollectEvent::Progress { .. } | CollectEvent::Gallery { .. } => None,
            };
            if of == Some(request) {
                return event;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(120), wait)
        .await
        .expect("the collection is answered")
}
// The texts of the lines handed to a summary command.
fn bodies(unread: &UnreadText) -> Vec<String> {
    unread
        .text
        .lines()
        .map(|line| line.rsplit(": ").next().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn archive_module_never_opens_a_live_timeline() {
    let files: Vec<_> = crate::sources::of_the_program()
        .into_iter()
        .filter(|(name, _)| name.starts_with("matrix/collect/archive"))
        .collect();
    assert!(!files.is_empty());
    for (name, code) in files {
        let code: String = code
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [
            "TimelineFocus::",
            "TimelineBuilder",
            "super::open(",
            "collect::open(",
            "room.timeline(",
            ".timeline(",
            "timeline_builder",
            ".pagination(",
            ".subscribe(",
        ] {
            assert!(
                !code.contains(forbidden),
                "{name} must not contain `{forbidden}`"
            );
        }
    }
}

pub(in crate::matrix) async fn register_and_login_test_user(
    homeserver: &str,
    name: &str,
    password: &str,
    token: &str,
    with_event_cache: bool,
) -> matrix_sdk::Client {
    use matrix_sdk::Client;
    use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
    use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

    let reg_client = Client::builder()
        .homeserver_url(homeserver)
        .build()
        .await
        .expect("reg client");
    let mut req = RegisterRequest::new();
    req.username = Some(name.to_owned());
    req.password = Some(password.to_owned());
    req.inhibit_login = true;
    if let Err(err) = reg_client.matrix_auth().register(req.clone()).await {
        let session = err
            .as_uiaa_response()
            .unwrap_or_else(|| panic!("register {name} failed: {err}"))
            .session
            .clone();
        let mut auth = RegistrationToken::new(token.to_owned());
        auth.session = session;
        req.auth = Some(AuthData::RegistrationToken(auth));
        reg_client
            .matrix_auth()
            .register(req)
            .await
            .unwrap_or_else(|e| panic!("register {name} with token failed: {e}"));
    }

    let mut builder = Client::builder().homeserver_url(homeserver);
    if with_event_cache {
        builder = builder.with_threading_support(crate::matrix::threads::SUPPORT);
    }
    let client = builder.build().await.expect("client");
    client
        .matrix_auth()
        .login_username(name, password)
        .initial_device_display_name("matrix-rat diff test")
        .send()
        .await
        .unwrap_or_else(|e| panic!("login {name} failed: {e}"));
    client
}

fn markdown_bytes(archived: &Archived) -> String {
    let crate::files::Saved::Bytes { data, .. } = &archived.saved else {
        panic!("expected Saved::Bytes");
    };
    String::from_utf8(data.to_vec()).expect("UTF-8 Markdown")
}

/// A4-6: A panic inside a `CollectCmd::Archive` task still delivers
/// `CollectEvent::Archived { request, result: Err(_) }` so `App::collect.archive`
/// never stays wedged for the rest of the session.
#[tokio::test]
async fn panicked_archive_task_delivers_failure_reply() {
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let (_ig_tx, ignored) = watch::channel(IgnoredSet::default());
    let mut collector = Collector::new(
        client,
        tx,
        ignored,
        super::super::left::LeftRooms::default(),
    );

    collector.spawn_archive_work(42, async {
        panic!("synthetic archive panic");
    });

    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for Archived failure")
        .expect("events closed");
    match event {
        MatrixEvent::Collect(CollectEvent::Archived { request, result }) => {
            assert_eq!(request, 42);
            assert!(result.is_err(), "panic must report Archived Err");
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

/// The user can ask for the summary again, and is told why there is none.
#[tokio::test]
async fn a_summary_behind_the_write_fence_says_that_another_tab_is_in_use() {
    use crate::matrix::rooms::tests::fake_client_with_cache;
    use crate::matrix::spaces::fake;

    let rooms = serde_json::json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } });
    let server = fake::Server::start(rooms).await;
    let client = fake_client_with_cache(&server.url).await;
    let room = client.get_room(matrix_sdk::ruma::room_id!("!r:localhost"));
    let fence = watch::Sender::new(true);
    let door = Door::behind(&fence);
    let opened = tokio::time::timeout(Duration::from_secs(20), open(&door, &room.unwrap())).await;
    let why = opened.expect("it waits for the fence").err().unwrap();
    let another = "could not open the room's messages: another tab is in use";
    assert_eq!(why.to_string(), another);
}
