//! Tests of the open rooms with a small server that is made up for them.
//!
//! | File | Tests |
//! |---|---|
//! | `open_and_close.rs` | a room is opened and closed, and what ends with it |
//! | `jumps.rs` | a jump to a message, and one that is cancelled late |
//! | `shown.rs` | what a room says of its messages: requests to verify, deletions, threads read |
//! | `files.rs` | files on their way into a room |
//! | `server.rs` | against a homeserver |
//!
//! Here is the stage that they and the tests beside the code of `rooms/` share: the timelines of a
//! session ([`live_timelines_of`]), and a room with what was said in it ([`timeline_where`]).

mod files;
mod jumps;
mod open_and_close;
mod server;
mod shown;

use std::time::Duration;

use matrix_sdk::config::SyncSettings;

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

/// What the app sends on `event` when it shows an open room without messages: it asks for the
/// older ones (`draw_no_messages`).
///
/// A test that waits for what was said in a room before its login has to do the same. After the
/// first answer to a new login of an account that has an ignore list, the SDK clears what it
/// holds of every room, in a task beside the one that fills the rooms from that answer. An empty
/// list does it too, and an account keeps one for good once it has ignored somebody and taken it
/// back. A room filled before the clear and opened after it is empty, and the server does not
/// send its messages again.
///
/// A test of the whole worker can leave the asking to
/// [`spawn_that_asks_for_older`](crate::matrix::testing::spawn_that_asks_for_older).
pub(in crate::matrix) fn asks_for_older(
    event: &crate::matrix::MatrixEvent,
) -> Option<crate::matrix::MatrixCmd> {
    use crate::matrix::{MatrixCmd, MatrixEvent};

    match event {
        MatrixEvent::Timeline {
            room_id,
            generation,
            messages,
            reached_start: false,
            detached: None,
        } if messages.is_empty() => Some(MatrixCmd::Paginate {
            room_id: room_id.clone(),
            generation: *generation,
        }),
        _ => None,
    }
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
