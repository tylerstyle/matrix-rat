use super::names::room_display_name;
use super::*;

/// A token the server no longer takes ends the session, softly or for good; other
/// news does not; and a channel of changes that is closed is listened to no more
/// (it would answer at once, every time).
#[test]
fn a_closed_channel_of_session_changes_is_listened_to_no_more() {
    use matrix_sdk::ruma::api::error::UnknownTokenErrorData;
    use tokio::sync::broadcast::error::RecvError;

    let mut open = true;
    let mut soft = UnknownTokenErrorData::new();
    soft.soft_logout = true;
    assert!(matches!(
        on_session_change(Ok(SessionChange::UnknownToken(soft)), &mut open),
        Some(SessionEnd::SoftLogout)
    ));
    assert!(matches!(
        on_session_change(
            Ok(SessionChange::UnknownToken(UnknownTokenErrorData::new())),
            &mut open
        ),
        Some(SessionEnd::Expired)
    ));
    assert!(on_session_change(Ok(SessionChange::TokensRefreshed), &mut open).is_none());
    assert!(on_session_change(Err(RecvError::Lagged(3)), &mut open).is_none());
    assert!(open);

    // What a receiver whose sender is gone answers, again and again.
    let (sender, mut changes) = tokio::sync::broadcast::channel::<SessionChange>(1);
    drop(sender);
    let closed = changes.try_recv().err();
    assert_eq!(
        closed,
        Some(tokio::sync::broadcast::error::TryRecvError::Closed)
    );
    assert!(on_session_change(Err(RecvError::Closed), &mut open).is_none());
    assert!(!open, "a closed channel would be polled on in a spin");
}

/// The watchdog starts again only a sync that runs, and never one of a session that is
/// paused (a frozen tab) or fenced: nothing may start the sync then.
#[test]
fn the_watchdog_starts_only_a_running_sync_of_a_session_that_may_write() {
    assert!(restarts_stalled(true, false, false));
    assert!(!restarts_stalled(false, false, false), "not running");
    assert!(!restarts_stalled(true, true, false), "paused");
    assert!(!restarts_stalled(true, false, true), "fenced");
    assert!(!restarts_stalled(true, true, true), "paused and fenced");
}

/// Back at the terminal's window, a sync that answered within a long poll (a quiet
/// account answers every 30 s) is left as it is: switching windows used to stop and
/// start a sync that was fine, two times in three. One quiet for longer is started
/// again.
#[test]
fn a_sync_that_answered_within_a_long_poll_is_left_alone_when_the_window_is_back() {
    assert!(!should_restart_running_sync(
        Duration::from_secs(15),
        SYNC_FOCUS_STALE
    ));
    assert!(!should_restart_running_sync(
        Duration::from_secs(35),
        SYNC_FOCUS_STALE
    ));
    assert!(should_restart_running_sync(
        Duration::from_secs(40),
        SYNC_FOCUS_STALE
    ));
    // Woken or back online, sooner.
    assert!(should_restart_running_sync(
        Duration::from_secs(15),
        SYNC_NUDGE_STALE
    ));
}

#[test]
fn should_restart_running_sync_requires_stale_interval() {
    assert!(!should_restart_running_sync(
        Duration::from_secs(0),
        SYNC_NUDGE_STALE
    ));
    assert!(!should_restart_running_sync(
        Duration::from_secs(9),
        SYNC_NUDGE_STALE
    ));
    assert!(should_restart_running_sync(
        Duration::from_secs(10),
        SYNC_NUDGE_STALE
    ));
    assert!(should_restart_running_sync(
        Duration::from_secs(30),
        SYNC_NUDGE_STALE
    ));
}

/// The future of the session loop stays small. It is the bottom of the stack of
/// every command the worker handles, and whatever it waits for inline (for
/// `Timelines::handle` among them: see `the_futures_of_handling_a_command_stay_small`
/// in `rooms`) is part of it, and, in a build without optimisation, again on its
/// stack for each place that waits.
///
/// Measured in 1.6 (debug, x86-64): 21.3 KB and 261 KB of stack, with the
/// timeline's build inline in `handle` and the room list's summaries (9 KB) waited
/// for at seven places. With both on the heap: 9.3 KB and 86 KB. The budget leaves
/// room to grow, and fails if a wait of either size comes back.
#[tokio::test]
async fn the_future_of_the_session_loop_stays_small() {
    const BUDGET: usize = 12 * 1024;
    // Only measured: nothing is polled, so no file is opened and nothing is asked
    // of the server.
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (_commands, command_rx) = unbounded_channel();
    let (events, _events) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-never-opened");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "it".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: command_rx,
        events,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        #[cfg(not(target_family = "wasm"))]
        client_slot: ActiveClientSlot::default(),
        ended: Ended::default(),
    };
    let active = session::ActiveSession {
        client,
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
        target: ReauthTarget {
            homeserver: String::new(),
            user_id: String::new(),
            device_id: String::new(),
            kind: ReauthKind::Password,
            client_id: None,
        },
    };
    let left = left::LeftRooms::default();
    let writes = TokenWrites::default();
    let session = worker.run_session(&active, None, &left, &writes);
    let size = std::mem::size_of_val(&session);
    drop(session);
    assert!(
        size <= BUDGET,
        "the future of the session loop is {size} bytes, over {BUDGET}: put what it waits for on the heap"
    );
}

/// The app always has the back-pagination queue, so that search history turned on
/// in the middle of a session fetches; `serve` has neither.
#[test]
fn the_app_always_has_the_queue_and_serve_never() {
    for setting in [true, false] {
        let app = WorkerOptions::app(SecretStoreMode::File, setting);
        assert!(app.back_pagination);
        assert_eq!(app.search_history, setting);
    }
    let agent = WorkerOptions::agent(SecretStoreMode::Keyring);
    assert!(!agent.back_pagination);
    assert!(!agent.search_history);
    assert_eq!(agent.secret_store, SecretStoreMode::Keyring);
}

/// A sync that ended on a token the server no longer takes ends the session as the
/// session change would (signing in again, or again on this device for a soft
/// logout); any other sync error does not.
#[test]
fn a_sync_that_ends_on_a_rejected_token_ends_the_session() {
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::{
        ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody, UnknownTokenErrorData,
    };
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};

    let refused = |status: StatusCode, kind: ErrorKind| {
        let answer =
            ErrorBody::Standard(StandardErrorBody::new(kind, "no".to_owned())).into_error(status);
        matrix_sdk::Error::from(matrix_sdk::HttpError::from(FromHttpResponseError::Server(
            matrix_sdk::RumaApiError::MatrixError(answer),
        )))
    };
    let token = |soft_logout: bool| {
        let mut data = UnknownTokenErrorData::new();
        data.soft_logout = soft_logout;
        refused(StatusCode::UNAUTHORIZED, ErrorKind::UnknownToken(data))
    };
    let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
    let keys = |err| Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err));

    assert_eq!(token_rejected(&rooms(token(false))), Some(false));
    assert_eq!(token_rejected(&keys(token(false))), Some(false));
    assert_eq!(token_rejected(&rooms(token(true))), Some(true));
    // The refresh after it turned down as well (it was taken for a sync that just
    // failed, retried as one until the session change came); one that failed is not.
    let refresh = |refused: matrix_sdk::Error| {
        let matrix_sdk::Error::Http(refused) = refused else {
            unreachable!()
        };
        matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(
            matrix_sdk::RefreshTokenError::MatrixAuth(std::sync::Arc::new(*refused)),
        ))
    };
    assert_eq!(token_rejected(&rooms(refresh(token(true)))), Some(true));
    assert_eq!(token_rejected(&keys(refresh(token(false)))), Some(false));
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::BAD_GATEWAY,
            ErrorKind::Unknown
        )))),
        None
    );
    let mut data = UnknownTokenErrorData::new();
    data.soft_logout = true;
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::BAD_REQUEST,
            ErrorKind::UnknownToken(data)
        )))),
        None,
        "a 401 only, as the SDK has it"
    );
    // A refresh token used before, as Synapse and Tuwunel answer it: soft, the device
    // may still be there. A 403 of something in between (a proxy) is not Matrix's.
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Forbidden
        )))),
        Some(true)
    );
    assert_eq!(
        token_rejected(&keys(refresh(refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Forbidden
        )))),
        Some(true)
    );
    assert_eq!(
        token_rejected(&rooms(refresh(refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Unknown
        )))),
        None
    );
    // An OAuth refresh the server turned down (`invalid_grant`) is a hard logout, as
    // the SDK tells it; any other OAuth failure is none.
    let oauth = |kind: matrix_sdk::authentication::oauth::error::BasicErrorResponseType| {
        use matrix_sdk::authentication::oauth::error::{RequestTokenError, StandardErrorResponse};
        matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(
            matrix_sdk::RefreshTokenError::OAuth(std::sync::Arc::new(
                matrix_sdk::authentication::oauth::OAuthError::RefreshToken(
                    RequestTokenError::ServerResponse(StandardErrorResponse::new(kind, None, None)),
                ),
            )),
        ))
    };
    {
        use matrix_sdk::authentication::oauth::error::BasicErrorResponseType as Kind;
        assert_eq!(
            token_rejected(&rooms(oauth(Kind::InvalidGrant))),
            Some(false)
        );
        assert_eq!(
            token_rejected(&keys(oauth(Kind::InvalidGrant))),
            Some(false)
        );
        assert_eq!(token_rejected(&rooms(oauth(Kind::InvalidRequest))), None);
        assert_eq!(token_rejected(&rooms(oauth(Kind::InvalidClient))), None);
    }
    // A session without a refresh token: the request ends with the server's own
    // answer, whose data counts (here: soft); alone, the refresh's "no refresh token"
    // is left to the session change.
    assert_eq!(token_rejected(&rooms(token(true))), Some(true));
    assert_eq!(
        token_rejected(&rooms(matrix_sdk::Error::from(
            matrix_sdk::HttpError::RefreshToken(
                matrix_sdk::RefreshTokenError::RefreshTokenRequired
            )
        ))),
        None
    );
    assert_eq!(
        token_rejected(&rooms(refused(StatusCode::FORBIDDEN, ErrorKind::Forbidden))),
        None
    );
    assert_eq!(
        token_rejected(&rooms(matrix_sdk::Error::InsufficientData)),
        None
    );
    assert_eq!(token_rejected(&Error::Supervisor), None);
}

/// What the bar's retry and Settings get to know of a sync's failure: a few safe words,
/// whichever of the two syncs failed, and nothing of the error's text.
#[test]
fn a_failed_sync_is_told_in_a_few_safe_words() {
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::{
        ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody,
    };
    use matrix_sdk_ui::sync_service::Error;
    use matrix_sdk_ui::{encryption_sync_service, room_list_service};

    let rooms = |err| Error::RoomList(room_list_service::Error::SlidingSync(err));
    let keys = |err| Error::EncryptionSync(encryption_sync_service::Error::SlidingSync(err));
    let stored = || {
        matrix_sdk::Error::StateStore(Box::new(matrix_sdk::StoreError::backend(
            std::io::Error::other("DomException TransactionInactiveError (0): !secret:example.org"),
        )))
    };
    let answer = ErrorBody::Standard(StandardErrorBody::new(
        ErrorKind::Unknown,
        "@alice:example.org broke it".to_owned(),
    ))
    .into_error(StatusCode::BAD_GATEWAY);
    let refused = matrix_sdk::Error::from(matrix_sdk::HttpError::from(
        FromHttpResponseError::Server(matrix_sdk::RumaApiError::MatrixError(answer)),
    ));
    // agy's (Task 211): the browser's event cache holds a chunk its store never got.
    let missed = || {
        matrix_sdk::Error::EventCache(Box::new(matrix_sdk::event_cache::EventCacheError::Storage(
            matrix_sdk_base::event_cache::store::EventCacheStoreError::InvalidData {
                details: "item not found".to_owned(),
            },
        )))
    };
    assert!(event_cache_failed(&rooms(missed())));
    assert!(!event_cache_failed(&rooms(stored())));
    assert!(!event_cache_failed(&Error::Supervisor));
    for (err, expected) in [
        (rooms(stored()), "store: TransactionInactiveError"),
        (keys(stored()), "store: TransactionInactiveError"),
        (rooms(missed()), "event cache: item not found"),
        (rooms(refused), "HTTP 502 M_UNKNOWN"),
        (
            Error::RoomList(room_list_service::Error::UnknownList(
                "!secret:example.org".to_owned(),
            )),
            "room list",
        ),
        (Error::Supervisor, "sync supervisor"),
    ] {
        let why = sync_why(&err).to_string();
        assert_eq!(why, expected);
        assert!(!why.contains("secret") && !why.contains("alice"), "{why}");
    }
}

#[tokio::test]
async fn no_latest_message_is_followed_for_a_room_left_here() {
    use matrix_sdk::ruma::room_id;

    let (kept, gone) = (room_id!("!kept:localhost"), room_id!("!gone:localhost"));
    let client = left::testing::Server {
        joined: vec![kept.as_str(), gone.as_str()],
        ..left::testing::Server::default()
    }
    .client()
    .await;
    let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = left::LeftRooms::default();
    left.mark(gone);
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };
    previews.listen(&client, &rooms, &left);
    assert!(previews.listening.contains(kept));
    assert!(!previews.listening.contains(gone));
}

/// Waits until the SDK has worked out `room`'s latest message. A sync only asks for
/// it: the SDK's own task reads the event cache and stores the message in the room's
/// info a moment later. A preview hydrated before then has no message to show, and
/// its stamp is out of date as soon as the SDK has one (`Previews::took` drops it).
async fn until_latest_message_known(room: &matrix_sdk::Room) {
    let mut info = room.subscribe_info();
    let known = async {
        while room.latest_event_timestamp().is_none() {
            info.next().await.expect("the room's info is gone");
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), known)
        .await
        .expect("the SDK never worked out the room's latest message");
}

#[tokio::test(flavor = "multi_thread")]
async fn first_summarize_comes_before_any_preview_read_then_background_pass_fills_lines() {
    use super::spaces::fake;
    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = serde_json::json!([{
        "type": "m.room.message",
        "event_id": "$m1",
        "sender": "@bob:localhost",
        "origin_server_ts": 1_700_000_000_000u64,
        "content": { "msgtype": "m.text", "body": "hello from sync" },
    }]);
    let server = fake::Server::start(serde_json::json!({
        "join": { "!chat:localhost": chat },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    assert_eq!(rooms.len(), 1);
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let settings = client.notification_settings().await;
    let own_members = notify::OwnMembers::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // First summary emits immediately from in-memory metadata without awaiting any
    // preview store read, even when previews are already enabled.
    let first = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].id, "!chat:localhost");
    assert_eq!(first[0].preview, None);
    assert!(previews.lines.is_empty());
    assert!(previews.hydrating.is_empty());

    // Background hydration computes the preview off the loop and updates the cache,
    // once the SDK knows the latest message (the session loop hydrates again when
    // the room list tells it so).
    until_latest_message_known(&rooms[0]).await;
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert_eq!(previews.hydrating.len(), 1);
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    assert!(previews.in_flight.is_empty());

    let second = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(second[0].preview.as_deref(), Some("bob: hello from sync"));
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_keeps_previous_line_while_new_stamp_hydrates() {
    use super::spaces::fake;
    use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;

    let mut chat = fake::joined(false, vec![]);
    chat["timeline"]["events"] = serde_json::json!([{
        "type": "m.room.message",
        "event_id": "$m2",
        "sender": "@bob:localhost",
        "origin_server_ts": 1_700_000_002_000u64,
        "content": { "msgtype": "m.text", "body": "newest message" },
    }]);
    let server = fake::Server::start(serde_json::json!({
        "join": { "!chat:localhost": chat },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let settings = client.notification_settings().await;
    let own_members = notify::OwnMembers::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };
    // Seed an older stamp and line (as from the previous message before the new one).
    let old_stamp = PreviewStamp {
        latest: Some(MilliSecondsSinceUnixEpoch(1_000u32.into())),
        ..PreviewStamp::of(&rooms[0])
    };
    until_latest_message_known(&rooms[0]).await;
    assert_ne!(PreviewStamp::of(&rooms[0]), old_stamp);
    previews.lines.insert(
        "!chat:localhost".into(),
        (old_stamp, Some("alice: earlier".into())),
    );

    // Before the background pass finishes, the room keeps showing its previous line
    // rather than blinking blank.
    let before = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(before[0].preview.as_deref(), Some("alice: earlier"));

    // Hydrating the new stamp replaces it with the new message's line.
    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    let after = summarize(
        &rooms,
        &previews,
        &names::Names::default(),
        &ignored,
        &left,
        &settings,
        &own_members,
    )
    .await;
    assert_eq!(after[0].preview.as_deref(), Some("bob: newest message"));
}

/// Has the SDK take `latest` for the latest message of `room`.
async fn has_latest(
    room: &matrix_sdk::Room,
    latest: &matrix_sdk::deserialized_responses::TimelineEvent,
) {
    use matrix_sdk::latest_events::LatestEventValue;
    use matrix_sdk_base::RoomInfoNotableUpdateReasons;

    let latest = LatestEventValue::Remote(latest.clone());
    room.update_room_info(|mut info| {
        info.set_latest_event(latest);
        (info, RoomInfoNotableUpdateReasons::NONE)
    })
    .await;
}

/// It is known from now on whether `room` is encrypted.
async fn encryption_is_known(room: &matrix_sdk::Room) {
    use matrix_sdk_base::RoomInfoNotableUpdateReasons;

    room.update_room_info(|mut info| {
        info.mark_encryption_state_synced();
        (info, RoomInfoNotableUpdateReasons::NONE)
    })
    .await;
}

/// The room list's line of `room` when the SDK takes `latest` for its latest message.
async fn line_of(
    room: &matrix_sdk::Room,
    latest: &matrix_sdk::deserialized_responses::TimelineEvent,
) -> Option<String> {
    has_latest(room, latest).await;
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    latest_message(&RoomListItem::from(room.clone()), false, &ignored).await
}

/// The rooms of [`sealed_and_open`].
fn sealed_and_open_rooms() -> serde_json::Value {
    use super::spaces::fake;
    use serde_json::json;

    let encryption = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
    let encryption = fake::state("m.room.encryption", "", encryption);
    json!({ "join": {
        "!sealed:localhost": fake::joined(false, vec![encryption]),
        "!open:localhost": fake::joined(false, vec![]),
    } })
}

/// An encrypted room and one that is not, which is not known yet (`!sealed:localhost`,
/// `!open:localhost`).
async fn sealed_and_open() -> (super::spaces::fake::Server, Client) {
    use super::spaces::fake;

    let server = fake::Server::start(sealed_and_open_rooms()).await;
    let client = fake::client(&server).await;
    (server, client)
}

/// What the room list shows of a message that was edited is what the timeline shows,
/// whichever edit the SDK took for the latest message.
#[tokio::test]
async fn a_line_shows_only_the_edits_that_count() {
    use super::search::testing::Came::{Encrypted, InTheClear};
    use super::search::testing::{edit, event, keep, message, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let is = |says: &str| Some(format!("ann: {says}"));
    let sent = message("$1", text("as sent"));
    let edited = event(&edit("$2", "$1", 2_000, text("as edited")), Encrypted);
    let in_the_clear = event(&edit("$3", "$1", 3_000, text("in the clear")), InTheClear);

    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    let kept = [event(&sent, Encrypted), in_the_clear.clone()];
    keep(&sealed, &kept).await;
    assert_eq!(line_of(&sealed, &kept[0]).await, is("as sent"));
    assert_eq!(line_of(&sealed, &in_the_clear).await, is("as sent"));
    // An older one that counts is not hidden by it.
    keep(&sealed, std::slice::from_ref(&edited)).await;
    assert_eq!(line_of(&sealed, &in_the_clear).await, is("as edited"));
    assert_eq!(line_of(&sealed, &edited).await, is("as edited"));

    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    keep(&open, &[event(&sent, InTheClear), in_the_clear.clone()]).await;
    assert_eq!(line_of(&open, &in_the_clear).await, is("in the clear"));
}

/// Where the message is not to be found, how the edit came is all there is to go by.
#[tokio::test]
async fn a_line_shows_an_edit_of_a_message_not_found_if_it_came_as_the_room_has_them() {
    use super::search::testing::Came::{Encrypted, InTheClear};
    use super::search::testing::{edit, event, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let is = |says: &str| Some(format!("ann: {says}"));
    let edited = event(&edit("$2", "$1", 2_000, text("as edited")), Encrypted);
    let in_the_clear = event(&edit("$3", "$1", 3_000, text("in the clear")), InTheClear);

    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    assert_eq!(line_of(&sealed, &edited).await, is("as edited"));
    assert_eq!(line_of(&sealed, &in_the_clear).await, None);
    // Whether this room is encrypted is not known yet, then it is known not to be.
    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    assert_eq!(line_of(&open, &in_the_clear).await, None);
    encryption_is_known(&open).await;
    assert_eq!(line_of(&open, &in_the_clear).await, is("in the clear"));
}

/// While it is not known whether a room is encrypted, a line can hang on it: it is worked
/// out again once that is known, and not before.
#[tokio::test]
async fn a_line_is_worked_out_again_once_it_is_known_whether_the_room_is_encrypted() {
    use super::search::testing::Came::InTheClear;
    use super::search::testing::{edit, event, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    // (Its message is not to be found.)
    let in_the_clear = event(&edit("$2", "$1", 2_000, text("in the clear")), InTheClear);
    has_latest(&open, &in_the_clear).await;
    let rooms: Vector<RoomListItem> = [RoomListItem::from(open.clone())].into_iter().collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    let _ = previews.took(done, &rooms, &left);
    assert_eq!(previews.cached(&rooms[0]), None);
    // The room list tells of the room for many reasons.
    for _ in 0..3 {
        let _ = previews.hydrate(&rooms, &left, &ignored);
        assert!(previews.hydrating.is_empty(), "nothing has changed");
    }

    encryption_is_known(&open).await;
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert_eq!(previews.hydrating.len(), 1, "it is known now");
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    assert_eq!(
        previews.cached(&rooms[0]).as_deref(),
        Some("ann: in the clear")
    );
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(previews.hydrating.is_empty(), "nothing has changed");
}

/// A message that cannot be decrypted was encrypted, whatever is known of its room.
#[tokio::test]
async fn a_line_shows_no_edit_in_the_clear_of_a_message_that_cannot_be_decrypted() {
    use super::search::testing::Came::{Encrypted, InTheClear};
    use super::search::testing::{edit, event, keep, locked, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let is = |says: &str| Some(format!("ann: {says}"));
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    let mut by_bob = edit("$3", "$1", 2_000, text("as edited by bob"));
    by_bob["sender"] = "@bob:localhost".into();
    let in_the_clear = event(&edit("$4", "$1", 3_000, text("in the clear")), InTheClear);

    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    encryption_is_known(&open).await;
    for id in ["!open:localhost", "!sealed:localhost"] {
        let room = client.get_room(id.try_into().unwrap()).unwrap();
        keep(&room, &[locked("$1"), in_the_clear.clone()]).await;
        let lines = [
            line_of(&room, &in_the_clear).await,
            line_of(&room, &event(&by_bob, Encrypted)).await,
            line_of(&room, &event(&edited, Encrypted)).await,
        ];
        let wanted = [
            is("encrypted message"),
            is("encrypted message"),
            is("as edited"),
        ];
        assert_eq!(lines, wanted, "{id}");
    }
}

/// An edit that counts is shown also where the cache has only the message it is of.
#[tokio::test]
async fn a_line_shows_an_edit_that_counts_though_the_cache_does_not_have_it() {
    use super::search::testing::Came::{Encrypted, InTheClear};
    use super::search::testing::{edit, event, keep, message, text};
    use matrix_sdk::ruma::room_id;

    let (_server, client) = sealed_and_open().await;
    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    keep(
        &sealed,
        &[event(&message("$1", text("as sent")), Encrypted)],
    )
    .await;
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    for (came, says) in [(Encrypted, "ann: as edited"), (InTheClear, "ann: as sent")] {
        let line = line_of(&sealed, &event(&edited, came)).await;
        assert_eq!(line.as_deref(), Some(says));
    }
}

/// Who wrote it and what it says are of one event, also when the next one comes while
/// the line is worked out (that one gets a line of its own).
#[test]
fn a_line_is_made_of_one_event_though_the_next_one_comes_meanwhile() {
    use super::search::testing::Came::{Encrypted, InTheClear};
    use super::search::testing::{edit, event, keep, message, text};
    use super::spaces::fake;
    use matrix_sdk::ruma::room_id;

    let folder = std::env::temp_dir().join(format!(
        "matrix-rat-line-of-one-event-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    // The databases are read in the runtime's blocking threads. There is one: while the
    // test has it, whatever asks a database waits.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let lines = runtime.block_on(async {
        let server = fake::Server::start(sealed_and_open_rooms()).await;
        let client = fake::client_with_databases(&server, &folder).await;
        let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
        let sent = event(&message("$1", text("as sent")), Encrypted);
        let in_the_clear = event(&edit("$2", "$1", 2_000, text("in the clear")), InTheClear);
        let mut hello = message("$3", text("hello"));
        hello["sender"] = "@bob:localhost".into();
        let hello = event(&hello, Encrypted);
        keep(&sealed, &[sent, in_the_clear.clone(), hello.clone()]).await;

        let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let item = RoomListItem::from(sealed.clone());
        let mut lines = Vec::new();
        for (latest, next) in [(&in_the_clear, &hello), (&hello, &in_the_clear)] {
            has_latest(&sealed, latest).await;
            let (go_on, wait) = std::sync::mpsc::channel::<()>();
            let held = tokio::task::spawn_blocking(move || wait.recv());
            let mut line = Box::pin(latest_message(&item, false, &ignored));
            assert!(
                futures::poll!(line.as_mut()).is_pending(),
                "it asks no database: this test shows nothing"
            );
            has_latest(&sealed, next).await;
            drop(go_on);
            let _ = held.await;
            lines.push(line.await.unwrap());
        }
        lines
    });
    drop(runtime);
    let _ = std::fs::remove_dir_all(&folder);
    assert_eq!(lines, ["ann: as sent", "bob: hello"]);
}

/// The session loop hydrates a room's line as soon as the room list has the room,
/// which can be before the SDK has worked out the room's latest message. That line
/// is empty, and it is filled in once the SDK has the message: the stamp it was kept
/// for has moved on (the room list tells the session loop, which hydrates again).
#[tokio::test(flavor = "multi_thread")]
async fn a_line_hydrated_before_the_sdk_knew_the_latest_message_is_filled_in_once_it_does() {
    use super::spaces::fake;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // The first sync brings the room without a message; every later one brings one.
    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        serde_json::json!({ "join": { "!chat:localhost": fake::joined(false, vec![]) } }),
        Box::new(move |request| {
            if !request.path.ends_with("/sync") || syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                return None;
            }
            let message = serde_json::json!({
                "type": "m.room.message",
                "event_id": "$later",
                "sender": "@bob:localhost",
                "origin_server_ts": 1_700_000_005_000u64,
                "content": { "msgtype": "m.text", "body": "hello later" },
            });
            Some(fake::Reply::Json(
                serde_json::json!({
                    "next_batch": "s2",
                    "rooms": { "join": { "!chat:localhost": {
                        "timeline": { "events": [message], "limited": false },
                    } } },
                })
                .to_string(),
            ))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // No message yet: no line, kept for the room's stamp, and not asked for again
    // while the stamp stays.
    let stamp = PreviewStamp::of(&rooms[0]);
    assert_eq!(stamp.latest, None);
    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    assert!(!previews.took(done, &rooms, &left));
    assert_eq!(previews.lines.get("!chat:localhost"), Some(&(stamp, None)));
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(previews.hydrating.is_empty());

    // The message comes, the SDK works it out, and the next pass fills the line in.
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    until_latest_message_known(&rooms[0]).await;
    let _ = previews.hydrate(&rooms, &left, &ignored);
    let done = previews.finished().await;
    assert!(previews.took(done, &rooms, &left));
    assert_eq!(
        previews.cached(&rooms[0]).as_deref(),
        Some("bob: hello later")
    );
}

/// A4-3: A panicking preview hydration task for `!a:example` caches `(stamp, None)`
/// rather than leaving the room uncached and immediately respawning forever.
#[tokio::test(flavor = "multi_thread")]
async fn panicked_preview_hydration_caches_none_and_does_not_respawn() {
    use super::spaces::fake;

    let chat = fake::joined(false, vec![]);
    let server = fake::Server::start(serde_json::json!({
        "join": { "!a:example": chat },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    assert_eq!(rooms.len(), 1);
    let stamp = PreviewStamp::of(&rooms[0]);
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let left = left::LeftRooms::default();
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // 1. Panic inside `spawn_hydration` is caught and records `(stamp, None)`.
    previews.spawn_hydration("!a:example".to_owned(), stamp, async {
        panic!("synthetic preview panic");
    });
    assert_eq!(previews.hydrating.len(), 1);
    let done = previews.finished().await;
    assert!(done.is_some());
    let _ = previews.took(done, &rooms, &left);
    assert_eq!(previews.lines.get("!a:example"), Some(&(stamp, None)));
    assert!(previews.in_flight.is_empty());

    // Subsequent `hydrate` sees `(stamp, None)` cached and does NOT respawn `!a:example`.
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(
        previews.hydrating.is_empty(),
        "panicked preview room must not respawn for the same stamp"
    );

    // 2. Belt-and-suspenders: even an uncaught panic directly in `hydrating` records
    // `(stamp, None)` instead of respawning forever.
    previews.lines.clear();
    previews.in_flight.insert("!a:example".to_owned(), stamp);
    previews.hydrating.spawn(async {
        panic!("uncaught raw hydration panic");
    });
    let done = previews.finished().await;
    assert!(done.is_none());
    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert!(
        previews.hydrating.is_empty(),
        "uncaught hydration panic must not respawn in a tight loop"
    );
    assert_eq!(previews.lines.get("!a:example"), Some(&(stamp, None)));
}

/// A4-5(b): A panic inside `token_saver` is observed by its supervisor, respawns with
/// backoff, saves immediately on recovery, and continues saving subsequent refreshes.
#[tokio::test]
async fn token_saver_panic_triggers_supervised_restart_and_saves_tokens() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static FAST: [Duration; 3] = [
        Duration::from_millis(5),
        Duration::from_millis(5),
        Duration::from_millis(5),
    ];

    let (tx, _) = tokio::sync::broadcast::channel::<SessionChange>(8);
    let saves = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::new(AtomicUsize::new(0));

    let tx_spawn = tx.clone();
    let saves_spawn = Arc::clone(&saves);
    let attempts_spawn = Arc::clone(&attempts);
    let mut sup = crate::reply_guard::SupervisedTask::with_backoffs(
        "session::token_saver",
        &FAST,
        move |set, save_now| {
            let rx = tx_spawn.subscribe();
            let saves = Arc::clone(&saves_spawn);
            let attempts = Arc::clone(&attempts_spawn);
            set.spawn(keep_tokens_saved_with_initial(
                rx,
                save_now,
                Unfenced::never(),
                move || {
                    let saves = Arc::clone(&saves);
                    let attempts = Arc::clone(&attempts);
                    async move {
                        let n = attempts.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            panic!("synthetic token_saver panic");
                        }
                        saves.fetch_add(1, Ordering::SeqCst);
                        TokensSave::Saved
                    }
                },
                |_| {},
                TOKENS_RETRY,
            ));
        },
    );

    // Trigger the first token refresh -> panics inside run #1.
    tx.send(SessionChange::TokensRefreshed).unwrap();
    // Step 1 observes panic and arms backoff.
    sup.step().await;
    assert_eq!(sup.restarts(), 1);
    assert_eq!(saves.load(Ordering::SeqCst), 0);

    // Step 2 sleeps the backoff and respawns with `save_now = true` (saving immediately).
    sup.step().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while saves.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("respawned token_saver must save immediately on recovery");

    // A subsequent refresh is also saved by the respawned task.
    tx.send(SessionChange::TokensRefreshed).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while saves.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("respawned token_saver must handle subsequent refreshes");

    sup.shutdown().await;
}

/// A4-8: A stalled `sync.stop()` triggered by `MatrixCmd::NudgeSync` runs in a
/// cancellable single-slot task so `MatrixCmd::Shutdown` finishes promptly and aborts
/// the stalled stop; without `Shutdown`, `run_nudge_restart` times out `stop` and still
/// runs `start`.
#[tokio::test]
async fn nudge_sync_stalled_stop_does_not_block_shutdown() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
    let stop_entered = Arc::new(tokio::sync::Notify::new());
    let stop_dropped = Arc::new(AtomicBool::new(false));

    let entered_c = Arc::clone(&stop_entered);
    let dropped_c = Arc::clone(&stop_dropped);
    let worker_loop = tokio::spawn(async move {
        let mut sync_ops = SyncOpRunner::default();
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                MatrixCmd::NudgeSync => {
                    let entered = Arc::clone(&entered_c);
                    let dropped = Arc::clone(&dropped_c);
                    sync_ops.enqueue(async move {
                        let stalled_stop = async move {
                            let _guard = crate::reply_guard::ReplyOnDrop::new(move || {
                                dropped.store(true, Ordering::SeqCst);
                            });
                            entered.notify_one();
                            std::future::pending::<()>().await;
                        };
                        run_nudge_restart(
                            stalled_stop,
                            async {},
                            async {},
                            SYNC_STOP_TIMEOUT,
                            SYNC_START_TIMEOUT,
                        )
                        .await;
                    });
                }
                MatrixCmd::Shutdown => {
                    // As the worker at a session's end.
                    sync_ops.end().await;
                    break;
                }
                _ => {}
            }
        }
    });

    cmd_tx.send(MatrixCmd::NudgeSync).unwrap();
    tokio::time::timeout(Duration::from_secs(1), stop_entered.notified())
        .await
        .expect("stalled sync.stop should have started");

    // Shutdown must complete immediately even though sync.stop() is hung forever.
    let started = crate::time::Instant::now();
    cmd_tx.send(MatrixCmd::Shutdown).unwrap();
    tokio::time::timeout(Duration::from_secs(2), worker_loop)
        .await
        .expect("Shutdown must not block on stalled NudgeSync / sync.stop()")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Shutdown took too long: {:?}",
        started.elapsed()
    );
    // Yield briefly for the aborted task to run its drop guard.
    tokio::time::timeout(Duration::from_secs(1), async {
        while !stop_dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelling SyncOpRunner must abort the stalled sync.stop task");

    // Without Shutdown, run_nudge_restart bounds the stalled stop, waits for idle,
    // and proceeds to start.
    let waited_idle = Arc::new(AtomicBool::new(false));
    let started_sync = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&waited_idle);
    let s = Arc::clone(&started_sync);
    tokio::time::timeout(
        Duration::from_secs(1),
        run_nudge_restart(
            std::future::pending::<()>(),
            async move { w.store(true, Ordering::SeqCst) },
            async move { s.store(true, Ordering::SeqCst) },
            Duration::from_millis(20),
            Duration::from_millis(50),
        ),
    )
    .await
    .expect("run_nudge_restart must time out stalled stop");
    assert!(waited_idle.load(Ordering::SeqCst));
    assert!(started_sync.load(Ordering::SeqCst));

    // SyncOpRunner chains operations in FIFO order rather than aborting
    // an in-flight stop -> start when a second nudge arrives.
    let order = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let mut runner = SyncOpRunner::default();
    let o1 = Arc::clone(&order);
    let o2 = Arc::clone(&order);
    let done = Arc::new(tokio::sync::Notify::new());
    let done_c = Arc::clone(&done);
    runner.enqueue(async move {
        rt::sleep(Duration::from_millis(20)).await;
        o1.lock().unwrap().push(1);
    });
    runner.enqueue(async move {
        o2.lock().unwrap().push(2);
        done_c.notify_one();
    });
    tokio::time::timeout(Duration::from_secs(1), done.notified())
        .await
        .expect("second queued sync op must run after first completes");
    assert_eq!(*order.lock().unwrap(), vec![1, 2]);

    // unexpected Idle / Terminated schedules a start via Retry, and
    // observing Running clears it when not in an error streak.
    let mut retry = sync_retry::Retry::default();
    let t0 = crate::time::Instant::now();
    retry.schedule_start(t0, Duration::from_secs(1));
    assert_eq!(retry.next_due(), Some(t0 + Duration::from_secs(1)));
    assert!(retry.due(t0 + Duration::from_secs(1)).start);
    retry.schedule_start(t0, Duration::from_secs(1));
    retry.observed_running();
    assert_eq!(retry.next_due(), None);
}

/// `MatrixCmd::Logout` preempts the 5 s backoff immediately, AND
/// user-intent commands (`Send`, `SendFiles`, `Recover`, `SaveFile`, `InThread(Send)`)
/// arriving during backoff receive explicit failure events instead of being dropped.
#[tokio::test]
async fn error_backoff_handles_logout_and_refuses_queued_commands() {
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;
    tx.send(MatrixCmd::SearchHistory { enabled: true }).unwrap();
    tx.send(MatrixCmd::Send {
        room_id: "!a:x".to_owned(),
        message: crate::format::Outgoing::Text {
            plain: "hi".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 3,
    })
    .unwrap();
    tx.send(MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 9,
        room_id: "!a:x".to_owned(),
        files: Vec::new(),
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    })
    .unwrap();
    tx.send(MatrixCmd::Recover {
        key: zeroize::Zeroizing::new("secret-key".to_owned()),
    })
    .unwrap();
    tx.send(MatrixCmd::Paginate {
        room_id: "!a:x".to_owned(),
        generation: 42,
    })
    .unwrap();
    tx.send(MatrixCmd::PaginateForwards {
        room_id: "!a:x".to_owned(),
        generation: 43,
    })
    .unwrap();
    tx.send(MatrixCmd::Logout).unwrap();

    let started = crate::time::Instant::now();
    let action = wait_session_error_retry(
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(action, ErrorRetryAction::Logout);
    assert!(search_history);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Logout must preempt the 5 s retry delay immediately"
    );

    let mut refused_send = false;
    let mut refused_files = false;
    let mut refused_recover = false;
    let mut refused_paginate = false;
    let mut refused_newer_page = false;
    while let Ok(ev) = events_rx.try_recv() {
        match ev {
            MatrixEvent::TextNotSent { send: 3, .. } => refused_send = true,
            MatrixEvent::FilesNotSent { send: 9, .. } => refused_files = true,
            MatrixEvent::RecoverResult(Err(_)) => refused_recover = true,
            MatrixEvent::PaginateFailed {
                generation: 42,
                newer: false,
            } => refused_paginate = true,
            MatrixEvent::PaginateFailed {
                generation: 43,
                newer: true,
            } => refused_newer_page = true,
            _ => {}
        }
    }
    assert!(
        refused_send,
        "Send during backoff must emit TextNotSent, so its text goes back"
    );
    assert!(
        refused_files,
        "SendFiles during backoff must emit FilesNotSent"
    );
    assert!(
        refused_recover,
        "Recover during backoff must emit RecoverResult(Err)"
    );
    assert!(
        refused_paginate,
        "Paginate during backoff must emit PaginateFailed"
    );
    assert!(
        refused_newer_page,
        "PaginateForwards during backoff is a failed page of newer messages, not the end"
    );
}

/// A nudge of the sync that comes while the session starts again (the window back in
/// focus, a wake) is dropped without a word: the new session's sync starts anyway,
/// and a toast about it would be noise.
#[tokio::test]
async fn a_nudge_while_the_session_starts_again_is_dropped_without_a_word() {
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;
    tx.send(MatrixCmd::NudgeSyncAfterFocus).unwrap();
    tx.send(MatrixCmd::NudgeSync).unwrap();
    tx.send(MatrixCmd::Logout).unwrap();
    let action = wait_session_error_retry(
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(action, ErrorRetryAction::Logout);
    assert!(
        events_rx.try_recv().is_err(),
        "a nudge during the restart is told nothing"
    );
}

#[test]
fn stale_preview_stamp_and_invalidated_generation_are_dropped() {
    use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;

    let none = PreviewStamp::default();
    let at = |time: u32| PreviewStamp {
        latest: Some(MilliSecondsSinceUnixEpoch(time.into())),
        ..none
    };
    let (t1, t2) = (at(1_000), at(2_000));
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    // Fresh matching stamp populates `lines` and reports a visible change.
    previews.in_flight.insert("!r:localhost".into(), t1);
    assert!(previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t1,
            generation: previews.generation,
            line: Some("bob: first".into()),
        },
        Some(t1),
    ));
    assert_eq!(
        previews.lines.get("!r:localhost"),
        Some(&(t1, Some("bob: first".into())))
    );
    assert!(previews.in_flight.is_empty());

    // A room with no preview caches `(stamp, None)` without triggering a redraw.
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!empty:localhost".into(),
            stamp: none,
            generation: previews.generation,
            line: None,
        },
        Some(none),
    ));
    assert_eq!(previews.lines.get("!empty:localhost"), Some(&(none, None)));

    // Stale stamp (`t1` finishing after room moved on to `t2`) is dropped and leaves
    // both the cached entry and the newer `in_flight` marker intact.
    previews.in_flight.insert("!r:localhost".into(), t2);
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t1,
            generation: previews.generation,
            line: Some("bob: stale".into()),
        },
        Some(t2),
    ));
    assert_eq!(
        previews.lines.get("!r:localhost"),
        Some(&(t1, Some("bob: first".into())))
    );
    assert_eq!(previews.in_flight.get("!r:localhost"), Some(&t2));

    // Replacing a visible line with `None` (e.g. latest message redacted/ignored)
    // reports a visible change so the old line is cleared.
    assert!(previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t2,
            generation: previews.generation,
            line: None,
        },
        Some(t2),
    ));
    assert_eq!(previews.lines.get("!r:localhost"), Some(&(t2, None)));

    // Room vanished or left (`current_stamp == None`): result is dropped.
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!gone:localhost".into(),
            stamp: t1,
            generation: previews.generation,
            line: Some("bob: gone".into()),
        },
        None,
    ));
    assert!(!previews.lines.contains_key("!gone:localhost"));

    // Invalidating (e.g. ignored list changed) bumps generation so an older
    // completion cannot write back into `lines`.
    let old_gen = previews.generation;
    previews.invalidate();
    assert!(previews.lines.is_empty());
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t2,
            generation: old_gen,
            line: Some("ignored: spam".into()),
        },
        Some(t2),
    ));
    assert!(!previews.lines.contains_key("!r:localhost"));

    // Turning previews off drops completions cleanly.
    let active_gen = previews.generation;
    assert!(previews.set_enabled(false));
    assert!(!previews.apply_done(
        PreviewDone {
            room_id: "!r:localhost".into(),
            stamp: t2,
            generation: active_gen,
            line: Some("bob: late".into()),
        },
        Some(t2),
    ));
    assert!(!previews.lines.contains_key("!r:localhost"));
}

#[tokio::test]
async fn preview_hydration_is_bounded_prioritizes_list_order_and_skips_left_rooms() {
    use matrix_sdk::ruma::room_id;

    let gone = room_id!("!gone:localhost");
    let client = left::testing::Server {
        joined: vec![
            gone.as_str(),
            "!p0:localhost",
            "!p1:localhost",
            "!p2:localhost",
            "!p3:localhost",
            "!p4:localhost",
            "!p5:localhost",
        ],
        ..left::testing::Server::default()
    }
    .client()
    .await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let left = left::LeftRooms::default();
    left.mark(gone);
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let mut previews = Previews {
        enabled: true,
        ..Previews::default()
    };

    let _ = previews.hydrate(&rooms, &left, &ignored);
    assert_eq!(previews.hydrating.len(), Previews::HYDRATE_AT_ONCE);
    assert!(!previews.in_flight.contains_key(gone.as_str()));
    let expected_top: Vec<String> = rooms
        .iter()
        .filter(|r| !left.gone(r))
        .take(Previews::HYDRATE_AT_ONCE)
        .map(|r| r.room_id().to_string())
        .collect();
    for id in &expected_top {
        assert!(
            previews.in_flight.contains_key(id),
            "expected top room {id} in first hydration batch"
        );
    }
}

#[test]
fn event_by_timestamp_and_date_event_redact_debug() {
    let cmd = MatrixCmd::EventByTimestamp {
        request: 42,
        room_id: "!secret-room:example.org".into(),
        ts_ms: 1_735_689_600_000,
    };
    let cmd_dbg = format!("{cmd:?}");
    assert_eq!(cmd_dbg, "EventByTimestamp(request 42)");
    assert!(!cmd_dbg.contains("secret-room"), "{cmd_dbg}");
    assert!(!cmd_dbg.contains("1735689600000"), "{cmd_dbg}");
    let cmd_desc = cmd.describe();
    assert!(cmd_desc.contains("!secret-room:example.org"), "{cmd_desc}");
    assert!(!cmd_desc.contains("1735689600000"), "{cmd_desc}");

    let ok_ev = MatrixEvent::DateEvent {
        request: 42,
        room_id: "!secret-room:example.org".into(),
        result: Ok("$secret-event:example.org".into()),
    };
    let ok_dbg = format!("{ok_ev:?}");
    assert_eq!(ok_dbg, "DateEvent(request 42, ok: true)");
    assert!(!ok_dbg.contains("secret-room"), "{ok_dbg}");
    assert!(!ok_dbg.contains("secret-event"), "{ok_dbg}");
    let ok_desc = ok_ev.describe();
    assert!(ok_desc.contains("!secret-room:example.org"), "{ok_desc}");
    assert!(!ok_desc.contains("secret-event"), "{ok_desc}");

    let err_ev = MatrixEvent::DateEvent {
        request: 43,
        room_id: "!secret-room:example.org".into(),
        result: Err(DateJumpError::NotFound),
    };
    assert_eq!(format!("{err_ev:?}"), "DateEvent(request 43, ok: false)");
}

#[test]
fn commands_and_events_print_no_ids_and_no_error_text() {
    let command = MatrixCmd::InThread {
        root: "$root:example.org".into(),
        command: Box::new(MatrixCmd::Typing {
            room_id: "!room:example.org".into(),
            typing: true,
        }),
    };
    assert_eq!(format!("{command:?}"), "InThread(Typing(true))");
    assert_eq!(
        command.describe(),
        "InThread($root:example.org, Typing(!room:example.org, true))"
    );
    // A message on its way, and its answers: the number only, never its text, the
    // room or what the server said.
    let command = MatrixCmd::Send {
        send: 3,
        room_id: "!room:example.org".into(),
        message: crate::format::Outgoing::Text {
            plain: "secret words".into(),
            html: None,
            mentions: None,
        },
        reply_to: Some("$event:example.org".into()),
    };
    assert_eq!(format!("{command:?}"), "Send");
    let event = MatrixEvent::TextQueued(3);
    assert_eq!(format!("{event:?}"), "TextQueued(send 3)");
    let event = MatrixEvent::TextNotSent {
        send: 3,
        reason: "Could not send: refused by example.org".into(),
    };
    assert_eq!(format!("{event:?}"), "TextNotSent(send 3)");
    assert_eq!(
        event.describe(),
        "TextNotSent(send 3, Could not send: refused by example.org)"
    );
    let command = MatrixCmd::Edit {
        send: 4,
        room_id: "!room:example.org".into(),
        item: crate::model::ItemRef::Event("$event:example.org".into()),
        message: crate::format::parse("secret words"),
    };
    assert_eq!(format!("{command:?}"), "Edit");
    let event = MatrixEvent::EditNotSent {
        send: 4,
        reason: "Could not edit: refused by example.org".into(),
    };
    assert_eq!(format!("{event:?}"), "EditNotSent(send 4)");
    let event = MatrixEvent::MessageWent {
        number: "a number".into(),
        event_id: "$event:example.org".into(),
    };
    assert_eq!(format!("{event:?}"), "MessageWent");
    let forward = DirectSend::Forward {
        from_room_id: "!room:example.org".into(),
        event_id: "$event:example.org".into(),
        to_room_id: "!other:example.org".into(),
    };
    let event = MatrixEvent::TryEnded {
        attempt: Attempt {
            send: forward,
            number: "a number".into(),
        },
        open: true,
    };
    assert_eq!(format!("{event:?}"), "TryEnded(Attempt(Forward), open)");
    let event = MatrixEvent::MessagesFound(vec![("a number".into(), "$event:example.org".into())]);
    assert_eq!(format!("{event:?}"), "MessagesFound(1 messages)");
    let event = MatrixEvent::DraftNotSaved {
        room_id: "!room:example.org".into(),
        thread: Some("$root:example.org".into()),
    };
    assert_eq!(format!("{event:?}"), "DraftNotSaved(in a thread)");
    let saved = MatrixEvent::DraftSaved {
        room_id: "!room:example.org".into(),
        thread: None,
    };
    assert_eq!(format!("{saved:?}"), "DraftSaved");
    assert_eq!(
        event.describe(),
        "DraftNotSaved(!room:example.org, $root:example.org)"
    );
    let saved = MatrixEvent::DraftSaved {
        room_id: "!room:example.org".into(),
        thread: Some("$root:example.org".into()),
    };
    assert_eq!(format!("{saved:?}"), "DraftSaved(in a thread)");
    assert_eq!(
        saved.describe(),
        "DraftSaved(!room:example.org, $root:example.org)"
    );
    // A timeline's messages: how many. A picture: nothing of what it is of, nor its
    // blurred preview.
    let picture = crate::model::ImageInfo {
        blurhash: crate::images::BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
        ..crate::images::testing::remote_image("mxc://example.org/cat", Some((4, 3)))
    };
    let debug = format!("{picture:?}");
    assert!(debug.contains("blurhash: true"), "{debug}");
    for private in ["LEHV", "example.org", "cat.png"] {
        assert!(!debug.contains(private), "{debug}");
    }
    // One that moves: neither its key nor where it is from.
    let job = crate::images::Job {
        id: 4_711,
        size: (4, 3),
        graphics: crate::images::testing::kitty_that_plays(),
    };
    let crate::model::ImageSource::Matrix(media) = picture.source.clone() else {
        panic!("a picture of a room");
    };
    let command = MatrixCmd::FetchAnimation {
        key: picture.key.clone(),
        media,
        size: Some(5),
        viewer: true,
        job,
    };
    assert_eq!(format!("{command:?}"), "FetchAnimation(viewer: true)");
    assert_eq!(command.describe(), "FetchAnimation(viewer: true)");
    let event = MatrixEvent::Animation {
        key: picture.key.clone(),
        viewer: true,
        job,
        result: Err(crate::images::Refused::TooMuch),
    };
    assert_eq!(format!("{event:?}"), "Animation(Err(TooMuch))");
    let event = MatrixEvent::Timeline {
        room_id: "!room:example.org".into(),
        generation: 2,
        messages: vec![crate::model::Message {
            image: Some(picture),
            ..Default::default()
        }],
        reached_start: false,
        detached: None,
    };
    for told in [format!("{event:?}"), event.describe()] {
        assert!(told.contains("1 messages"), "{told}");
        assert!(!told.contains("LEHV"), "{told}");
    }
    // Files stopped part-way: how far, never the reason (it may name a file).
    let event = MatrixEvent::FilesPartlySent {
        send: 3,
        from: 1,
        reason: "notes.txt: stopped".into(),
    };
    assert_eq!(format!("{event:?}"), "FilesPartlySent(from 1)");
    for event in [
        MatrixEvent::EditQueued(3),
        MatrixEvent::EditUnsure(3),
        MatrixEvent::AloneUnsure("your vote"),
    ] {
        let told = format!("{event:?}");
        let plain = [
            "EditQueued(send 3)",
            "EditUnsure(send 3)",
            "AloneUnsure(your vote)",
        ];
        assert!(plain.contains(&told.as_str()), "{told}");
    }
    let event = MatrixEvent::FilesUnsure { send: 3, from: 1 };
    assert_eq!(format!("{event:?}"), "FilesUnsure(from 1)");
    let event = MatrixEvent::SendsWait {
        room_id: "!secret:example.org".to_owned(),
        waiting: Some(Waiting {
            messages: vec![(None, 2), (Some("$secret".to_owned()), 1)],
            first: Some("$secret".to_owned()),
            step: LaneStep::Reading("secret.jpg".to_owned()),
        }),
    };
    let shown = format!("{event:?}");
    assert!(shown.contains("3 for Reading"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
    // One file of a send: which place, and whether it goes, never its name.
    for (result, told) in [
        (Ok(()), "ok: true"),
        (Err("notes.txt is gone".to_owned()), "ok: false"),
    ] {
        let event = MatrixEvent::FileOfSend {
            send: 3,
            at: 1,
            result,
        };
        for said in [format!("{event:?}"), event.describe()] {
            assert_eq!(said, format!("FileOfSend(file 1, {told})"));
        }
    }
    for (taken, told) in [(true, "ok: true"), (false, "ok: false")] {
        let event = MatrixEvent::FileTakenOut {
            send: 3,
            at: 1,
            taken,
        };
        for said in [format!("{event:?}"), event.describe()] {
            assert_eq!(said, format!("FileTakenOut(file 1, {told})"));
        }
    }
    // Big uploads cut off: how many, never the room or the name.
    let event = MatrixEvent::BigUploadsInterrupted {
        uploads: vec![Interrupted {
            room_id: "!room:example.org".into(),
            name: "secret plans.mp4".into(),
            size: 5,
            waiting: false,
            maybe_sent: false,
        }],
        more: 2,
    };
    assert_eq!(format!("{event:?}"), "BigUploadsInterrupted(3 uploads)");
    let event = MatrixEvent::Waited(Waited {
        rooms: vec![("!room:example.org".into(), 2)],
        gone: 1,
        ..Waited::default()
    });
    assert_eq!(format!("{event:?}"), "Waited");
    assert_eq!(event.describe(), "Waited");
    assert_eq!(format!("{:?}", MatrixCmd::WaitedTold), "WaitedTold");
    let last = LastDraft {
        room_id: "!room:example.org".into(),
        thread: Some("$root".into()),
        text: "secret plans".into(),
        below_stored: true,
    };
    assert_eq!(
        format!("{last:?}"),
        "LastDraft { in_thread: true, bytes: 12, below_stored: true, .. }"
    );
    let command = MatrixCmd::KeepDrafts {
        user_id: "@alice:example.org".into(),
        drafts: vec![last],
    };
    assert_eq!(format!("{command:?}"), "KeepDrafts(1 drafts)");
    let event = MatrixEvent::Queued {
        request: Some(7),
        queued: Queued::Something(4711),
        drafts: vec![("!room:example.org".into(), Some("$root".into()))],
    };
    assert_eq!(format!("{event:?}"), "Queued(Something)");
    assert_eq!(event.describe(), "Queued(Something)");
    assert_eq!(
        format!("{:?}", MatrixCmd::AskQueued { request: 7 }),
        "AskQueued"
    );
    let place = ("!room:example.org".into(), Some("$root".into()));
    for places in [None, Some(vec![place])] {
        let event = MatrixEvent::DraftsCameBack {
            places,
            note: Some(1),
        };
        assert_eq!(format!("{event:?}"), "DraftsCameBack");
        assert_eq!(event.describe(), "DraftsCameBack");
    }
    let event = MatrixEvent::DraftsKept {
        user_id: "@alice:example.org".into(),
        places: vec![("!room:example.org".into(), Some("$root".into()))],
    };
    assert_eq!(format!("{event:?}"), "DraftsKept(1 places)");
    assert_eq!(event.describe(), "DraftsKept(1 places)");
    let bridges_ev = MatrixEvent::RoomBridges {
        room_id: "!room:example.org".into(),
        networks: vec!["Signal".into()],
    };
    assert_eq!(format!("{bridges_ev:?}"), "RoomBridges(1 bridges)");
    assert_eq!(
        bridges_ev.describe(),
        "RoomBridges(!room:example.org, 1 bridges)"
    );
    let command = MatrixCmd::Manage(ManageCmd::Leave {
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(Leave)");
    // Replaced rooms: the way to the new room and the upgrade name no room, and a
    // room list says nothing of what its rooms continue in or continue.
    let command = MatrixCmd::Manage(ManageCmd::FollowTombstone {
        request: 1,
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(FollowTombstone(request 1))");
    let command = MatrixCmd::Manage(ManageCmd::Upgrade {
        request: 2,
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(Upgrade(request 2))");
    // Who gets into a room: which rule, and how many spaces; no room, no space, and
    // nothing of what the server said about it.
    let command = MatrixCmd::Manage(ManageCmd::SetJoinRule {
        room_id: "!room:example.org".into(),
        rule: RoomJoinRule::Restricted,
        add: vec!["!space:example.org".into(), "!other:example.org".into()],
        remove: vec!["!old:example.org".into()],
    });
    assert_eq!(
        format!("{command:?}"),
        "Manage(SetJoinRule(Restricted, add: 2, remove: 1))"
    );
    let command = MatrixCmd::Manage(ManageCmd::SetGuestAccess {
        room_id: "!room:example.org".into(),
        access: RoomGuestAccess::CanJoin,
    });
    assert_eq!(format!("{command:?}"), "Manage(SetGuestAccess(CanJoin))");
    let command = MatrixCmd::Manage(ManageCmd::SetListed {
        room_id: "!room:example.org".into(),
        listed: true,
    });
    assert_eq!(format!("{command:?}"), "Manage(SetListed(true))");
    let command = MatrixCmd::Manage(ManageCmd::Access {
        request: 6,
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(Access(request 6))");
    let event = MatrixEvent::Manage(ManageEvent::Access {
        request: 6,
        room_id: "!room:example.org".into(),
        listed: Err("refused by example.org".into()),
        guests: Ok(RoomGuestAccess::Forbidden),
    });
    assert_eq!(
        format!("{event:?}"),
        "Manage(Access(request 6, listed ok: false, guests ok: true))"
    );
    let event = MatrixEvent::Manage(ManageEvent::StepDone {
        request: 7,
        room_id: "!room:example.org".into(),
        change: Change::Ban,
        result: Err("refused by example.org".into()),
    });
    assert_eq!(
        format!("{event:?}"),
        "Manage(StepDone(request 7, Ban, ok: false))"
    );
    // Push while the browser app is closed: no key, no address, no server's words.
    let command = MatrixCmd::Push(PushCmd::Unregister {
        request: 3,
        pushkey: Some("BPrivateKeyOfTheBrowser".into()),
    });
    assert_eq!(
        format!("{command:?}"),
        "Push(Unregister(request 3, key given: true))"
    );
    let event = MatrixEvent::Push(PushEvent::Registered {
        request: 4,
        result: Err("refused by example.org".into()),
    });
    assert_eq!(
        format!("{event:?}"),
        "Push(Registered(request 4, ok: false))"
    );
    let event = MatrixEvent::Push(PushEvent::Offer {
        request: 5,
        offer: crate::push::Offer::Unusable,
    });
    assert_eq!(format!("{event:?}"), "Push(Offer(request 5, unusable))");
    let rooms = MatrixEvent::Rooms(vec![RoomSummary {
        id: "!room:example.org".into(),
        name: "Secret Garden".into(),
        category: RoomCategory::Room,
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        preview: None,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: crate::replaced::Lineage {
            tombstoned: true,
            successor: Some("!successor:secret.example".into()),
            reason: Some("secret reason".into()),
            predecessor: Some("!predecessor:secret.example".into()),
            predecessor_via: vec!["secret.example".into()],
        },
    }]);
    for text in [format!("{rooms:?}"), rooms.describe()] {
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("Secret"), "{text}");
        assert!(!text.contains("example.org"), "{text}");
    }
    assert_eq!(format!("{:?}", MatrixCmd::NudgeSync), "NudgeSync");
    assert_eq!(MatrixCmd::NudgeSync.describe(), "NudgeSync");
    assert_eq!(format!("{:?}", MatrixCmd::PauseSync), "PauseSync");
    assert_eq!(MatrixCmd::PauseSync.describe(), "PauseSync");
    assert_eq!(format!("{:?}", MatrixCmd::ResumeSync), "ResumeSync");
    assert_eq!(MatrixCmd::ResumeSync.describe(), "ResumeSync");
    assert_eq!(format!("{:?}", MatrixCmd::Abandon), "Abandon");
    assert_eq!(MatrixCmd::Abandon.describe(), "Abandon");
    assert_eq!(
        format!("{:?}", MatrixCmd::NudgeSyncAfterFocus),
        "NudgeSyncAfterFocus"
    );
    assert_eq!(MatrixCmd::NetworkGone.describe(), "NetworkGone");
    assert_eq!(
        MatrixCmd::NudgeSyncAfterFocus.describe(),
        "NudgeSyncAfterFocus"
    );
    // Files: how many, and how many of them are voice messages. No path, no
    // caption, and nothing of the sound.
    let mut command = MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 7,
        room_id: "!room:example.org".into(),
        files: vec![
            std::path::PathBuf::from("/home/someone/secret-plan.pdf").into(),
            std::path::PathBuf::from("/run/user/1000/default-audio/voice-0123456789abcdef.ogg")
                .into(),
        ],
        caption: Some(crate::format::parse("the secret plan for example.org")),
        reply_to: Some("$event:example.org".into()),
        noted: Vec::new(),
    };
    assert_eq!(format!("{command:?}"), "SendFiles(2 files)");
    assert_eq!(command.describe(), "SendFiles(!room:example.org, 2 files)");
    if let MatrixCmd::SendFiles { files, .. } = &mut command {
        files[1].voice = Some(VoiceMeta {
            duration: Duration::from_millis(12_345),
            waveform: vec![77; 5],
        });
        // Nor does a file on its own say where it is.
        assert_eq!(format!("{files:?}"), "[OutgoingFile, OutgoingFile(voice)]");
    }
    assert_eq!(format!("{command:?}"), "SendFiles(2 files, 1 voice)");
    assert_eq!(
        command.describe(),
        "SendFiles(!room:example.org, 2 files, 1 voice)"
    );
    // From memory (the browser): a length, no name, no content.
    let secret = crate::files::Source::Bytes {
        name: "secret-plan.pdf".into(),
        mime: "application/pdf".into(),
        data: b"the secret plan".to_vec().into(),
        video: None,
        small: None,
    };
    let command = MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 8,
        room_id: "!room:example.org".into(),
        files: vec![secret.clone().into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    };
    assert_eq!(format!("{command:?}"), "SendFiles(1 files)");
    if let MatrixCmd::SendFiles { files, .. } = &command {
        assert_eq!(format!("{files:?}"), "[OutgoingFile(15 bytes)]");
    }
    let command = MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: secret,
    };
    assert_eq!(format!("{command:?}"), "SetOwnAvatar(Bytes(15 bytes))");
    let command = MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: std::path::PathBuf::from("/home/someone/secret-face.png").into(),
    };
    assert_eq!(format!("{command:?}"), "SetOwnAvatar(Path)");
    // A big file the page holds: its numbers and its size; no room, no name, no
    // caption, no message replied to, and no reason it failed for.
    let film = crate::files::PickedFile::from_bytes("secret-film.mp4", "video/mp4", vec![0; 9]);
    let command = MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 4,
        attempt: 2,
        room_id: "!room:example.org".into(),
        file: film.clone(),
        caption: Some(crate::format::parse("the secret plan for example.org")),
        reply_to: Some("$event:example.org".into()),
    });
    let start = "Start(upload 4, attempt 2, 9 bytes, caption: true, reply: true)";
    assert_eq!(format!("{command:?}"), format!("BigUpload({start})"));
    assert_eq!(
        command.describe(),
        format!("BigUpload(!room:example.org, {start})")
    );
    let command = MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 4 });
    assert_eq!(format!("{command:?}"), "BigUpload(Cancel(upload 4))");
    let command = MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: "!room:example.org".into(),
        files: vec![WaitingFile {
            upload: 5,
            name: "secret-film.mp4".into(),
            size: 9,
        }],
    });
    assert_eq!(format!("{command:?}"), "BigUpload(Waiting(1 files))");
    assert_eq!(
        command.describe(),
        "BigUpload(!room:example.org, Waiting(1 files))"
    );
    let command = MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads: vec![5] });
    assert_eq!(format!("{command:?}"), "BigUpload(Forget(1 files))");
    let command = MatrixCmd::BigUpload(BigUploadCmd::Told);
    assert_eq!(format!("{command:?}"), "BigUpload(Told)");
    let command = MatrixCmd::BigUpload(BigUploadCmd::Keep {
        uploads: vec![1, 2],
    });
    assert_eq!(format!("{command:?}"), "BigUpload(Keep(2 files))");
    let command = MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: crate::files::Source::Picked(film),
    };
    assert_eq!(format!("{command:?}"), "SetOwnAvatar(Picked(9 bytes))");
    let event = MatrixEvent::BigUpload(BigUploadUpdate {
        upload: 4,
        attempt: 2,
        state: BigUploadState::Failed("the server said: 500 private.example.org".into()),
    });
    let shown = format!("{event:?} {}", event.describe());
    assert!(!shown.contains("private"), "{shown}");
    assert!(
        shown.contains("upload: 4, attempt: 2, state: Failed"),
        "{shown}"
    );
    // The answer to a cancel: only whether the file went.
    let event = MatrixEvent::BigUpload(BigUploadUpdate {
        upload: 4,
        attempt: 2,
        state: BigUploadState::Cancelled { sent: true },
    });
    let shown = format!("{event:?} {}", event.describe());
    assert!(
        shown.contains("upload: 4, attempt: 2, state: Cancelled(sent: true)"),
        "{shown}"
    );
    // Browser avatar bytes: length, mime, and dimensions only — never URL or raw bytes.
    let event = MatrixEvent::AvatarBytes {
        url: "mxc://private.example.org/secret-avatar".into(),
        bytes: b"SECRET_AVATAR_PAYLOAD".to_vec(),
        mime: "image/jpeg",
        original: (96, 96),
    };
    let shown = format!("{event:?} {}", event.describe());
    assert!(shown.contains("AvatarBytes"), "{shown}");
    assert!(shown.contains("bytes_len: 21"), "{shown}");
    assert!(shown.contains("image/jpeg"), "{shown}");
    assert!(shown.contains("96x96"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    assert!(!shown.contains("secret-avatar"), "{shown}");
    assert!(!shown.contains("SECRET_AVATAR"), "{shown}");
    // Browser emote bytes: length, mime, and dimensions only — never URL or raw bytes.
    let event = MatrixEvent::EmoteBytes {
        url: "mxc://private.example.org/secret-emote".into(),
        bytes: b"SECRET_EMOTE_PAYLOAD".to_vec(),
        mime: "image/png",
        original: (64, 64),
    };
    let shown = format!("{event:?} {}", event.describe());
    assert!(shown.contains("EmoteBytes"), "{shown}");
    assert!(shown.contains("bytes_len: 20"), "{shown}");
    assert!(shown.contains("image/png"), "{shown}");
    assert!(shown.contains("64x64"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    assert!(!shown.contains("secret-emote"), "{shown}");
    assert!(!shown.contains("SECRET_EMOTE"), "{shown}");
    // A sound to transcribe: its number, and no reason as anything worded it.
    let event = MatrixEvent::SpeechFetched {
        id: 3,
        result: Err("the download from private.example.org failed".into()),
    };
    let shown = format!("{event:?} {}", event.describe());
    assert!(shown.contains("SpeechFetched(run 3"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    assert_eq!(
        format!("{:?}", MatrixCmd::CancelSpeech { id: 3 }),
        "CancelSpeech(run 3)"
    );
    // Saved messages: neither which, nor what was found about them.
    let command = MatrixCmd::Saved(SavedCmd::Fetch {
        request: 3,
        items: vec![("!room:example.org".into(), "$event:example.org".into())],
    });
    assert_eq!(format!("{command:?}"), "Saved(Fetch(request 3, 1 items))");
    assert_eq!(command.describe(), "Saved(Fetch(request 3, 1 items))");
    let event = MatrixEvent::Saved(SavedEvent::Details {
        request: 3,
        items: vec![crate::saved::SavedDetails {
            room_id: "!room:example.org".into(),
            event_id: "$event:example.org".into(),
            sender: "Alice of example.org".into(),
            sender_id: Some("@alice:example.org".into()),
            snippet: "the secret plan for example.org".into(),
            text: crate::saved::SavedText::Text,
        }],
    });
    assert_eq!(format!("{event:?}"), "Saved(Details(request 3, 1 items))");
    let click = MatrixEvent::NoticeClicked {
        room_id: "!room:example.org".into(),
        event: Some((
            "$event:example.org".into(),
            Some("$root:example.org".into()),
        )),
    };
    assert_eq!(format!("{click:?}"), "NoticeClicked");
    let late = MatrixEvent::LateNotice(Notice {
        room_id: "!room:example.org".into(),
        room: "Plans of example.org".into(),
        sender: "Alice of example.org".into(),
        body: "the secret plan for example.org".into(),
        highlight: true,
        thread: Some("$root:example.org".into()),
    });
    assert_eq!(format!("{late:?}"), "LateNotice(highlight: true)");
    assert_eq!(late.describe(), "LateNotice(highlight: true)");
    // What `serve` asks for and is told: no room, no text, no event, no reason, and
    // nothing of the key with which a client may repeat it.
    let key = || crate::agent::retry::RetryKey::parse("key", "secret-plan").ok();
    let command = MatrixCmd::Agent(AgentCmd::Send {
        request: 4,
        room_id: "!room:example.org".into(),
        text: "the secret plan for example.org".into(),
        key: key(),
    });
    assert_eq!(format!("{command:?}"), "Agent(Send(request 4))");
    assert_eq!(
        command.describe(),
        "Agent(Send(request 4, !room:example.org))"
    );
    let command = MatrixCmd::Agent(AgentCmd::Watch {
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Agent(Watch)");
    let command = MatrixCmd::Agent(AgentCmd::Edit {
        request: 5,
        room_id: "!room:example.org".into(),
        event_id: "$event:example.org".into(),
        signature: "[builder of example.org] ".into(),
        text: "[builder of example.org] the secret plan".into(),
        key: key(),
    });
    assert_eq!(format!("{command:?}"), "Agent(Edit(request 5))");
    let place = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
    let command = MatrixCmd::Agent(AgentCmd::Upload {
        request: 6,
        room_id: "!room:example.org".into(),
        file: Box::new(FileToSend {
            name: "secret-plan.pdf".into(),
            bytes: b"the secret plan".to_vec(),
            signature: Some("[builder of example.org] ".into()),
            caption: Some("[builder of example.org] the secret plan".into()),
            reply_to: Some("$event:example.org".into()),
            key: key(),
            place: place.try_acquire_owned().unwrap(),
        }),
    });
    assert_eq!(format!("{command:?}"), "Agent(Upload(request 6, 15 bytes))");
    assert_eq!(
        command.describe(),
        "Agent(Upload(request 6, !room:example.org, 15 bytes))"
    );
    // Collecting a room's text: no room, no event, no name, no folder.
    let command = MatrixCmd::Collect(CollectCmd::Archive {
        request: 6,
        room_id: "!room:example.org".into(),
        span: crate::collect::Span::Days(7),
        to: crate::files::SaveTo::Dir("/home/alice/secret-folder".into()),
        room_name: "Plans of example.org".into(),
        file_name: "Plans-of-example.org-2026-11-29.md".into(),
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Archive(request 6, Days(7)))"
    );
    assert_eq!(
        command.describe(),
        "Collect(Archive(request 6, !room:example.org, Days(7)))"
    );
    let download_archive = MatrixCmd::Collect(CollectCmd::Archive {
        request: 6,
        room_id: "!room:example.org".into(),
        span: crate::collect::Span::Days(7),
        to: crate::files::SaveTo::Download,
        room_name: "Plans of example.org".into(),
        file_name: "Plans-of-example.org-2026-11-29-1405.md".into(),
    });
    assert_eq!(
        format!("{download_archive:?}"),
        "Collect(Archive(request 6, Days(7)))"
    );
    let attachment = crate::model::Attachment {
        key: "mxc://example.org/secret-media".into(),
        name: "secret-plan.pdf".into(),
        size: Some(42),
        kind: crate::model::MediaKind::File,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            matrix_sdk::ruma::OwnedMxcUri::from("mxc://example.org/secret-media"),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    };
    let save_dir = MatrixCmd::SaveFile {
        file: attachment.clone(),
        to: crate::files::SaveTo::Dir("/home/alice/secret-folder".into()),
        open: false,
        max_bytes: None,
    };
    assert_eq!(format!("{save_dir:?}"), "SaveFile(Dir, open: false)");
    let save_download = MatrixCmd::SaveFile {
        file: attachment.clone(),
        to: crate::files::SaveTo::Download,
        open: true,
        max_bytes: Some(crate::files::DESKTOP_DOWNLOAD_LIMIT),
    };
    assert_eq!(
        format!("{save_download:?}"),
        "SaveFile(Download, open: true)"
    );
    let fetch_video = MatrixCmd::FetchVideo {
        id: 9,
        file: crate::model::Attachment {
            mime: Some("video/x-secret-vendor".into()),
            ..attachment
        },
        max_bytes: 100_000_000,
    };
    let fetch_video_dbg = format!("{fetch_video:?}");
    assert_eq!(fetch_video_dbg, "FetchVideo(video 9, max 100000000)");
    assert_eq!(format!("{:?}", MatrixCmd::CancelVideo), "CancelVideo");
    let video_fetched = MatrixEvent::VideoFetched {
        id: 9,
        result: Ok(b"classified-video".to_vec().into()),
    };
    assert_eq!(
        format!("{video_fetched:?}"),
        "VideoFetched(video 9, ok: true)"
    );
    let held = crate::files::Content::Held(crate::files::HeldDownload::new(Checked::of(
        b"classified-video",
    )));
    assert_eq!(format!("{held:?}"), "Held(16 bytes)");
    let video_held = MatrixEvent::VideoFetched {
        id: 9,
        result: Ok(held),
    };
    assert_eq!(format!("{video_held:?}"), "VideoFetched(video 9, ok: true)");
    let video_err = MatrixEvent::VideoFetched {
        id: 9,
        result: Err(crate::video::FetchError::TooLarge),
    };
    assert_eq!(format!("{video_err:?}"), "VideoFetched(video 9, ok: false)");
    let saved_bytes_event = MatrixEvent::FileSaved {
        key: "mxc://example.org/secret-media".into(),
        open: true,
        result: Ok(crate::files::Saved::Bytes {
            name: "secret-plan.pdf".into(),
            mime: "application/pdf".into(),
            data: b"classified".to_vec().into(),
        }),
    };
    assert_eq!(format!("{saved_bytes_event:?}"), "FileSaved(ok: true)");
    let command = MatrixCmd::Collect(CollectCmd::Unread {
        request: 7,
        room_id: "!room:example.org".into(),
        from: Some("$event:example.org".into()),
        newest: 50,
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Unread(request 7, from: true))"
    );
    let command = MatrixCmd::Collect(CollectCmd::Last {
        request: 8,
        room_id: "!room:example.org".into(),
        count: 50,
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Last(request 8, 50 messages))"
    );
    assert_eq!(
        command.describe(),
        "Collect(Last(request 8, !room:example.org, 50 messages))"
    );
    // The gallery's walk: no room, no place in the history, no file names.
    let command = MatrixCmd::Collect(CollectCmd::Gallery {
        request: 9,
        room_id: "!room:example.org".into(),
        from: Some("s72_secret_place".into()),
        most: 5_000,
        memory: Some(WalkMemory::default()),
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Gallery(request 9, from: true, 5000 events, memory: true))"
    );
    assert_eq!(
        command.describe(),
        "Collect(Gallery(request 9, !room:example.org, from: true, 5000 events, memory: true))"
    );
    for (event, shown) in [
        (
            CollectEvent::Gallery {
                request: 9,
                found: vec![crate::gallery::Item {
                    id: "$event:example.org".into(),
                    kind: crate::gallery::Kind::File,
                    name: "secret-plans.pdf".into(),
                    size: Some(12),
                    sender: "Alice of example.org".into(),
                    sent_at: Some(1),
                    time: "12:00".into(),
                    date: Some(jiff::civil::date(2026, 12, 8)),
                    day: String::new(),
                    image: None,
                    file: None,
                }],
                gone: vec!["$gone:example.org".into()],
                looked: 100,
            },
            "Collect(Gallery(request 9, 1 found, 1 gone, 100 looked at))",
        ),
        (
            CollectEvent::GalleryDone {
                request: 9,
                end: GalleryEnd {
                    cut: Some(crate::collect::Cut::Limit),
                    from: Some("s72_secret_place".into()),
                },
                memory: Some(WalkMemory::default()),
            },
            "Collect(GalleryDone(request 9, GalleryEnd { cut: Some(Limit), from: true }, memory: true))",
        ),
        (
            CollectEvent::Progress {
                request: 6,
                loaded: 200,
            },
            "Collect(Progress(request 6, 200 loaded))",
        ),
        (
            CollectEvent::Unread {
                request: 7,
                result: Ok(UnreadText {
                    text: "the secret plan for example.org".into(),
                    messages: 1,
                    cut: false,
                    known: true,
                    stopped: None,
                }),
            },
            "Collect(Unread(request 7, 1 messages))",
        ),
        (
            CollectEvent::Archived {
                request: 6,
                result: Ok(Archived {
                    saved: crate::files::Saved::Path("/home/alice/secret-folder/Plans.md".into()),
                    messages: 3,
                    cut: None,
                }),
            },
            "Collect(Archived(request 6, 3 messages))",
        ),
        (
            CollectEvent::Archived {
                request: 6,
                result: Ok(Archived {
                    saved: crate::files::Saved::Bytes {
                        name: "Plans-of-example.md".into(),
                        mime: "text/markdown".into(),
                        data: b"# Plans of example.org".to_vec().into(),
                    },
                    messages: 3,
                    cut: None,
                }),
            },
            "Collect(Archived(request 6, 3 messages))",
        ),
        (
            CollectEvent::Archived {
                request: 6,
                result: Err("could not write /home/alice/secret-folder".into()),
            },
            "Collect(Archived(request 6, ok: false))",
        ),
    ] {
        assert_eq!(format!("{:?}", MatrixEvent::Collect(event)), shown);
    }
    let told = crate::agent::proto::Msg {
        event_id: "$event:example.org".into(),
        sender: "@alice:example.org".into(),
        sender_name: "Alice of example.org".into(),
        timestamp_ms: 1,
        kind: "text".into(),
        body: "the secret plan for example.org".into(),
        edited: false,
        own: false,
        truncated: false,
        hidden_characters: false,
        warning: None,
        verified: true,
        untrusted: None,
        reply_to: Some("$secret:example.org".into()),
        media: Some(crate::agent::proto::MediaHint {
            kind: "file".into(),
            bytes: Some(7),
            mime: Some("example.org/secret".into()),
        }),
        reactions: vec![crate::agent::proto::Reaction {
            key: "example.org".into(),
            count: 1,
        }],
    };
    let found = told.clone();
    for (event, shown) in [
        (
            AgentEvent::Sent {
                request: 4,
                result: Ok("$event:example.org".into()),
            },
            "Agent(Sent(request 4, ok: true))",
        ),
        (
            AgentEvent::Sent {
                request: 4,
                result: Err("#secret:example.org refused it".into()),
            },
            "Agent(Sent(request 4, ok: false))",
        ),
        (
            AgentEvent::Read {
                request: 5,
                result: Ok(vec![told.clone()].into()),
            },
            "Agent(Read(request 5, 1 messages))",
        ),
        (
            AgentEvent::Watched {
                room_id: "!room:example.org".into(),
                messages: vec![told.clone(), told],
            },
            "Agent(Watched(2 messages))",
        ),
        (
            AgentEvent::WatchEnded {
                room_id: "!room:example.org".into(),
                reason: "not in #secret:example.org".into(),
            },
            "Agent(WatchEnded)",
        ),
        (
            AgentEvent::Found {
                request: 6,
                result: Ok(Box::new(Found {
                    message: found,
                    name: Some("plan of example.org.pdf".into()),
                    file: Ok(HeldFile::for_test("secret")),
                })),
            },
            "Agent(Found(request 6, ok: true))",
        ),
        (
            AgentEvent::Fetched {
                request: 7,
                result: Ok(b"example.org".to_vec()),
            },
            "Agent(Fetched(request 7, 11 bytes))",
        ),
    ] {
        assert_eq!(format!("{:?}", MatrixEvent::Agent(event)), shown);
    }
    let event = MatrixEvent::Agent(AgentEvent::WatchEnded {
        room_id: "!room:example.org".into(),
        reason: "gone".into(),
    });
    assert_eq!(
        event.describe(),
        "Agent(WatchEnded(!room:example.org, gone))"
    );
    let event = MatrixEvent::Timeline {
        room_id: "!room:example.org".into(),
        generation: 3,
        messages: Vec::new(),
        reached_start: true,
        detached: None,
    };
    assert_eq!(
        format!("{event:?}"),
        "Timeline(generation 3, 0 messages, start: true, detached: false)"
    );
    let failed = "Could not join #secret:example.org: not allowed";
    for event in [
        MatrixEvent::ActionFailed(failed.into()),
        MatrixEvent::Error(failed.into()),
        MatrixEvent::LoginFailed(failed.into()),
        MatrixEvent::Sync(SyncStatus::Error(failed.into())),
        MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        },
        MatrixEvent::Blocked {
            hold: Hold::Unreadable,
            reason: failed.into(),
        },
    ] {
        let text = format!("{event:?}");
        assert!(!text.contains("example.org"), "{text}");
    }
    let blocked = MatrixEvent::Blocked {
        hold: Hold::Keyring,
        reason: failed.into(),
    };
    assert_eq!(format!("{blocked:?}"), "Blocked(Keyring)");
    assert_eq!(format!("{:?}", MatrixCmd::RetryRestore), "RetryRestore");
    assert_eq!(
        MatrixEvent::ActionFailed(failed.into()).describe(),
        format!("ActionFailed({failed})")
    );
    let packs = |room_id: Option<&str>| MatrixEvent::EmotePacks {
        room_id: room_id.map(str::to_owned),
        catalog: EmoteCatalog::default(),
    };
    let event = packs(Some("!room:example.org"));
    assert_eq!(
        format!("{event:?}"),
        "EmotePacks(EmoteCatalog { packs: 0 })"
    );
    assert_eq!(
        event.describe(),
        "EmotePacks(!room:example.org, EmoteCatalog { packs: 0 })"
    );
    assert_eq!(
        format!("{:?}", packs(None)),
        "EmotePacks(no room, EmoteCatalog { packs: 0 })"
    );
    let cmd = MatrixCmd::SetImagePackEnabledGlobally {
        room_id: "!packroom:example.org".into(),
        state_key: "secret_state_key".into(),
        enabled: true,
    };
    let cmd_dbg = format!("{cmd:?}");
    assert_eq!(cmd_dbg, "SetImagePackEnabledGlobally(true)");
    assert!(!cmd_dbg.contains("packroom"), "{cmd_dbg}");
    assert!(!cmd_dbg.contains("secret_state_key"), "{cmd_dbg}");
    assert!(cmd.describe().contains("!packroom:example.org"));

    let res = MatrixEvent::ImagePackGlobalResult {
        room_id: "!packroom:example.org".into(),
        state_key: "secret_state_key".into(),
        enabled: false,
        result: Err("raw error detail".into()),
    };
    let res_dbg = format!("{res:?}");
    assert_eq!(res_dbg, "ImagePackGlobalResult(false, ok: false)");
    assert!(!res_dbg.contains("packroom"), "{res_dbg}");
    assert!(!res_dbg.contains("secret_state_key"), "{res_dbg}");
    assert!(!res_dbg.contains("raw error detail"), "{res_dbg}");
    assert!(res.describe().contains("!packroom:example.org"));

    // Setting up recovery: neither the recovery key, nor the password, nor where the
    // key file goes, nor the web page, nor what went wrong; not even in `describe`.
    const KEY: &str = "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC";
    let commands = [
        MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request: 1,
            password: Some(zeroize::Zeroizing::new("hunter2".to_owned())),
        }),
        MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey {
            request: 2,
            may_lose: false,
        }),
        MatrixCmd::Devices(DevicesCmd::SaveRecoveryKey {
            request: 3,
            dir: "/home/someone/Downloads".into(),
            name: "matrix-rat-recovery-key-2026-12-11.txt".into(),
            text: zeroize::Zeroizing::new(format!("Recovery key: {KEY}")),
        }),
        MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint),
        MatrixCmd::Devices(DevicesCmd::KeyConfirmed),
        MatrixCmd::Devices(DevicesCmd::Catch {
            request: 4,
            command: CatchCmd::On {
                key: RecoveryKey::new(KEY.to_owned()),
                may_lose: true,
            },
        }),
        MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request: 6 }),
    ];
    let outcomes = [
        RecoveryOutcome::Done {
            key: RecoveryKey::new(KEY.to_owned()),
            old_key_left: true,
        },
        RecoveryOutcome::NeedsPassword { rejected: true },
        RecoveryOutcome::Web {
            url: Some("https://account.example.org/?action=org.matrix.cross_signing_reset".into()),
        },
        RecoveryOutcome::BackupExists,
        RecoveryOutcome::Failed("raw error detail".into()),
    ];
    let events = outcomes
        .into_iter()
        .map(|outcome| {
            MatrixEvent::Devices(DevicesEvent::Recovery {
                request: 1,
                outcome,
            })
        })
        .chain([
            MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
                url: Some("https://account.example.org/approve".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::RecoveryKeySaved {
                request: 3,
                result: Ok("/home/someone/Downloads/recovery.txt".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::RecoveryKeySaved {
                request: 3,
                result: Err("raw error detail".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::RecoveryHint),
            MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed),
            MatrixEvent::Devices(DevicesEvent::Catch {
                request: 4,
                outcome: CatchOutcome::Loses(RecoveryKey::new(KEY.to_owned())),
            }),
            MatrixEvent::Devices(DevicesEvent::Catch {
                request: 5,
                outcome: CatchOutcome::Failed("raw error detail".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::CatchesAfterLogout {
                request: 6,
                caught: true,
            }),
        ]);
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?} {}\n", command.describe()));
    }
    for event in events {
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    for secret in [
        "EsTx",
        "Key1",
        "zABC",
        "hunter2",
        "someone",
        "recovery-key",
        "recovery.txt",
        "account.example.org",
        "raw error detail",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    assert!(text.contains("SetUpRecovery(1, password: true)"), "{text}");
    assert!(
        text.contains("Recovery(1, Done(old key left: true))"),
        "{text}"
    );
    assert!(text.contains("RecoveryKeySaved(3, ok: false)"), "{text}");

    // Adding a device: neither the code, nor the digits, nor the address (which has
    // the code to approve in it); not even in `describe`.
    let commands = [
        MatrixCmd::Devices(DevicesCmd::GrantSupport { request: 1 }),
        MatrixCmd::Devices(DevicesCmd::Grant { request: 2 }),
        MatrixCmd::Devices(DevicesCmd::GrantDigits {
            request: 3,
            digits: 97,
        }),
        MatrixCmd::Devices(DevicesCmd::GrantCancel { request: 4 }),
    ];
    let steps = [
        GrantStep::Code(CodeData(b"aaaa".to_vec())),
        GrantStep::Scanned,
        GrantStep::Approve {
            address: "https://account.example.org/link?code=ABCD-EFGH".into(),
            at_login_server: false,
        },
        GrantStep::Keys,
        GrantStep::Done,
        GrantStep::Ended(GrantEnd::Expired),
    ];
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?} {}\n", command.describe()));
    }
    for step in steps {
        let event = MatrixEvent::Devices(DevicesEvent::Grant { request: 5, step });
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    let event = MatrixEvent::Devices(DevicesEvent::GrantSupport {
        request: 6,
        support: GrantSupport::NotOffered,
    });
    text.push_str(&format!("{event:?} {}\n", event.describe()));
    for secret in ["97", "aaaa", "[", "account", "example", "ABCD"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    // But what happened is there to be read.
    for said in ["GrantDigits(3)", "Expired", "NotOffered"] {
        assert!(text.contains(said), "{said} not in {text}");
    }

    // The login by a code: not the code, the digits, or the code of the approval page.
    let commands = [
        MatrixCmd::LoginQr {
            request: 1,
            homeserver: "https://matrix.example.org".into(),
        },
        MatrixCmd::LoginQrDigits {
            request: 2,
            digits: 97,
        },
    ];
    let steps = [
        QrLoginStep::Code(CodeData(b"aaaa".to_vec())),
        QrLoginStep::Scanned,
        QrLoginStep::Approve {
            user_code: Some("ABCD-EFGH".into()),
        },
        QrLoginStep::Keys,
        QrLoginStep::Ended {
            end: QrLoginEnd::WrongDigits,
            left: Left::Nothing,
        },
    ];
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?}\n"));
    }
    text.push_str(&commands[1].describe());
    for step in steps {
        let event = MatrixEvent::LoginQr { request: 5, step };
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    for secret in ["97", "aaaa", "[", "example", "ABCD"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    for said in ["LoginQr(1)", "LoginQrDigits(2)", "Ended(WrongDigits"] {
        assert!(text.contains(said), "{said} not in {text}");
    }

    // Changed identities: neither the room watched, nor the people and their names,
    // nor what went wrong; not even in `describe`.
    use crate::identity::{ChangedPerson, IdentityKey, Warning};
    let key = Some(IdentityKey([213; 32]));
    let commands = [
        MatrixCmd::Identity(IdentityCmd::Watch(Some(IdentityWatch {
            id: 2,
            room_id: "!hidden:example.org".into(),
        }))),
        MatrixCmd::Identity(IdentityCmd::Resolve {
            request: 5,
            user_id: "@bob:example.org".into(),
            warning: Warning::VerifiedChanged,
            key,
        }),
    ];
    let events = [
        MatrixEvent::Identity(IdentityEvent::Changed {
            watch: 2,
            people: vec![
                ChangedPerson::new(
                    "@bob:example.org".into(),
                    Some("Bob Secret"),
                    true,
                    Warning::Changed,
                )
                .with_key(key),
                ChangedPerson::new(
                    "@bob2:example.org".into(),
                    Some("Bob Secret"),
                    true,
                    Warning::Lapsed,
                ),
            ],
            total: 3,
        }),
        MatrixEvent::Identity(IdentityEvent::Resolved {
            request: 5,
            result: Err("raw error detail".into()),
        }),
    ];
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?} {}\n", command.describe()));
    }
    for event in &events {
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    for private in ["hidden", "bob", "Bob", "Secret", "raw error detail", "213"] {
        assert!(!text.contains(private), "{private} in {text}");
    }
    assert!(
        text.contains("Identity(Resolve(request 5, VerifiedChanged))"),
        "{text}"
    );
    assert!(
        text.contains("Identity(Changed(watch 2, 2 of 3))"),
        "{text}"
    );
    // A page of history that failed says which request, and nothing of why.
    let failed = MatrixEvent::PaginateFailed {
        generation: 7,
        newer: false,
    };
    assert_eq!(format!("{failed:?}"), "PaginateFailed(generation 7)");
    let failed = MatrixEvent::PaginateFailed {
        generation: 7,
        newer: true,
    };
    assert_eq!(format!("{failed:?}"), "PaginateFailed(generation 7, newer)");
}

/// A sync brings several changes of the room list at once: they are summarized once
/// together, [`ROOMS_SETTLE`] after the first, which later ones do not put off. The
/// first rooms after a start are listed at once.
#[test]
fn changes_of_the_room_list_close_together_are_summarized_once() {
    let ms = std::time::Duration::from_millis;
    let start = crate::time::Instant::now();
    let mut due = RoomsDue::default();
    // Before the first rooms, a change waits as any does; its summary, of no rooms
    // yet, is not the first list.
    due.soon(start);
    assert_eq!(due.at, Some(start + ROOMS_SETTLE));
    due.made();
    assert_eq!(due.at, None);
    due.soon(start + ms(40));
    // The first rooms: at once, also with a change waiting, and nothing waits after it.
    assert!(due.rooms_came(start + ms(45)));
    due.made();
    assert_eq!(due.at, None);
    // Then rooms, a count, someone ignored: one summary for them all.
    assert!(!due.rooms_came(start + ms(100)));
    due.soon(start + ms(110));
    assert!(!due.rooms_came(start + ms(125)));
    assert_eq!(due.at, Some(start + ms(100) + ROOMS_SETTLE));
    due.made();
    assert_eq!(due.at, None);
    // The next change waits anew.
    due.soon(start + ms(200));
    assert_eq!(due.at, Some(start + ms(200) + ROOMS_SETTLE));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_to_a_space_is_listed_with_the_rooms_and_a_space_we_are_in_is_not() {
    use super::spaces::fake;
    let server = fake::Server::start(serde_json::json!({
        "join": {
            "!work:localhost": fake::joined(true, vec![]),
            "!rats:localhost": fake::joined(false, vec![]),
        },
        "invite": { "!club:localhost": fake::invited(true) },
        "knock": { "!guild:localhost": fake::knocked(true) },
    }))
    .await;
    let client = fake::client(&server).await;
    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    // All but one are spaces, as far as the store knows, whatever our membership.
    let spaces = rooms.iter().filter(|room| room.is_space()).count();
    assert_eq!((rooms.len(), spaces), (4, 3));
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let settings = client.notification_settings().await;
    let mut listed: Vec<(String, RoomCategory)> = summarize(
        &rooms,
        &Previews::default(),
        &names::Names::default(),
        &ignored,
        &left::LeftRooms::default(),
        &settings,
        &notify::OwnMembers::default(),
    )
    .await
    .into_iter()
    .map(|room| (room.id, room.category))
    .collect();
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        listed,
        [
            ("!club:localhost".to_owned(), RoomCategory::Invite),
            ("!guild:localhost".to_owned(), RoomCategory::Knock),
            ("!rats:localhost".to_owned(), RoomCategory::Room),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn room_display_name_on_unnamed_room_keeps_cache_empty() {
    use matrix_sdk::ruma::room_id;

    use super::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            if request.method == "POST"
                && request.path == "/_matrix/client/v3/rooms/!fresh:localhost/join"
            {
                Some(fake::Reply::Json(
                    r#"{"room_id":"!fresh:localhost"}"#.to_owned(),
                ))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client
        .join_room_by_id(room_id!("!fresh:localhost"))
        .await
        .unwrap();
    assert!(room.cached_display_name().is_none());

    assert_eq!(room_display_name(&room), UNNAMED_ROOM);
    assert!(
        room.cached_display_name().is_none(),
        "reading a provisional name must not write cached_display_name"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn room_display_name_returns_synced_name_and_hero_name() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::room_id;
    use matrix_sdk_base::RoomDisplayName;

    use super::spaces::fake;

    let syncs = AtomicUsize::new(0);
    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(move |request| {
            if request.method == "POST"
                && request.path == "/_matrix/client/v3/rooms/!named:localhost/join"
            {
                return Some(fake::Reply::Json(
                    r#"{"room_id":"!named:localhost"}"#.to_owned(),
                ));
            }
            if !request.path.ends_with("/sync") {
                return None;
            }
            if syncs.fetch_add(1, Ordering::SeqCst) == 0 {
                // First sync: an unnamed DM room with Bob as hero, no !named room yet.
                let dm = serde_json::json!({
                    "state": { "events": [
                        fake::state("m.room.create", "", serde_json::json!({
                            "creator": fake::ME,
                            "room_version": "10",
                        })),
                        fake::state("m.room.member", fake::ME, serde_json::json!({
                            "membership": "join",
                        })),
                        {
                            "type": "m.room.member",
                            "state_key": "@bob:localhost",
                            "sender": "@bob:localhost",
                            "event_id": "$member-bob-dm",
                            "origin_server_ts": 100,
                            "content": { "membership": "join", "displayname": "Bob" },
                        },
                    ] },
                    "timeline": { "events": [], "limited": false },
                    "summary": { "m.joined_member_count": 2, "m.heroes": ["@bob:localhost"] },
                });
                Some(fake::Reply::Json(
                    serde_json::json!({
                        "next_batch": "s1",
                        "rooms": { "join": { "!dm:localhost": dm } },
                    })
                    .to_string(),
                ))
            } else {
                // Second sync: delivers m.room.name for the previously joined !named room.
                let named = fake::joined(
                    false,
                    vec![fake::state(
                        "m.room.name",
                        "",
                        serde_json::json!({ "name": "Doctor Cache Room" }),
                    )],
                );
                Some(fake::Reply::Json(
                    serde_json::json!({
                        "next_batch": "s2",
                        "rooms": { "join": { "!named:localhost": named } },
                    })
                    .to_string(),
                ))
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;

    let dm = client.get_room(room_id!("!dm:localhost")).unwrap();
    assert_eq!(
        dm.cached_display_name(),
        Some(RoomDisplayName::Calculated("Bob".to_owned()))
    );
    assert_eq!(room_display_name(&dm), "Bob");

    let named = client
        .join_room_by_id(room_id!("!named:localhost"))
        .await
        .unwrap();
    assert!(named.cached_display_name().is_none());
    assert_eq!(room_display_name(&named), "Empty Room");
    assert!(named.cached_display_name().is_none());

    client.sync_once(SyncSettings::default()).await.unwrap();
    assert_eq!(
        named.cached_display_name(),
        Some(RoomDisplayName::Named("Doctor Cache Room".to_owned()))
    );
    assert_eq!(room_display_name(&named), "Doctor Cache Room");
}

#[tokio::test(flavor = "multi_thread")]
async fn summarize_leaves_unnamed_room_cached_display_name_unset() {
    use matrix_sdk::ruma::room_id;

    use super::spaces::fake;

    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            if request.method == "POST"
                && request.path == "/_matrix/client/v3/rooms/!fresh:localhost/join"
            {
                Some(fake::Reply::Json(
                    r#"{"room_id":"!fresh:localhost"}"#.to_owned(),
                ))
            } else {
                None
            }
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let fresh = client
        .join_room_by_id(room_id!("!fresh:localhost"))
        .await
        .unwrap();
    assert!(fresh.cached_display_name().is_none());

    let rooms: Vector<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).collect();
    let (_ignore, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
    let settings = client.notification_settings().await;
    let summaries = summarize(
        &rooms,
        &Previews::default(),
        &names::Names::default(),
        &ignored,
        &left::LeftRooms::default(),
        &settings,
        &notify::OwnMembers::default(),
    )
    .await;
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, "!fresh:localhost");
    assert_eq!(summaries[0].name, "Empty Room");
    assert!(
        fresh.cached_display_name().is_none(),
        "summarize must not populate cached_display_name with Empty"
    );
}

/// The room list reports each room's latest message.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn rooms_come_with_their_latest_message() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-preview-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    // With the app's options: the latest-event backfill runs, as for users.
    let (handle, mut events) = spawn_app(paths, false);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let text = format!("preview {}", std::process::id());
    let mut sent = false;
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        if !sent {
                            sent = true;
                            // As the app does once it is logged in.
                            handle.send(MatrixCmd::Previews(true));
                            handle.send(MatrixCmd::Send {
                                send: 0,
                                room_id: room.id.clone(),
                                message: crate::format::parse(&text),
                                reply_to: None,
                            });
                        }
                        if let Some(preview) = &room.preview
                            && preview.contains(&text)
                        {
                            return preview.clone();
                        }
                    }
                }
                _ => {}
            }
        }
    };
    let preview = tokio::time::timeout(Duration::from_secs(45), wait)
        .await
        .expect("timed out waiting for the latest message of a room");
    assert_eq!(preview, format!("You: {text}"));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// End-to-end check against a local homeserver. Start one with
/// `scripts/dev-homeserver.sh`, create the user, then run:
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn password_login_sync_and_restore() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let root = std::env::temp_dir().join(format!("matrix-rat-it-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();

    async fn until_rooms(events: &mut crate::matrix::MatrixEventRx) -> (bool, Vec<RoomSummary>) {
        let mut needed_login = false;
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::NeedLogin { .. } => needed_login = true,
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if !rooms.is_empty() => return rooms,
                    _ => {}
                }
                if needed_login {
                    return Vec::new();
                }
            }
        };
        let rooms = tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("timed out waiting for rooms");
        (needed_login, rooms)
    }

    // First run: no session, so the worker asks for a login.
    let (handle, mut events) = spawn(paths.clone());
    let (needed_login, _) = until_rooms(&mut events).await;
    assert!(needed_login);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let (_, rooms) = until_rooms(&mut events).await;
    assert!(!rooms.is_empty());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    // Second run: the saved session is restored without logging in again.
    let (handle, mut events) = spawn(paths.clone());
    let (needed_login, rooms) = until_rooms(&mut events).await;
    assert!(!needed_login, "session was not restored");
    assert!(!rooms.is_empty());
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// Sends a message into the first joined room and waits for the server to confirm
/// it. Same setup as above; the user must have joined at least one room.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn send_and_see_it_confirmed() {
    use crate::model::SendState;
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-send-{}", std::process::id()));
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
        username,
        password: password.into(),
    });

    let body = format!("integration test {}", std::process::id());
    let wait = async {
        let mut room_id = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    let joined = rooms.iter().find(|r| !r.is_pending());
                    if let Some(room) = joined {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        handle.send(MatrixCmd::Send {
                            send: 0,
                            room_id: room.id.clone(),
                            message: crate::format::parse(&format!("**{body}**")),
                            reply_to: None,
                        });
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } => {
                    // The debug output must not contain message text.
                    let debug = format!(
                        "{:?}",
                        MatrixEvent::Timeline {
                            room_id: String::new(),
                            generation: 1,
                            messages: messages.clone(),
                            reached_start: false,
                            detached: None,
                        }
                    );
                    assert!(!debug.contains(&body));
                    let confirmed = messages.iter().any(|m| {
                        m.body.contains(&body)
                            && m.state == SendState::Sent
                            && m.own
                            && m.html.as_deref().is_some_and(|h| h.contains("<strong>"))
                            && matches!(m.item, Some(ItemRef::Event(_)))
                    });
                    if confirmed {
                        return;
                    }
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("timed out waiting for the sent message");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// What the server has about the poll: the type and the time of each event, oldest first.
async fn about_the_poll(client: &Client, room: &str, poll: &str) -> Vec<(String, u64)> {
    use matrix_sdk::ruma::api::client::relations::get_relating_events::v1::Request;
    use matrix_sdk::ruma::{EventId, RoomId};

    let (room, poll) = (RoomId::parse(room).unwrap(), EventId::parse(poll).unwrap());
    let answer = client.send(Request::new(room, poll)).await;
    let events = answer.expect("what is about the poll").chunk;
    let events = events.iter().rev().map(|event| {
        let kind = event.get_field("type").unwrap().unwrap();
        (kind, event.get_field("origin_server_ts").unwrap().unwrap())
    });
    events.collect()
}

/// A poll from start to end, and a sticker, against a real server: what the worker
/// sends must come back through the SDK's timeline as what the UI shows. The poll is
/// ended right after the vote in it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_poll_is_started_voted_in_and_ended_and_a_sticker_arrives() {
    use crate::model::SendState;
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    // The sticker's picture is a real one on the server: the room it lands in is
    // shared, and every later client that shows it fetches it (an address the
    // server does not have fails each of them).
    let picture = crate::upload::tests::png(64, 64);
    let picture_size = picture.len() as u64;
    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat sticker test")
        .send()
        .await
        .unwrap();
    let sticker_url = uploader
        .media()
        .upload(&mime::IMAGE_PNG, picture, None)
        .await
        .expect("the sticker's picture is uploaded")
        .content_uri
        .to_string();
    let root = std::env::temp_dir().join(format!("matrix-rat-poll-{}", std::process::id()));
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
        username,
        password: password.into(),
    });

    let question = format!("poll test {}?", std::process::id());
    let sticker = format!("sticker test {}", std::process::id());
    let wait = async {
        let mut room_id: Option<String> = None;
        let mut ending = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if room_id.is_none() => {
                    if let Some(room) = rooms.iter().find(|r| !r.is_pending()) {
                        room_id = Some(room.id.clone());
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room.id.clone(),
                            generation: 1,
                        });
                        handle.send(MatrixCmd::SendPoll {
                            room_id: room.id.clone(),
                            question: question.clone(),
                            answers: vec!["one".into(), "  ".into(), "two".into()],
                            disclosed: true,
                            max_selections: 1,
                        });
                        handle.send(MatrixCmd::SendSticker {
                            room_id: room.id.clone(),
                            name: sticker.clone(),
                            url: sticker_url.clone(),
                            dimensions: Some((64, 64)),
                            size: Some(picture_size),
                            mime: Some("image/png".into()),
                        });
                    }
                }
                MatrixEvent::Timeline {
                    generation: 1,
                    messages,
                    ..
                } => {
                    let room_id = room_id.clone().expect("a room is open");
                    let sticker_seen = messages.iter().any(|m| {
                        m.own
                            && m.state == SendState::Sent
                            && m.image
                                .as_ref()
                                .is_some_and(|image| image.sticker && image.name == sticker)
                    });
                    let Some(message) = messages.iter().find(|m| {
                        m.state == SendState::Sent
                            && m.poll.as_ref().is_some_and(|p| p.question == question)
                    }) else {
                        continue;
                    };
                    // Voting needs the event's id, which the server has to give first.
                    let Some(ItemRef::Event(poll_event_id)) = message.item.clone() else {
                        continue;
                    };
                    let poll = message.poll.as_ref().unwrap();
                    // The blank answer was dropped on the way out.
                    let texts: Vec<&str> = poll.answers.iter().map(|a| a.text.as_str()).collect();
                    assert_eq!(texts, ["one", "two"]);
                    assert!(poll.disclosed && !poll.is_multi());
                    // The question is not in what a log line of this event would hold.
                    let debug = format!(
                        "{:?}",
                        MatrixEvent::Timeline {
                            room_id: String::new(),
                            generation: 1,
                            messages: messages.clone(),
                            reached_start: false,
                            detached: None,
                        }
                    );
                    assert!(!debug.contains(&question));
                    if !ending {
                        assert!(message.editable(), "an unvoted own poll can be edited");
                        ending = true;
                        handle.send(MatrixCmd::VotePoll {
                            room_id: room_id.clone(),
                            poll_event_id: poll_event_id.clone(),
                            answers: vec![poll.answers[1].id.clone()],
                        });
                        handle.send(MatrixCmd::EndPoll {
                            room_id,
                            poll_event_id,
                            number: None,
                        });
                    } else if poll.ended && sticker_seen {
                        assert_eq!(poll.winner_max(), 1);
                        assert_eq!(poll.total_voters, 1);
                        assert!(poll.answers[1].own && !poll.answers[0].own);
                        assert!(!message.editable());
                        let about = about_the_poll(&uploader, &room_id, &poll_event_id).await;
                        let kinds: Vec<_> = about.iter().map(|(kind, _)| &kind[..]).collect();
                        let plain = ["response", "end"]
                            .map(|what| format!("org.matrix.msc3381.poll.{what}"));
                        assert!(
                            kinds == plain || kinds == ["m.room.encrypted"; 2],
                            "the vote, then the end: {kinds:?}"
                        );
                        assert!(about[0].1 <= about[1].1);
                        return;
                    }
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(40), wait)
        .await
        .expect("timed out waiting for the poll and the sticker");
    // Its device is not needed any more; what it uploaded stays.
    let _ = uploader.logout().await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

struct MockMatrixServer {
    base_url: String,
    expire_soft: std::sync::Arc<std::sync::atomic::AtomicBool>,
    expire_hard: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync is answered with what the client cannot read.
    bad_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync gets no answer, ever: a hung server.
    stall_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sync requests so far.
    syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Sync requests are held, never answered, as a long poll that does not end:
    /// one goes only when the client closes it, which it does when its sync stops.
    hold_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sync requests held now ([`Self::hold_sync`]).
    held_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Messages sent so far (`PUT …/send/m.room.message/…`), each try.
    messages: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Every message sent is answered 503: a passing failure.
    fail_sends: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync asked from a position is answered 500: a server that fails on the
    /// session's position.
    fail_pos: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Syncs asked from no position (a fresh start of a sync session) once the server
    /// has failed on a position.
    fresh_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Logins get a refresh token too, and every refresh is answered as one with a
    /// token used before: 403 `M_FORBIDDEN`.
    refuse_refresh: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Before [`Self::refuse_refresh`] does so, one refresh is answered with new
    /// tokens, which run out like the first ones.
    refresh_once: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The next message sent is held until [`Self::let_send_go`] says so, then answered
    /// as one with an access token that ran out.
    expire_send: std::sync::Arc<std::sync::atomic::AtomicBool>,
    let_send_go: std::sync::Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockMatrixServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockMatrixServer {
    async fn start(different_reauth_device: bool) -> Self {
        Self::start_inner(different_reauth_device, false).await
    }

    async fn start_with_room(different_reauth_device: bool) -> Self {
        Self::start_inner(different_reauth_device, true).await
    }

    async fn start_inner(different_reauth_device: bool, include_room: bool) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let expire_soft = Arc::new(AtomicBool::new(false));
        let expire_hard = Arc::new(AtomicBool::new(false));
        let bad_sync = Arc::new(AtomicBool::new(false));
        let stall_sync = Arc::new(AtomicBool::new(false));
        let syncs = Arc::new(AtomicUsize::new(0));
        let hold_sync = Arc::new(AtomicBool::new(false));
        let held_syncs = Arc::new(AtomicUsize::new(0));
        let messages = Arc::new(AtomicUsize::new(0));
        let logins = Arc::new(AtomicUsize::new(0));
        let fail_sends = Arc::new(AtomicBool::new(false));
        let fail_pos = Arc::new(AtomicBool::new(false));
        let fresh_syncs = Arc::new(AtomicUsize::new(0));
        let pos_failures = Arc::new(AtomicUsize::new(0));
        let refuse_refresh = Arc::new(AtomicBool::new(false));
        let refresh_once = Arc::new(AtomicBool::new(false));
        let expire_send = Arc::new(AtomicBool::new(false));
        let let_send_go = Arc::new(tokio::sync::Notify::new());

        let es = expire_soft.clone();
        let eh = expire_hard.clone();
        let bad = bad_sync.clone();
        let stall = stall_sync.clone();
        let counted = syncs.clone();
        let hold = hold_sync.clone();
        let held = held_syncs.clone();
        let sent = messages.clone();
        let failing = fail_sends.clone();
        let failing_pos = fail_pos.clone();
        let fresh = fresh_syncs.clone();
        let pos_failed = pos_failures.clone();
        let used_refresh = refuse_refresh.clone();
        let good_refresh = refresh_once.clone();
        let expiring_send = expire_send.clone();
        let send_goes = let_send_go.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let es = es.clone();
                let eh = eh.clone();
                let bad = bad.clone();
                let stall = stall.clone();
                let counted = counted.clone();
                let hold = hold.clone();
                let held = held.clone();
                let sent = sent.clone();
                let logins = logins.clone();
                let failing = failing.clone();
                let sent = sent.clone();
                let failing_pos = failing_pos.clone();
                let fresh = fresh.clone();
                let pos_failed = pos_failed.clone();
                let used_refresh = used_refresh.clone();
                let good_refresh = good_refresh.clone();
                let expiring_send = expiring_send.clone();
                let send_goes = send_goes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut lines = req.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let raw_path = parts.next().unwrap_or("/");
                    let path = raw_path.split('?').next().unwrap_or("/");
                    let auth_tok = lines.clone().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("authorization").then(|| {
                            v.trim()
                                .strip_prefix("Bearer ")
                                .unwrap_or(v.trim())
                                .to_owned()
                        })
                    });

                    if path.contains("sync") && stall.load(Ordering::SeqCst) {
                        counted.fetch_add(1, Ordering::SeqCst);
                        // Held open, never answered.
                        let _stream = stream;
                        return std::future::pending::<()>().await;
                    }
                    let (status, body) = if path == "/_matrix/client/versions" {
                        (
                            "200 OK",
                            r#"{"versions":["v1.11"],"unstable_features":{"org.matrix.simplified_msc3575":true}}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/login" && method == "GET" {
                        (
                            "200 OK",
                            r#"{"flows":[{"type":"m.login.password"}]}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/login" && method == "POST" {
                        let count = logins.fetch_add(1, Ordering::SeqCst) + 1;
                        let dev = if count > 1 && different_reauth_device {
                            "OTHERDEV"
                        } else {
                            "SOFTDEV1"
                        };
                        let refresh = if used_refresh.load(Ordering::SeqCst) {
                            format!(r#","refresh_token":"ref_{count}","expires_in_ms":60000"#)
                        } else {
                            String::new()
                        };
                        (
                            "200 OK",
                            format!(
                                r#"{{"user_id":"@alice:localhost","device_id":"{dev}","access_token":"tok_{count}"{refresh}}}"#
                            ),
                        )
                    } else if path == "/_matrix/client/v3/refresh"
                        && good_refresh.swap(false, Ordering::SeqCst)
                    {
                        (
                            "200 OK",
                            r#"{"access_token":"tok_1_again","refresh_token":"ref_1_again","expires_in_ms":60000}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/refresh"
                        && used_refresh.load(Ordering::SeqCst)
                    {
                        (
                            "403 Forbidden",
                            r#"{"errcode":"M_FORBIDDEN","error":"refresh token isn't valid anymore"}"#.to_owned(),
                        )
                    } else if path.contains("sync") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        if hold.load(Ordering::SeqCst) {
                            // Read on (the rest of the request may come apart) until
                            // the client closes the connection or it breaks.
                            held.fetch_add(1, Ordering::SeqCst);
                            let mut rest = [0u8; 1024];
                            while matches!(stream.read(&mut rest).await, Ok(n) if n > 0) {}
                            held.fetch_sub(1, Ordering::SeqCst);
                            return;
                        }
                        let from_pos = raw_path.contains("pos=");
                        if !from_pos && pos_failed.load(Ordering::SeqCst) > 0 {
                            fresh.fetch_add(1, Ordering::SeqCst);
                        }
                        let is_tok1 = matches!(auth_tok.as_deref(), Some("tok_1" | "tok_1_again"));
                        if from_pos && failing_pos.load(Ordering::SeqCst) {
                            pos_failed.fetch_add(1, Ordering::SeqCst);
                            (
                                "500 Internal Server Error",
                                r#"{"errcode":"M_UNKNOWN","error":"internal"}"#.to_owned(),
                            )
                        } else if bad.load(Ordering::SeqCst) {
                            // A `pos` that is not a string: the client cannot take it in.
                            ("200 OK", r#"{"pos":5,"lists":{},"rooms":{}}"#.to_owned())
                        } else if is_tok1 && eh.load(Ordering::SeqCst) {
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"hard expired","soft_logout":false}"#.to_owned(),
                            )
                        } else if is_tok1 && es.load(Ordering::SeqCst) {
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"soft expired","soft_logout":true}"#.to_owned(),
                            )
                        } else if include_room {
                            (
                                "200 OK",
                                r#"{"pos":"1","lists":{"all_rooms":{"count":1}},"rooms":{"!room:localhost":{"name":"Test Room","initial":true,"required_state":[{"type":"m.room.create","state_key":"","sender":"@alice:localhost","event_id":"$c1","origin_server_ts":1,"content":{"creator":"@alice:localhost"}},{"type":"m.room.member","state_key":"@alice:localhost","sender":"@alice:localhost","event_id":"$m1","origin_server_ts":2,"content":{"membership":"join"}}],"timeline":[]}}}"#.to_owned(),
                            )
                        } else {
                            ("200 OK", r#"{"pos":"1","lists":{},"rooms":{}}"#.to_owned())
                        }
                    } else if method == "PUT" && path.contains("/send/m.room.message/") {
                        let n = sent.fetch_add(1, Ordering::SeqCst);
                        if expiring_send.swap(false, Ordering::SeqCst) {
                            send_goes.notified().await;
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"expired","soft_logout":true}"#.to_owned(),
                            )
                        } else if failing.load(Ordering::SeqCst) {
                            (
                                "503 Service Unavailable",
                                r#"{"errcode":"M_UNKNOWN","error":"unavailable"}"#.to_owned(),
                            )
                        } else {
                            ("200 OK", format!(r#"{{"event_id":"$sent{n}:localhost"}}"#))
                        }
                    } else if method == "GET" && path.contains("/state/m.room.encryption") {
                        // No room here is encrypted: sending asks before it sends.
                        (
                            "404 Not Found",
                            r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                        )
                    } else if path.starts_with("/_matrix/client/") {
                        ("200 OK", "{}".to_owned())
                    } else {
                        ("404 Not Found", "{}".to_owned())
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        Self {
            base_url,
            expire_soft,
            expire_hard,
            bad_sync,
            stall_sync,
            syncs,
            hold_sync,
            held_syncs,
            messages,
            fail_sends,
            fail_pos,
            fresh_syncs,
            refuse_refresh,
            refresh_once,
            expire_send,
            let_send_go,
            task,
        }
    }
}

async fn store_ed25519_key(paths: &Paths, homeserver: &str, passphrase: &str) -> String {
    let client = matrix_sdk::Client::builder()
        .homeserver_url(homeserver)
        .sqlite_store(paths.store_dir(), Some(passphrase))
        .build()
        .await
        .unwrap();
    let meta = matrix_sdk::SessionMeta {
        user_id: "@alice:localhost".try_into().unwrap(),
        device_id: "SOFTDEV1".into(),
    };
    let session =
        matrix_sdk::AuthSession::Matrix(matrix_sdk::authentication::matrix::MatrixSession {
            meta,
            tokens: matrix_sdk::authentication::SessionTokens {
                access_token: "inspect".into(),
                refresh_token: None,
            },
        });
    client.restore_session(session).await.unwrap();
    client.encryption().ed25519_key().await.unwrap_or_default()
}

/// A failed save of refreshed tokens is said, and tried again on a timer until it
/// works (C3-10); a save that works is said once, and nothing more until the next
/// failure.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_token_save_is_said_and_tried_again_until_it_works() {
    use std::sync::{Arc, Mutex};
    let (news, changes) = tokio::sync::broadcast::channel(4);
    // Taken from the end: fails twice, then works; later fails once, then works.
    use TokensSave::{Failed, Saved};
    let results = Arc::new(Mutex::new(vec![Saved, Failed, Saved, Failed, Failed]));
    let told = Arc::new(Mutex::new(Vec::new()));
    let saver = tokio::spawn(keep_tokens_saved(
        changes,
        {
            let results = results.clone();
            move || std::future::ready(results.lock().unwrap().pop().unwrap_or(Saved))
        },
        {
            let told = told.clone();
            move |saved| told.lock().unwrap().push(saved)
        },
        Duration::from_millis(20),
    ));
    let wait_for = |count: usize| {
        let told = told.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                while told.lock().unwrap().len() < count {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("told in time");
        }
    };
    news.send(SessionChange::TokensRefreshed).unwrap();
    // Failed: said; tried again by itself, failed, tried again, worked: said.
    wait_for(2).await;
    assert_eq!(*told.lock().unwrap(), [false, true]);
    assert_eq!(results.lock().unwrap().len(), 2, "three saves so far");
    // Once saved, it waits for news; the next failure is said again.
    news.send(SessionChange::TokensRefreshed).unwrap();
    wait_for(4).await;
    assert_eq!(*told.lock().unwrap(), [false, true, false, true]);
    drop(news);
    tokio::time::timeout(Duration::from_secs(5), saver)
        .await
        .expect("ends with its news")
        .unwrap();
    assert_eq!(
        format!("{:?}", MatrixEvent::SessionSaved(false)),
        "SessionSaved(false)"
    );
}

/// A token saver behind a write fence that is up, with news of refreshed tokens.
struct FencedSaver {
    news: tokio::sync::broadcast::Sender<SessionChange>,
    fenced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    saves: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    told: std::sync::Arc<std::sync::Mutex<Vec<bool>>>,
    again: tokio::sync::watch::Sender<bool>,
    saver: tokio::task::JoinHandle<()>,
}

impl FencedSaver {
    fn start() -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let (news, changes) = tokio::sync::broadcast::channel(4);
        let fenced = Arc::new(AtomicBool::new(true));
        let saves = Arc::new(AtomicUsize::new(0));
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let again = tokio::sync::watch::Sender::new(true);
        let saver = tokio::spawn(keep_tokens_saved_with_initial(
            changes,
            false,
            Unfenced::of(&again),
            {
                let (fenced, saves) = (fenced.clone(), saves.clone());
                move || {
                    let (fenced, saves) = (fenced.clone(), saves.clone());
                    save_unless_fenced(move || fenced.load(Ordering::SeqCst), async move {
                        saves.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                }
            },
            {
                let told = told.clone();
                move |saved| told.lock().unwrap().push(saved)
            },
            TOKENS_RETRY,
        ));
        news.send(SessionChange::TokensRefreshed).unwrap();
        Self {
            news,
            fenced,
            saves,
            told,
            again,
            saver,
        }
    }

    fn saves(&self) -> usize {
        self.saves.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn fence_down(&self) {
        self.fenced
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// The saver ends with the news.
    async fn end(self) {
        drop(self.news);
        self.saver.await.unwrap();
    }
}

/// Tokens refreshed while the write fence is up are still to be saved: once, at the next
/// try after the fence is down, and at once when a resume asks for it. The user is told
/// of no failure, as nothing failed.
#[tokio::test(start_paused = true)]
async fn a_save_the_fence_put_off_is_made_once_when_the_fence_is_down() {
    for asked in [false, true] {
        let saver = FencedSaver::start();
        // Between two tries, so that none is due at the same time as a check here.
        tokio::time::sleep(TOKENS_RETRY * 5 + TOKENS_RETRY / 2).await;
        assert_eq!(saver.saves(), 0, "fenced: nothing is saved");
        assert!(
            saver.told.lock().unwrap().is_empty(),
            "and no failure is told"
        );

        saver.fence_down();
        if asked {
            saver.again.send_replace(false);
            tokio::time::sleep(Duration::from_millis(1)).await;
        } else {
            tokio::time::sleep(TOKENS_RETRY).await;
        }
        assert_eq!(saver.saves(), 1, "asked: {asked}");
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        assert_eq!(saver.saves(), 1, "saved once, not again");
        assert_eq!(*saver.told.lock().unwrap(), [true]);
        saver.end().await;
    }
}

/// After a long freeze the time to try again is over at the moment the resume asks: one
/// save answers both. (Many times over, as the two would otherwise take turns by chance.)
#[tokio::test(start_paused = true)]
async fn a_resume_at_the_time_of_the_next_try_saves_once() {
    for _ in 0..64 {
        let saver = FencedSaver::start();
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        saver.fence_down();
        saver.again.send_replace(false);
        tokio::time::sleep(TOKENS_RETRY * 5).await;
        assert_eq!(saver.saves(), 1);
        saver.end().await;
    }
}

/// A resume with nothing to make up for saves nothing: another page may have refreshed
/// the tokens while this one was frozen.
#[tokio::test(start_paused = true)]
async fn a_resume_after_which_no_save_is_owed_saves_nothing() {
    let saver = FencedSaver::start();
    saver.fence_down();
    tokio::time::sleep(TOKENS_RETRY * 2).await;
    assert_eq!(saver.saves(), 1, "the refreshed tokens");
    saver.again.send_replace(false);
    tokio::time::sleep(TOKENS_RETRY * 5).await;
    assert_eq!(saver.saves(), 1, "nothing was put off");
    // The next news is saved as ever.
    saver.news.send(SessionChange::TokensRefreshed).unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(saver.saves(), 2);
    saver.end().await;
}

/// The fence comes up while a save waits for its turn, and the save is refused for it:
/// put off, not failed. A save refused without a fence did fail.
#[tokio::test]
async fn a_save_refused_because_the_fence_came_up_is_not_a_failed_one() {
    use std::sync::atomic::{AtomicBool, Ordering};

    for (comes_up, outcome) in [(true, TokensSave::Fenced), (false, TokensSave::Failed)] {
        let fenced = AtomicBool::new(false);
        let save = async {
            fenced.store(comes_up, Ordering::SeqCst);
            Err(anyhow!("refused"))
        };
        assert_eq!(
            save_unless_fenced(|| fenced.load(Ordering::SeqCst), save).await,
            outcome
        );
    }
}

/// A start that could not open the saved session tidies nothing away and waits:
/// "Try again" restores again, from the start; a login is refused only when a newer
/// matrix-rat wrote the session.
#[tokio::test(flavor = "multi_thread")]
async fn try_again_after_a_blocked_start_restores_again() {
    let root = std::env::temp_dir().join(format!("matrix-rat-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "retrytest".into(),
    };
    paths.create_dirs().unwrap();
    std::fs::write(paths.session_file(), b"not a session").unwrap();
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"keys").unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            first,
            MatrixEvent::Blocked {
                hold: Hold::Unusable,
                ..
            }
        ),
        "{first:?}"
    );
    // Nothing was tidied away.
    assert_eq!(
        std::fs::read(paths.session_file()).unwrap(),
        b"not a session"
    );
    assert_eq!(
        std::fs::read(paths.store_dir().join("db")).unwrap(),
        b"keys"
    );
    assert!(events.try_recv().is_err());

    // Mended meanwhile (here: the damaged file moved away by hand): Try again.
    std::fs::remove_file(paths.session_file()).unwrap();
    handle.send(MatrixCmd::RetryRestore);
    let again = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(again, MatrixEvent::NeedLogin { .. }), "{again:?}");
    // On a login screen that is not after a blocked start, it is nothing.
    handle.send(MatrixCmd::RetryRestore);
    handle.send(MatrixCmd::Shutdown);
    while let Some(event) = events.recv().await {
        assert!(
            !matches!(
                event,
                MatrixEvent::NeedLogin { .. } | MatrixEvent::Blocked { .. }
            ),
            "{event:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A start blocked by a newer matrix-rat's profile takes no login of any kind (it
/// would set that profile aside): each says why, and nothing of the profile changes;
/// "Try again" still restores again.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_of_a_newer_matrix_rat_takes_no_login() {
    let root = std::env::temp_dir().join(format!("matrix-rat-newer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "newertest".into(),
    };
    paths.create_dirs().unwrap();
    let newer = r#"{"format":99,"since":"9.1.0"}"#;
    std::fs::write(paths.data_dir.join("format"), newer).unwrap();
    std::fs::write(paths.session_file(), b"a newer session").unwrap();
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"keys").unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            first,
            MatrixEvent::Blocked {
                hold: Hold::Newer,
                ..
            }
        ),
        "{first:?}"
    );
    for login in [
        MatrixCmd::LoginPassword {
            homeserver: "http://127.0.0.1:9".to_owned(),
            username: "alice".to_owned(),
            password: Secret::new("alicepass".to_owned()),
        },
        MatrixCmd::LoginBrowser {
            homeserver: "http://127.0.0.1:9".to_owned(),
        },
        MatrixCmd::LoginQr {
            request: 1,
            homeserver: "http://127.0.0.1:9".to_owned(),
        },
    ] {
        handle.send(login);
        let answer = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        let MatrixEvent::LoginFailed(why) = answer else {
            panic!("a login was taken: {answer:?}");
        };
        assert_eq!(why, NEWER_NO_LOGIN);
        assert!(events.try_recv().is_err());
    }
    // Nothing of the profile changed.
    assert_eq!(
        std::fs::read_to_string(paths.data_dir.join("format")).unwrap(),
        newer
    );
    assert_eq!(
        std::fs::read(paths.session_file()).unwrap(),
        b"a newer session"
    );
    assert_eq!(
        std::fs::read(paths.store_dir().join("db")).unwrap(),
        b"keys"
    );
    let entries = std::fs::read_dir(&paths.data_dir).unwrap().count();
    handle.send(MatrixCmd::RetryRestore);
    let again = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            again,
            MatrixEvent::Blocked {
                hold: Hold::Newer,
                ..
            }
        ),
        "{again:?}"
    );
    assert_eq!(std::fs::read_dir(&paths.data_dir).unwrap().count(), entries);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// The sync keeps failing in the app (on an iPhone, 2026-12-03, the event cache held what
/// its store never got; here the server sends what the app cannot read). The SDK's
/// offline mode started the sync again at once each time, about once a second, and the
/// bar blinked. Now: a few
/// starts with pauses that grow, offline said once after the grace and nothing else
/// meanwhile, what failed told (and a reload offered from the third failure), and once
/// the server answers well again, synced after the sync has held.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_keeps_failing_slows_down_and_says_offline_once() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-flap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "flaptest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial sync");
    // What the start still had on its way (a second `Synced`: the first state is told
    // once by itself and once by its subscriber).
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            events.recv().await.expect("worker stopped");
        }
    })
    .await;

    // Failing for 9 s: failures at about 0, 0, 1, 3 and 7 s.
    server.bad_sync.store(true, Ordering::SeqCst);
    let before = server.syncs.load(Ordering::SeqCst);
    let began = crate::time::Instant::now();
    let mut statuses = Vec::new();
    let mut troubles = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(9), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(status) => statuses.push((began.elapsed(), status)),
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await;
    let requests = server.syncs.load(Ordering::SeqCst) - before;
    // Two syncs per start (the room list's and the encryption's), five starts or so;
    // the SDK's own mode: one start per answer, hundreds in 9 s against this server.
    assert!(
        (3..=24).contains(&requests),
        "{requests} sync requests in 9 s"
    );
    assert_eq!(
        statuses
            .iter()
            .map(|(_, status)| status)
            .collect::<Vec<_>>(),
        [&SyncStatus::Offline],
        "{statuses:?}"
    );
    let offline_after = statuses[0].0;
    assert!(
        offline_after >= sync_retry::GRACE && offline_after < Duration::from_secs(5),
        "offline after {offline_after:?}"
    );
    assert!((4..=7).contains(&troubles.len()), "{troubles:?}");
    for (n, trouble) in troubles.iter().enumerate() {
        assert_eq!(trouble.why, "unreadable answer");
        assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
        assert_eq!(
            trouble.reload,
            trouble.in_a_row >= sync_retry::RELOAD_AFTER,
            "{trouble:?}"
        );
    }

    // The server is well again, and the app comes back to the page: the start comes
    // at once, and the bar says synced once the sync has held.
    server.bad_sync.store(false, Ordering::SeqCst);
    handle.send(MatrixCmd::NudgeSync);
    let back = crate::time::Instant::now();
    let mut reload_withdrawn = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::Sync(other) => panic!("{other:?} before synced"),
                MatrixEvent::SyncTrouble(trouble) => {
                    assert!(!trouble.reload, "{trouble:?}");
                    reload_withdrawn = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the sync to hold again");
    assert!(back.elapsed() >= sync_retry::SETTLE, "{:?}", back.elapsed());
    // The withdrawal comes right after `Synced`.
    if !reload_withdrawn {
        let trouble = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let MatrixEvent::SyncTrouble(trouble) =
                    events.recv().await.expect("worker stopped")
                {
                    return trouble;
                }
            }
        })
        .await
        .expect("the reload offer is withdrawn");
        assert!(!trouble.reload);
    }

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// After a session failed, the worker waits a moment before it tries again: a message
/// or files handed over meanwhile have no session to go in either, and are answered
/// at once as not sent, so that they go back to their conversation. A shutdown ends
/// the wait. Before, they were dropped there without a word.
#[tokio::test]
async fn a_message_while_a_failed_session_waits_to_be_tried_again_is_answered_as_not_sent() {
    let (commands, mut receiver) = unbounded_channel();
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let mut options = WorkerOptions::agent(SecretStoreMode::File);
    let history = options.search_history;
    commands
        .send(MatrixCmd::Send {
            send: 5,
            room_id: "!room:localhost".into(),
            message: crate::format::parse("hello"),
            reply_to: None,
        })
        .unwrap();
    commands
        .send(MatrixCmd::SearchHistory { enabled: !history })
        .unwrap();
    let pause = Duration::from_millis(100);
    assert!(matches!(
        wait_session_error_retry(&mut receiver, &mut options.search_history, &events, pause).await,
        ErrorRetryAction::Retry
    ));
    match answers.try_recv() {
        Ok(MatrixEvent::TextNotSent { send, reason }) => {
            assert_eq!((send, reason.as_str()), (5, RESTARTING));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(options.search_history, !history);

    commands.send(MatrixCmd::Shutdown).unwrap();
    let pause = Duration::from_secs(600);
    assert!(matches!(
        wait_session_error_retry(&mut receiver, &mut options.search_history, &events, pause).await,
        ErrorRetryAction::Shutdown
    ));
}

/// What the app notes of big uploads is let go without a word while a session
/// restarts: the page says it again in full when it resumes
/// (`App::renote_big_uploads`), and a start begins with no notes.
#[test]
fn notes_of_big_uploads_while_a_session_restarts_are_left_to_the_next_resume_or_start() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    for command in [
        BigUploadCmd::Waiting {
            room_id: "!room:localhost".into(),
            files: vec![WaitingFile {
                upload: 5,
                name: "film.mp4".into(),
                size: 9,
            }],
        },
        BigUploadCmd::Forget { uploads: vec![5] },
        BigUploadCmd::Told,
        BigUploadCmd::Keep { uploads: vec![5] },
    ] {
        refuse_command_during_restart(MatrixCmd::BigUpload(command), &events);
    }
    assert!(answers.try_recv().is_err());
}

/// It is not shown as ended before the server says so, and the app has said that it ends it.
#[test]
fn the_end_of_a_poll_is_refused_with_a_word_while_a_session_restarts() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let command = MatrixCmd::EndPoll {
        room_id: "!room:localhost".into(),
        poll_event_id: "$poll".into(),
        number: None,
    };
    refuse_command_during_restart(command, &events);
    match answers.try_recv() {
        Ok(MatrixEvent::ActionFailed(why)) => {
            assert_eq!(why, "Could not end poll: the connection restarts");
        }
        other => panic!("{other:?}"),
    }
}

/// Whatever is refused while a session starts again gives the same reason, so the
/// toasts read alike.
#[test]
fn commands_refused_while_a_session_restarts_give_one_reason() {
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    refuse_command_during_restart(
        MatrixCmd::Send {
            send: 1,
            room_id: "!room:localhost".into(),
            message: crate::format::parse("hello"),
            reply_to: None,
        },
        &events,
    );
    refuse_command_during_restart(
        MatrixCmd::SendFiles {
            metadata: Metadata::Keep,
            send: 2,
            room_id: "!room:localhost".into(),
            files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        },
        &events,
    );
    refuse_command_during_restart(
        MatrixCmd::Collect(CollectCmd::Archive {
            request: 3,
            room_id: "!room:localhost".into(),
            span: crate::collect::Span::Days(7),
            to: crate::files::SaveTo::Dir("/nowhere".into()),
            room_name: "Plans".into(),
            file_name: "Plans.md".into(),
        }),
        &events,
    );
    let mut reasons = Vec::new();
    while let Ok(answer) = answers.try_recv() {
        reasons.push(match answer {
            MatrixEvent::TextNotSent { reason, .. } | MatrixEvent::FilesNotSent { reason, .. } => {
                reason
            }
            MatrixEvent::Collect(CollectEvent::Archived {
                result: Err(reason),
                ..
            }) => reason,
            other => panic!("{other:?}"),
        });
    }
    assert_eq!(reasons, [RESTARTING; 3]);
}

/// A message or files handed over while there is no session (here: before the login,
/// and while one is under way) are answered at once as not sent, so that they go
/// back to their conversation; a big upload fails, to be tried again. Before, they
/// were dropped without a word: the text was gone, and the app waited for an answer
/// for good (a reload held, the files kept on disk).
#[tokio::test(flavor = "multi_thread")]
async fn a_message_with_no_session_to_go_in_is_answered_as_not_sent() {
    use crate::files::PickedFile;

    let root = std::env::temp_dir().join(format!("matrix-rat-nosession-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "nosessiontest".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    let send = |send: u64| MatrixCmd::Send {
        send,
        room_id: "!room:localhost".into(),
        message: crate::format::parse("hello"),
        reply_to: None,
    };
    let files = |send: u64| MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send,
        room_id: "!room:localhost".into(),
        files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    };
    let change = |send: u64| MatrixCmd::Edit {
        send,
        room_id: "!room:localhost".into(),
        item: ItemRef::Event("$ours:localhost".into()),
        message: crate::format::parse("better"),
    };
    let in_thread = |command: MatrixCmd| MatrixCmd::InThread {
        root: "$root:localhost".into(),
        command: Box::new(command),
    };
    // What came back, in order: texts and files by number, big uploads by theirs.
    async fn answers(events: &mut crate::matrix::MatrixEventRx, count: usize) -> Vec<String> {
        let mut answered = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while answered.len() < count {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::TextNotSent { send, reason }
                    | MatrixEvent::FilesNotSent { send, reason } => {
                        assert_eq!(reason, "Could not send: not connected");
                        answered.push(format!("not sent {send}"));
                    }
                    MatrixEvent::EditNotSent { send, .. } => {
                        answered.push(format!("not changed {send}"));
                    }
                    MatrixEvent::BigUpload(update) => {
                        assert_eq!(
                            update.state,
                            BigUploadState::Failed("Could not send: not connected".into())
                        );
                        answered.push(format!("upload {} failed", update.upload));
                    }
                    MatrixEvent::TextQueued(send) => panic!("{send} was queued"),
                    MatrixEvent::FilesSent(send) => panic!("{send} was sent"),
                    _ => {}
                }
            }
        })
        .await
        .expect("all are answered");
        answered
    }

    // Before a login.
    handle.send(send(5));
    handle.send(in_thread(send(6)));
    handle.send(files(7));
    handle.send(in_thread(files(8)));
    handle.send(change(11));
    handle.send(in_thread(change(12)));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 1,
        attempt: 2,
        room_id: "!room:localhost".into(),
        file: PickedFile::from_bytes("film.mp4", "video/mp4", vec![7; 10]),
        caption: None,
        reply_to: None,
    }));
    assert_eq!(
        answers(&mut events, 7).await,
        [
            "not sent 5",
            "not sent 6",
            "not sent 7",
            "not sent 8",
            "not changed 11",
            "not changed 12",
            "upload 1 failed"
        ]
    );

    // While a login is under way (to a server that never answers).
    let server = spaces::fake::Server::answering(
        serde_json::json!({}),
        Box::new(|_| Some(spaces::fake::Reply::Never)),
    )
    .await;
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".to_owned(),
        password: "alicepass".to_owned().into(),
    });
    // Until the server has been asked, the login may not be under way yet.
    tokio::time::timeout(Duration::from_secs(10), async {
        while server.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the login asks the server");
    handle.send(send(9));
    handle.send(files(10));
    assert_eq!(answers(&mut events, 2).await, ["not sent 9", "not sent 10"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// A message the send queue kept from an earlier run (the app was closed, or
/// ended, before it went) goes out at the next start, also when its room is never
/// opened. Before, it waited until the room's timeline was built, which only
/// opening the room does.
#[test]
fn a_message_kept_from_an_earlier_run_goes_out_at_the_next_start() {
    // With a room in its store, the worker of a test build went deeper than the 2 MiB
    // a thread of tokio's has by default (it overflowed in the 20 s the test waits
    // without the fix, which aborts every test of the run): its threads get more.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(16 << 20)
        .enable_all()
        .build()
        .unwrap();
    let test = runtime.spawn(message_kept_from_an_earlier_run_goes_out());
    if let Err(err) = runtime.block_on(test) {
        std::panic::resume_unwind(err.into_panic());
    }
}

async fn message_kept_from_an_earlier_run_goes_out() {
    use std::sync::atomic::Ordering;
    const ROOM: &str = "!waited:localhost";

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-waited-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "waitedtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the first sync");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    // The earlier run: a room it was in, and a message for it that the queue held
    // when the app ended (here the queue is off, so it never goes).
    let passphrase: String = {
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        v["passphrase"].as_str().unwrap().to_owned()
    };
    {
        let rooms = spaces::fake::Server::start(
            serde_json::json!({ "join": { ROOM: spaces::fake::joined(false, vec![]) } }),
        )
        .await;
        let client = matrix_sdk::Client::builder()
            .homeserver_url(&rooms.url)
            .sqlite_store(paths.store_dir(), Some(&passphrase))
            .build()
            .await
            .unwrap();
        let session =
            matrix_sdk::AuthSession::Matrix(matrix_sdk::authentication::matrix::MatrixSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: "@alice:localhost".try_into().unwrap(),
                    device_id: "SOFTDEV1".into(),
                },
                tokens: matrix_sdk::authentication::SessionTokens {
                    access_token: "tok_1".into(),
                    refresh_token: None,
                },
            });
        client.restore_session(session).await.unwrap();
        client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
        client.send_queue().set_enabled(false).await;
        let room_id = <&matrix_sdk::ruma::RoomId>::try_from(ROOM).unwrap();
        let room = client.get_room(room_id).expect("the room is known");
        room.send_queue()
            .send(
                matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(
                    "kept",
                )
                .into(),
            )
            .await
            .unwrap();
        assert_eq!(server.messages.load(Ordering::SeqCst), 0);
    }

    // The next start sends it, with nothing opened.
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    let sent = tokio::time::timeout(Duration::from_secs(20), async {
        while server.messages.load(Ordering::SeqCst) == 0 {
            tokio::select! {
                Some(event) = events.recv() => {
                    if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = event {
                        panic!("{e}");
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        sent.is_ok(),
        "the message kept from the earlier run was not sent"
    );
}

/// A sync whose requests get no answer (a hung server, a black-holed network) is
/// noticed: the app is told it timed out, the sync starts again at once (each time
/// the watchdog's wait is over), and the bar says offline after the grace. Before, it said
/// "Synced" all along: for good in the browser, natively for about three minutes. Once
/// the server answers again, synced.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_sync_is_noticed_and_started_again() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-stall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "stalltest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_stall: Duration::from_secs(2),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial sync");
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            events.recv().await.expect("worker stopped");
        }
    })
    .await;

    server.stall_sync.store(true, Ordering::SeqCst);
    let trouble = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::SyncTrouble(trouble) => return trouble,
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("a sync that gets no answer is noticed");
    assert_eq!(trouble.why, "timed out");
    assert_eq!(trouble.in_a_row, 1);
    assert!(!trouble.reload, "a stall is not the app's own: {trouble:?}");
    // Started again: new requests come (and hang too).
    let asked = server.syncs.load(Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.syncs.load(Ordering::SeqCst) <= asked {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the stalled sync is started again");
    // Still nothing: offline, said once, and more failures told.
    let mut troubles = vec![trouble];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Offline) => return,
                MatrixEvent::Sync(other) => panic!("{other:?} while it stalls"),
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                _ => {}
            }
        }
    })
    .await
    .expect("offline after the grace");

    // The server answers again: synced once the sync has held.
    server.stall_sync.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                MatrixEvent::SyncTrouble(trouble) => troubles.push(trouble),
                _ => {}
            }
        }
    })
    .await
    .expect("synced again once the server answers");
    for (n, trouble) in troubles.iter().enumerate() {
        assert_eq!(trouble.why, "timed out", "{trouble:?}");
        assert_eq!(trouble.in_a_row, u32::try_from(n + 1).unwrap());
        assert!(!trouble.reload, "{trouble:?}");
    }

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A big profile takes a while from the start of the sync until the worker listens to it,
/// and a server nearby answers before that: that answer counts, as the next one may be a
/// long poll away.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_comes_while_the_worker_starts_is_heard() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-early-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "earlytest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(2),
        start_takes: Duration::from_secs(2),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let said = tokio::time::timeout(Duration::from_secs(20), async {
        // The sync has had its first answers by the fourth request; from then on there are
        // none.
        while server.syncs.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        server.stall_sync.store(true, Ordering::SeqCst);
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Connecting) => {}
                MatrixEvent::Sync(status) => return status,
                _ => {}
            }
        }
    });
    assert_eq!(said.await.expect("no word of the sync"), SyncStatus::Synced);

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// "Synced" stands for answers of the server, not for a sync that was started: a server
/// that takes the requests and never answers is connecting, then without an answer, and
/// synced only once it does answer. A browser that loses its network is offline at once,
/// not when a request on its way fails, and back as soon as the server answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_answers_the_sync_is_not_called_synced() {
    use std::sync::atomic::Ordering;

    /// The next `count` words of the bar.
    async fn says(events: &mut MatrixEventRx, count: usize) -> Vec<SyncStatus> {
        let mut said = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            while said.len() < count {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(status) if said.last() != Some(&status) => {
                        said.push(status);
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the bar said {said:?}, and nothing more"));
        said
    }

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-silence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "silencetest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions {
        sync_patience: Duration::from_secs(2),
        sync_stall: Duration::from_secs(5),
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    server.stall_sync.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    assert_eq!(
        says(&mut events, 2).await,
        [SyncStatus::Connecting, SyncStatus::NoAnswer]
    );
    // What waits hangs for good; the watchdog's start is the first that is answered (it
    // may be offline for a moment, on a machine that takes long over the start).
    server.stall_sync.store(false, Ordering::SeqCst);
    let mut said = says(&mut events, 1).await;
    if said == [SyncStatus::Offline] {
        said = says(&mut events, 1).await;
    }
    assert_eq!(said, [SyncStatus::Synced]);

    handle.send(MatrixCmd::NetworkGone);
    assert_eq!(says(&mut events, 1).await, [SyncStatus::Offline]);
    handle.send(MatrixCmd::NudgeSync);
    assert_eq!(says(&mut events, 1).await, [SyncStatus::Synced]);

    handle.send(MatrixCmd::Shutdown);
    let _ = std::fs::remove_dir_all(&root);
}

/// A server that fails on the session's position for good (its own error, 500, start
/// after start: Continuwuity did so on 2026-12-17) gets fresh sync sessions, which it
/// answers, and the sync comes back. Asked from that position again and again, as the
/// SDK does by itself, it never came back, nor did what changed meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_the_server_fails_on_for_good_starts_anew_and_comes_back() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-sync-anew-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "syncanew".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("the first sync");
    // Both sync sessions run from a position by now (the mock answers at once).
    tokio::time::sleep(Duration::from_secs(1)).await;

    server.fail_pos.store(true, Ordering::SeqCst);
    let mut failed = 0_u32;
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.fresh_syncs.load(Ordering::SeqCst) == 0 {
            tokio::select! {
                event = events.recv() => {
                    if let MatrixEvent::SyncTrouble(_) = event.expect("worker stopped") {
                        failed += 1;
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("the sessions never started anew ({failed} failures told meanwhile)")
    });
    assert!(
        failed >= 2,
        "the sessions start anew only after failures: {failed}"
    );
    server.fail_pos.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let MatrixEvent::Sync(SyncStatus::Synced) =
                events.recv().await.expect("worker stopped")
            {
                return;
            }
        }
    })
    .await
    .expect("synced again");

    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.is_some() {}
    })
    .await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A room's send queue that a passing failure stopped is started again by the retry
/// only while the session may write: while the tab is frozen (the sync paused) the
/// restart waits, and the message goes out once the tab is back. Started at once, it
/// sent while the page was frozen (a room's queue runs on its own flag).
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_send_queue_is_not_started_again_while_the_sync_is_paused() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    server.fail_sends.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-send-paused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "sendpaused".into(),
    };
    paths.create_dirs().unwrap();
    // Long enough that the sync is paused well before it is over.
    const PAUSES: [Duration; 1] = [Duration::from_secs(1)];
    let options = WorkerOptions {
        send_retry_pauses: &PAUSES,
        // A paused sync brings no room list: a restart would wait that long for it.
        list_patience: Duration::ZERO,
        ..WorkerOptions::agent(SecretStoreMode::File)
    };
    let (handle, mut events) = spawn_with(paths.clone(), options);
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == "!room:localhost") => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");
    // A message is sent from an open room, as in the app.
    handle.send(MatrixCmd::OpenRoom {
        room_id: "!room:localhost".to_owned(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let MatrixEvent::Timeline { generation: 1, .. } =
                events.recv().await.expect("worker stopped")
            {
                return;
            }
        }
    })
    .await
    .expect("the room's timeline");
    // The worker's events are not looked at from here on; they must not fill up.
    let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });

    handle.send(MatrixCmd::Send {
        room_id: "!room:localhost".to_owned(),
        message: Outgoing::Text {
            plain: "through the trouble".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 1,
    });
    // The send queue's own tries fail, and it stops the room's queue; the syncs go on
    // answering, so the retry's first pause starts.
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.messages.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the send queue's own tries");
    tokio::time::sleep(Duration::from_millis(100)).await;
    handle.send(MatrixCmd::PauseSync);
    server.fail_sends.store(false, Ordering::SeqCst);
    let tried = server.messages.load(Ordering::SeqCst);
    // Past the retry's first pause (1 s), by as much again.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        server.messages.load(Ordering::SeqCst),
        tried,
        "a paused session sends nothing"
    );

    handle.send(MatrixCmd::ResumeSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        while server.messages.load(Ordering::SeqCst) == tried {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the message goes out once the tab is back");

    handle.send(MatrixCmd::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(10), drain).await;
    let _ = std::fs::remove_dir_all(&root);
}

/// The server turns the refresh token down as used before (403 `M_FORBIDDEN`, as
/// Synapse and Tuwunel say it; seen with a profile put back from an older copy,
/// GitHub issue 8): the login form comes, for this device and with its store kept,
/// and a login goes on with both. It stayed "offline" for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_token_used_before_asks_to_log_in_again_on_this_device() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    server.refuse_refresh.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-used-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "usedrefresh".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let synced = async |events: &mut crate::matrix::MatrixEventRx| {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("no sync");
    };
    synced(&mut events).await;

    // The access token runs out; the refresh after it is refused.
    server.expire_soft.store(true, Ordering::SeqCst);
    let target = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { target, .. } => return target,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("the device must be kept: {reason:?}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("no login was asked for");
    assert_eq!(target.device_id, "SOFTDEV1");
    assert!(paths.store_dir().exists());

    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    synced(&mut events).await;
    assert!(!paths.data_dir.join("store.previous.1").exists());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// The server gives new tokens and takes them back at once, while the disk is slow to
/// take them: the session's end waits for that write. It came after the mark of the
/// soft logout and wrote over it, so that the next start took the session for a
/// running one.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_still_being_written_do_not_undo_the_mark_of_a_soft_logout() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    server.refuse_refresh.store(true, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("matrix-rat-late-tokens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "latetokens".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("no sync");

    let slow = session::slow_disk::hold(&paths.session_file());
    server.refresh_once.store(true, Ordering::SeqCst);
    server.expire_soft.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), slow.begun)
        .await
        .expect("the new tokens are saved")
        .unwrap();
    let mut asked = Box::pin(async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { .. } => return,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("the device must be kept: {reason:?}")
                }
                _ => {}
            }
        }
    });
    // It does not come before the write is through; if it does, that writes last.
    let early = tokio::time::timeout(Duration::from_secs(2), &mut asked).await;
    slow.release.send(()).unwrap();
    let _ = slow.done.await;
    if early.is_err() {
        tokio::time::timeout(Duration::from_secs(15), &mut asked)
            .await
            .expect("no login was asked for");
    }
    drop(asked);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(saved["soft_logout"], true, "the mark is gone");
    assert!(!saved.to_string().contains("tok_1"), "old tokens are kept");

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

/// The end of a session waits for a write that is under way, and none begins after.
#[tokio::test]
async fn no_write_of_tokens_outlasts_its_session() {
    let writes = TokenWrites::default();
    let turn = writes.turn().await.unwrap();
    let mut end = Box::pin(writes.end());
    let waits = tokio::time::timeout(Duration::from_millis(50), &mut end).await;
    assert!(waits.is_err());
    drop(turn);
    end.await;
    assert!(writes.turn().await.is_none());
}

/// The app has to tell the two apart: after a login the first lists of rooms are parts
/// of the whole, and at a start with a saved session the first one is whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_told_before_its_session_and_a_saved_session_comes_without_one() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-new-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "newlogin".into(),
    };
    paths.create_dirs().unwrap();
    // What came until the session was synced, as far as it says how that began.
    let begun = async |events: &mut crate::matrix::MatrixEventRx| {
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::NewLogin => seen.push("login"),
                    MatrixEvent::LoggedIn { .. } => seen.push("session"),
                    MatrixEvent::Sync(SyncStatus::Synced) => return,
                    _ => {}
                }
            }
        })
        .await
        .expect("no sync");
        seen
    };

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    assert_eq!(begun(&mut events).await, ["login", "session"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert_eq!(begun(&mut events).await, ["session"]);

    // A login again to the same session is one, too.
    server.expire_soft.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        while !matches!(
            events.recv().await.expect("worker stopped"),
            MatrixEvent::NeedReauth { .. }
        ) {}
    })
    .await
    .expect("no login was asked for");
    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    assert_eq!(begun(&mut events).await, ["login", "session"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_soft_logout_keeps_device_and_hard_logout_forgets() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-soft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "softtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });

    // Wait until first sync completes cleanly.
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial sync");

    let pass_before: String = {
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
        v["passphrase"].as_str().unwrap().to_owned()
    };

    // Trigger soft_logout = true from the server.
    server
        .expire_soft
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let reauth_target = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedReauth { target, .. } => return target,
                MatrixEvent::NeedLogin { reason } => {
                    panic!("soft logout must not drop to NeedLogin: {reason:?}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for NeedReauth");

    assert_eq!(reauth_target.user_id, "@alice:localhost");
    assert_eq!(reauth_target.device_id, "SOFTDEV1");
    assert!(paths.store_dir().exists());
    assert!(!paths.data_dir.join("store.previous.1").exists());

    // Shutdown before inspecting the encrypted store directly so SQLite locks close,
    // then start a fresh worker to also verify soft_logout survives restart.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    let key_before = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
    assert!(!key_before.is_empty());

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    match tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap()
    {
        MatrixEvent::NeedReauth { target, .. } => {
            assert_eq!(target.device_id, "SOFTDEV1");
        }
        other => panic!("expected NeedReauth on restart, got {other:?}"),
    }

    handle.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::ActionFailed(e) => panic!("unexpected ActionFailed: {e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for re-auth sync");
    assert!(!paths.data_dir.join("store.previous.1").exists());

    // Shutdown and verify the encrypted Olm identity key survived intact.
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let key_after = store_ed25519_key(&paths, &server.base_url, &pass_before).await;
    assert_eq!(key_before, key_after);

    // Hard logout (`soft_logout: false`): restore old expired tok_1 behavior? Simply run a new
    // worker with expire_hard on tok_1 -> verify NeedLogin & deleted session.json.
    let _ = std::fs::remove_dir_all(&root);
}

/// A logout closes the session's stores before it deletes them (`end_session`):
/// once it is done no file of the store is open here, not even a deleted one that
/// could still be written to or made again by its name, and the store is gone.
#[tokio::test(flavor = "multi_thread")]
async fn worker_logout_closes_the_stores_before_it_deletes_them() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-logout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "logouttest".into(),
    };
    paths.create_dirs().unwrap();
    // As the system names it, also once it is deleted.
    let store = std::fs::canonicalize(&paths.data_dir)
        .unwrap()
        .join("store");
    if session::store_open_below(store.clone()).await.is_none() {
        eprintln!("skipped: without /proc what is open cannot be told");
        return;
    }

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the first sync");
    assert_eq!(session::store_open_below(store.clone()).await, Some(true));

    handle.send(MatrixCmd::Logout);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoggedOut => return,
                MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for the logout");
    assert_eq!(session::store_open_below(store.clone()).await, Some(false));
    assert!(!paths.store_dir().exists());

    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_hard_logout_ends_the_session_and_device_mismatch_sets_the_store_aside() {
    // Part 1: hard logout (soft_logout = false) marks session.json ended and emits NeedLogin.
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-hard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "hardtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Sync(SyncStatus::Synced))
            ) {
                return;
            }
        }
    })
    .await
    .unwrap();
    assert!(paths.session_file().exists());

    server
        .expire_hard
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::NeedLogin { reason } => {
                    assert!(reason.unwrap_or_default().contains("expired"));
                    return;
                }
                MatrixEvent::NeedReauth { .. } => {
                    panic!("hard logout must not emit NeedReauth");
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    // The session file stays, marked ended, with the passphrase of the store it
    // opens: the next login sets both aside together.
    let ended: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(ended["auth"]["kind"], "ended");
    assert!(ended["passphrase"].as_str().is_some_and(|p| !p.is_empty()));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);

    // Part 2: soft logout where server returns a DIFFERENT device_id on re-auth sets old store aside.
    let server2 = MockMatrixServer::start(true).await;
    let root2 = std::env::temp_dir().join(format!("matrix-rat-mismatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root2);
    let paths2 = Paths {
        config_dir: root2.join("config"),
        data_dir: root2.join("data"),
        log_dir: root2.join("log"),
        runtime_dir: root2.join("run"),
        profile: "mismatchtest".into(),
    };
    paths2.create_dirs().unwrap();

    let (handle2, mut events2) =
        spawn_with(paths2.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle2.send(MatrixCmd::LoginPassword {
        homeserver: server2.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(
                events2.recv().await,
                Some(MatrixEvent::Sync(SyncStatus::Synced))
            ) {
                return;
            }
        }
    })
    .await
    .unwrap();

    server2
        .expire_soft
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if matches!(events2.recv().await, Some(MatrixEvent::NeedReauth { .. })) {
                return;
            }
        }
    })
    .await
    .unwrap();

    handle2.send(MatrixCmd::ReauthPassword {
        password: String::from("pw").into(),
    });
    let mut saw_notice = false;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events2.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(msg) if msg.contains("new device ID") => {
                    saw_notice = true;
                }
                MatrixEvent::Sync(SyncStatus::Synced) if saw_notice => return,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(paths2.data_dir.join("store.previous.1/store").exists());
    assert!(
        paths2
            .data_dir
            .join("store.previous.1/session.json")
            .exists()
    );
    handle2.send(MatrixCmd::Shutdown);
    while events2.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root2);
}

/// Verifies against a real local homeserver (`scripts/dev-homeserver.sh` / continuwuity)
/// that re-authenticating with the saved `device_id` keeps both the device ID and the
/// encrypted SQLite Olm store's identity key intact. (Note: continuwuity itself does not emit
/// `soft_logout: true` on `/logout`, so soft logout detection is covered by `worker_soft_logout_*`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn soft_logout_reauth_preserves_device_id_and_crypto_keys() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let reg_token = std::env::var("MATRIX_RAT_REG_TOKEN").unwrap_or_else(|_| "devtoken".to_owned());
    let root = std::env::temp_dir().join(format!("matrix-rat-e2e-soft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "e2e-soft".into(),
    };
    paths.create_dirs().unwrap();

    // Register a disposable user for this test.
    let username = format!("sess_{}", std::process::id());
    let password = "e2e_session_pass".to_owned();
    {
        use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

        let reg_client = matrix_sdk::Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        let mut request = RegisterRequest::new();
        request.username = Some(username.clone());
        request.password = Some(password.clone());
        request.inhibit_login = true;
        match reg_client.matrix_auth().register(request.clone()).await {
            Ok(_) => {}
            Err(err) => {
                let session = err
                    .as_uiaa_response()
                    .expect("registration UIAA response")
                    .session
                    .clone();
                let mut auth = RegistrationToken::new(reg_token);
                auth.session = session;
                request.auth = Some(AuthData::RegistrationToken(auth));
                reg_client.matrix_auth().register(request).await.unwrap();
            }
        }
    }

    let active = session::login_password(
        &paths,
        &homeserver,
        &username,
        &password,
        &WorkerOptions::agent(SecretStoreMode::File),
    )
    .await
    .unwrap();
    let orig_device = active.target.device_id.clone();
    let orig_key = active.client.encryption().ed25519_key().await.unwrap();
    assert!(active.target.user_id.starts_with(&format!("@{username}:")));

    // Server invalidates the old access token via /logout and we record soft-logout state.
    active.client.logout().await.unwrap();
    session::mark_soft_logout(&paths, &active).await.unwrap();
    session::close(&paths, active).await;

    let session::RestoreOutcome::NeedReauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        ..
    } = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await
    else {
        panic!("expected NeedReauth");
    };
    assert_eq!(target.device_id, orig_device);

    let reauth = session::reauth_password(
        &paths,
        &target,
        &password,
        &passphrase,
        in_keyring,
        keyring_profile.as_deref(),
        &WorkerOptions::agent(SecretStoreMode::File),
    )
    .await
    .unwrap();
    assert!(reauth.kept_device);
    assert_eq!(reauth.session.target.device_id, orig_device);
    assert!(!paths.data_dir.join("store.previous.1").exists());
    let reauth_key = reauth
        .session
        .client
        .encryption()
        .ed25519_key()
        .await
        .unwrap();
    assert_eq!(orig_key, reauth_key);

    // As the worker logs out: the stores are closed before they are deleted, and
    // nothing is made again in their place.
    reauth.session.client.logout().await.unwrap();
    session::close(&paths, reauth.session).await;
    session::clear(&paths, Some(&target)).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// What this crate logs on this thread while it lives.
fn thread_log() -> crate::logging::ThreadLog {
    crate::logging::ThreadLog::start("off,matrix_rat_engine=info")
}

/// The line `stop_sync` logs when it told the room list's loop again.
const TOLD_AGAIN: &str = "the sync's stop had not ended the room list's loop; told it again";

/// A sync service, logged in at the mock server, which holds its sync requests: a
/// request stays open until its loop ends, and a loop that runs on waits there (it
/// neither fails nor spins).
async fn held_sync_service() -> (MockMatrixServer, SyncService) {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let client = matrix_sdk::Client::builder()
        .homeserver_url(&server.base_url)
        .build()
        .await
        .unwrap();
    client
        .matrix_auth()
        .login_username("alice", "pw")
        .send()
        .await
        .unwrap();
    let sync = SyncService::builder(client).build().await.unwrap();
    server.hold_sync.store(true, Ordering::SeqCst);
    (server, sync)
}

/// Starts the sync and has `stop_sync` stop it at once, `rounds` times: each stop ends
/// both loops, and the server sees their requests closed. `as_if_long_started` tells
/// `stop_sync` the start was a while ago, so that it does not wait.
async fn stop_right_after_start(
    server: &MockMatrixServer,
    sync: &SyncService,
    rounds: usize,
    as_if_long_started: bool,
) {
    use std::sync::atomic::Ordering;

    let started = SyncStarted::now();
    for round in 0..rounds {
        start_sync(sync, &started).await;
        if as_if_long_started {
            let now = crate::time::Instant::now();
            started.set(now.checked_sub(SYNC_STOP_AGAIN).unwrap());
        }
        tokio::time::timeout(Duration::from_secs(10), stop_sync(sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// A stop right after a start waits a moment (see `stop_sync`), in which both loops have
/// their first turn, and ends both.
#[tokio::test]
async fn a_sync_stopped_right_after_its_start_stops_on_one_thread() {
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, false).await;
}

/// The same on many threads, where a task can wait for its first turn in a slot that
/// only its own thread takes from: the moment's wait gives the encryption loop its turn
/// before the SDK stops it (no one can tell it again).
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_stopped_right_after_its_start_stops_on_many_threads() {
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, false).await;
}

/// Stopped at once after a start, the SDK's own stop is lost on the room list's loop,
/// which syncs on while the stop waits for it: told again, it ends, and the log says so
/// once per stop. One thread runs the SDK's tasks in turn, so the stop is lost each time.
#[tokio::test]
async fn a_stop_lost_on_the_room_lists_loop_is_told_again() {
    let log = thread_log();
    let (server, sync) = held_sync_service().await;
    stop_right_after_start(&server, &sync, 3, true).await;
    assert_eq!(log.text().matches(TOLD_AGAIN).count(), 3, "{}", log.text());
}

/// The watchdog's restart of a stalled sync stops it as every stop of the sync does
/// (`stop_sync`), and notes its start where the next stop reads it (`start_sync`). With
/// the SDK's plain stop, a restart right after a start lost the word on the room list's
/// loop and waited out its bound while that loop synced on; and a pause right after
/// the restart's start took that start for long ago and did not wait for its loops.
#[tokio::test]
async fn the_watchdog_s_restart_stops_the_sync_as_every_stop_does_and_notes_its_start() {
    use std::sync::atomic::Ordering;

    let log = thread_log();
    let (server, sync) = held_sync_service().await;
    let sync = std::sync::Arc::new(sync);
    let started = SyncStarted::now();
    // Right after a start: the room list's loop has had no turn yet.
    start_sync(&sync, &started).await;
    tokio::time::timeout(
        Duration::from_secs(10),
        restart_stalled(sync.clone(), started.clone()),
    )
    .await
    .expect("the restart ends");
    assert!(
        !log.text().contains("timed out after a stall"),
        "{}",
        log.text()
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while server.held_syncs.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the restarted sync syncs");

    // As if the last start were a while ago: the restart's own start is noted.
    let a_while_ago = crate::time::Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap();
    started.set(a_while_ago);
    tokio::time::timeout(
        Duration::from_secs(10),
        restart_stalled(sync.clone(), started.clone()),
    )
    .await
    .expect("the second restart ends");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the restart's start was not noted"
    );
    tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
        .await
        .expect("the sync stops");
}

/// A start made by a task of `SyncOpRunner` (a retry's, a resume's, a nudge's) is noted
/// where the stop reads it, once the runner has ended: the stop right after it waits its
/// moment and ends both loops.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_off_the_loop_is_noted_for_the_stop_right_after_it() {
    use std::sync::atomic::Ordering;

    let (server, sync) = held_sync_service().await;
    let sync = std::sync::Arc::new(sync);
    let started = SyncStarted::now();
    let long_ago = Duration::from_secs(60);
    for round in 0..3 {
        started.set(crate::time::Instant::now().checked_sub(long_ago).unwrap());
        let mut ops = SyncOpRunner::default();
        let (task_sync, task_started) = (sync.clone(), started.clone());
        ops.enqueue(async move { start_sync(&task_sync, &task_started).await });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !matches!(sync.state().get(), State::Running) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: the sync must start"));
        ops.end().await;
        assert!(
            started.elapsed() < long_ago / 2,
            "round {round}: the start must be noted"
        );
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// `SyncOpRunner::end` returns once its task has ended. A task at work on another
/// thread finishes that turn first (an abort stops it only where it next waits), and a
/// start it makes in it must come before a stop reads when the sync last started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ended_sync_op_runner_returns_once_its_task_has_ended() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let at_work = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let mut runner = SyncOpRunner::default();
    let (task_at_work, task_done) = (at_work.clone(), done.clone());
    runner.enqueue(async move {
        task_at_work.store(true, Ordering::SeqCst);
        // A turn that takes a while, with no wait in it that an abort could stop at.
        std::thread::sleep(Duration::from_millis(300));
        task_done.store(true, Ordering::SeqCst);
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !at_work.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the task must run");
    runner.end().await;
    assert!(
        done.load(Ordering::SeqCst),
        "the runner ended while its task was still at work"
    );
}

/// S1: a pause's or a fence's stop that never ends (a loop that missed its word) is
/// waited for `SYNC_PAUSE_STOP_TIMEOUT` at most, with one warning that names only its
/// kind; then the worker handles the next command, `Shutdown` too. The loop below is the
/// worker's, cut down to the two commands; on paused time, so the bound passes at once.
#[tokio::test(start_paused = true)]
async fn a_pause_whose_stop_never_ends_still_lets_the_worker_shut_down() {
    let log = thread_log();
    let (cmd_tx, mut cmd_rx) = unbounded_channel::<MatrixCmd>();
    let begun = tokio::time::Instant::now();
    let worker_loop = tokio::spawn(async move {
        let mut handled = Vec::new();
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                MatrixCmd::PauseSync => {
                    stop_for_pause(std::future::pending(), "pause").await;
                    handled.push("pause");
                }
                MatrixCmd::Shutdown => {
                    handled.push("shutdown");
                    break;
                }
                _ => {}
            }
        }
        handled
    });
    cmd_tx.send(MatrixCmd::PauseSync).unwrap();
    cmd_tx.send(MatrixCmd::Shutdown).unwrap();
    let handled = tokio::time::timeout(SYNC_PAUSE_STOP_TIMEOUT * 4, worker_loop)
        .await
        .expect("the worker must handle Shutdown after a stop that never ends")
        .unwrap();
    assert_eq!(handled, ["pause", "shutdown"]);
    let waited = begun.elapsed();
    assert!(
        waited >= SYNC_PAUSE_STOP_TIMEOUT && waited < SYNC_PAUSE_STOP_TIMEOUT * 2,
        "{waited:?}"
    );
    let text = log.text();
    let warned: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("the sync did not stop in time"))
        .collect();
    assert_eq!(warned.len(), 1, "{text}");
    assert!(
        warned[0].contains("WARN") && warned[0].contains("kind=\"pause\""),
        "{text}"
    );
}

/// The stop waits what is left of a moment after the start, for a sync that runs, and
/// on the terminal only: in the browser (`waits` off, as `STOP_WAITS_AFTER_START` is
/// there) it stops at once, with no timer a page about to freeze would hold up. The
/// browser's build itself is not run by the tests; this is its rule, with its switch.
#[test]
fn a_stop_waits_a_moment_after_the_start_on_the_terminal_only() {
    let ms = Duration::from_millis;
    assert_eq!(stop_wait(true, true, ms(0)), Some(SYNC_STOP_AGAIN));
    assert_eq!(
        stop_wait(true, true, ms(20)),
        Some(SYNC_STOP_AGAIN - ms(20))
    );
    assert_eq!(stop_wait(true, true, SYNC_STOP_AGAIN), None);
    assert_eq!(stop_wait(true, true, ms(60_000)), None);
    assert_eq!(
        stop_wait(true, false, ms(0)),
        None,
        "a sync that does not run"
    );
    assert_eq!(stop_wait(false, true, ms(0)), None, "the browser");
    assert_eq!(stop_wait(false, true, ms(20)), None, "the browser");
    // The tests run on the terminal's build, where the stop waits.
    const { assert!(STOP_WAITS_AFTER_START) };
}

/// A stop cut short (by a timeout, or with the task it ran in) leaves the SDK's
/// supervisor ending the loops on its own, while the state still says running; the
/// next stop finds nothing to stop in the SDK and returns at once. `stop_sync` waits
/// for the state, and tells the room list's loop again meanwhile: here that loop missed
/// the first word, stopped at once after the start, and syncs on until told again.
#[tokio::test]
async fn a_stop_cut_short_is_finished_by_the_next_one() {
    use std::sync::atomic::Ordering;

    let (server, sync) = held_sync_service().await;
    let started = SyncStarted::now();
    for round in 0..3 {
        start_sync(&sync, &started).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), sync.stop())
                .await
                .is_err(),
            "round {round}: the SDK's stop at once after the start must hang"
        );
        assert!(
            matches!(sync.state().get(), State::Running),
            "round {round}"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its loops must sync on"));
        tokio::time::timeout(Duration::from_secs(10), stop_sync(&sync, &started))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the sync must stop"));
        assert!(matches!(sync.state().get(), State::Idle), "round {round}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while server.held_syncs.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("round {round}: its sync requests must be closed"));
    }
}

/// L3: `PauseSync` stops sync requests (the server sees the ones waiting there
/// closed, and no new one), gates retry timers, and suppresses sync errors until
/// `ResumeSync` restarts sync cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn worker_pause_sync_stops_sync_and_suppresses_errors_until_resume() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-pause-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "pausetest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync");

    // The worker says nothing once it has paused, and a fixed wait cannot tell a pause
    // still to come from one that did not stop the sync (as when it came right after
    // the start, see `stop_sync`). So the server tells: its sync requests are held
    // open until both of the client's (the room list's and the encryption's) wait
    // there, and only a sync that has stopped closes them.
    let held = || server.held_syncs.load(Ordering::SeqCst);
    server.hold_sync.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        while held() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both syncs wait at the server");
    handle.send(MatrixCmd::PauseSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        while held() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("PauseSync must end both sync requests");

    // Paused: from here every sync request is answered at once, with what the client
    // cannot read. None may come, nor any error or offline churn.
    while events.try_recv().is_ok() {}
    server.bad_sync.store(true, Ordering::SeqCst);
    server.hold_sync.store(false, Ordering::SeqCst);
    let syncs_while_paused_start = server.syncs.load(Ordering::SeqCst);
    let mut paused_events = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(1200), async {
        loop {
            let ev = events.recv().await.expect("worker stopped");
            if matches!(
                ev,
                MatrixEvent::Sync(SyncStatus::Offline) | MatrixEvent::SyncTrouble(_)
            ) {
                paused_events.push(ev);
            }
        }
    })
    .await;
    let syncs_during_pause = server.syncs.load(Ordering::SeqCst) - syncs_while_paused_start;
    assert_eq!(syncs_during_pause, 0, "no /sync may run while paused");
    assert!(
        paused_events.is_empty(),
        "no error or offline churn while paused: {paused_events:?}"
    );

    // Server recovers; ResumeSync restarts sync and receives new /sync responses.
    server.bad_sync.store(false, Ordering::SeqCst);
    let syncs_before_resume = server.syncs.load(Ordering::SeqCst);
    handle.send(MatrixCmd::ResumeSync);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if server.syncs.load(Ordering::SeqCst) > syncs_before_resume {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("ResumeSync must restart /sync");

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// How `serve` runs on a configuration whose value for the metadata of pictures is not
/// understood, beside another such key: it removes it, and the log says so without the
/// values.
#[cfg(not(target_family = "wasm"))]
#[test]
fn serve_removes_picture_metadata_where_the_value_is_not_understood() {
    use crate::agent::serve::worker_options;
    use crate::config::Config;

    let options = |source: &str| {
        let config = Config::parse(source).unwrap();
        let log = thread_log();
        (worker_options(&config), log.text())
    };
    let (wrong, log) = options("remove_picture_metadata = \"yes\"\nmouse = \"maybe\"");
    assert_eq!(
        wrong,
        WorkerOptions::serve(Config::default().secret_store, Metadata::Remove)
    );
    assert!(
        log.contains("but `remove_picture_metadata` counts as on") && log.contains("`mouse`"),
        "{log}"
    );
    assert!(!log.contains("yes") && !log.contains("maybe"), "{log}");
    for (source, metadata) in [
        ("remove_picture_metadata = true", Metadata::Remove),
        ("remove_picture_metadata = false", Metadata::Keep),
        ("", Metadata::Keep),
    ] {
        let (right, log) = options(source);
        assert_eq!(right.metadata, metadata, "{source}");
        assert!(log.is_empty(), "{log}");
    }
}

/// `serve`'s worker holds the clients of the agent channel to the setting it was
/// started with: a picture that cannot be cleaned does not go, whatever it is called,
/// and the client hears why; no command of its says otherwise.
#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread")]
async fn serve_holds_its_clients_to_the_picture_metadata_setting() {
    use crate::picture_metadata::tests::heic;

    let server = MockMatrixServer::start_with_room(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "metadatatest".into(),
    };
    paths.create_dirs().unwrap();
    let options = WorkerOptions::serve(SecretStoreMode::File, Metadata::Remove);
    assert_eq!(
        WorkerOptions::serve(SecretStoreMode::File, Metadata::Keep),
        WorkerOptions::agent(SecretStoreMode::File)
    );
    let (handle, mut events) = spawn_with(paths.clone(), options);
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let refused = tokio::time::timeout(Duration::from_secs(30), async {
        let (mut synced, mut saw_room, mut asked) = (false, false, false);
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) => {
                    saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                }
                MatrixEvent::Agent(AgentEvent::Sent { result, .. }) => return result,
                _ => {}
            }
            if synced && saw_room && !asked {
                asked = true;
                let places = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
                handle.send(MatrixCmd::Agent(AgentCmd::Upload {
                    request: 1,
                    room_id: "!room:localhost".into(),
                    file: Box::new(agent::FileToSend {
                        name: "notes.txt".into(),
                        bytes: heic(),
                        signature: None,
                        caption: None,
                        reply_to: None,
                        key: None,
                        place: places.try_acquire_owned().unwrap(),
                    }),
                }));
            }
        }
    })
    .await
    .expect("an answer");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    let why = refused.unwrap_err();
    assert!(why.contains("only without their metadata"), "{why}");
}

/// H1: once write-fenced and paused, neither `expire_hard`, `expire_soft`, queued
/// `SaveDraft`, nor `Abandon` may overwrite or delete the shared session file.
#[tokio::test(flavor = "multi_thread")]
async fn worker_pause_and_abandon_never_writes_session_or_marks_logout() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-abandon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "abandontest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut synced = false;
        let mut saw_room = false;
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == "!room:localhost") => {
                    saw_room = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");

    // Save a baseline draft before freezing and fence behind a synchronous command reply
    // so we know the baseline draft is persisted in the encrypted state store.
    handle.send(MatrixCmd::SaveDraft {
        room_id: "!room:localhost".to_owned(),
        text: "kept before freeze".to_owned(),
        below_stored: false,
        tell: false,
    });
    handle.send(MatrixCmd::Paginate {
        room_id: "!none:localhost".to_owned(),
        generation: 1,
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::Paginated { generation: 1, .. }
            ) {
                return;
            }
        }
    })
    .await
    .expect("baseline SaveDraft flushed");

    // Arm write fence synchronously and pause sync (simulating `freeze`).
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Simulate Tab B taking over and writing fresh rotated tokens to the session file.
    let mut tab_b_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    tab_b_json["access_token"] = serde_json::Value::String("tok_tab_b_fresh".to_owned());
    tab_b_json["refresh_token"] = serde_json::Value::String("ref_tab_b_fresh".to_owned());
    let expected_bytes = serde_json::to_vec_pretty(&tab_b_json).unwrap();
    std::fs::write(paths.session_file(), &expected_bytes).unwrap();

    // Simulate Tab A's old token expiring + a late SaveDraft + ResumeSync while still
    // fenced, then Abandon (taken over while frozen).
    server.expire_hard.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::SaveDraft {
        room_id: "!room:localhost".to_owned(),
        text: "late fenced draft".to_owned(),
        below_stored: false,
        tell: false,
    });
    handle.send(MatrixCmd::ResumeSync);
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.abandon();
    tokio::time::timeout(Duration::from_secs(10), handle.stopped())
        .await
        .expect("worker stops promptly on Abandon");

    // The session file written by Tab B must remain byte-identical (neither overwritten
    // by Tab A's old tokens nor deleted by expire_hard).
    let actual_bytes = std::fs::read(paths.session_file()).expect("session file must stay");
    assert_eq!(
        actual_bytes, expected_bytes,
        "fenced + abandoned worker must never touch session file"
    );

    // Reopen the store locally and verify the buffered SaveDraft never ran after Abandon
    // (the pre-freeze baseline draft is still intact).
    let restored = session::restore(&paths, &WorkerOptions::agent(SecretStoreMode::File)).await;
    let client = match restored {
        session::RestoreOutcome::Restored(active)
        | session::RestoreOutcome::Running {
            session: active, ..
        } => active.client,
        _ => panic!("expected restored session to inspect draft store"),
    };
    let room = client
        .get_room(matrix_sdk::ruma::room_id!("!room:localhost"))
        .expect("room present in state store");
    let stored_draft = drafts::load(&room, None).await.expect("load stored draft");
    assert_eq!(
        stored_draft, "kept before freeze",
        "buffered SaveDraft must never execute after Abandon"
    );
    drop(client);
    let _ = std::fs::remove_dir_all(&root);
}

/// A session of the real worker with a pusher on its server, which a logout has removed
/// first. The server keeps back its answer to that until [`Self::answer_the_removal`].
struct WithPusher {
    server: super::spaces::fake::Server,
    removal: std::sync::Arc<tokio::sync::Semaphore>,
    root: std::path::PathBuf,
    paths: Paths,
    /// The session file as the login left it.
    saved: Vec<u8>,
    handle: MatrixHandle,
    events: MatrixEventRx,
}

impl WithPusher {
    async fn start(name: &str) -> Self {
        use super::spaces::fake;
        use crate::push::{Gateway, Subscription};
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use serde_json::json;

        let removal = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let sync = fake::syncing(|answer| (answer == 0).then(|| json!({})));
        let server = fake::Server::answering(
            json!({}),
            Box::new({
                let removal = removal.clone();
                move |request| {
                    if removes_a_pusher(request) {
                        return Some(fake::Reply::Held(removal.clone(), "{}".to_owned()));
                    }
                    sync(request)
                }
            }),
        )
        .await;
        let root =
            std::env::temp_dir().join(format!("matrix-rat-logout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "logoutpusher".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, events) =
            spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        let mut session = Self {
            server,
            removal,
            root,
            paths,
            saved: Vec::new(),
            handle,
            events,
        };
        session
            .until("the first sync", |event| {
                matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
            })
            .await;
        let mut key = [5u8; crate::push::KEY_LEN];
        key[0] = 4;
        let key = URL_SAFE_NO_PAD.encode(key);
        let gateway = "https://gateway.example.org/_matrix/push/v1/notify";
        let endpoint = "https://push.example.org/send/1";
        session.handle.send(MatrixCmd::Push(PushCmd::Register {
            request: 1,
            gateway: Gateway::for_test(gateway, &key),
            subscription: Subscription::for_test(
                endpoint,
                &key,
                &URL_SAFE_NO_PAD.encode([6u8; 16]),
            ),
            lang: "en".into(),
        }));
        session
            .until("the pusher", |event| {
                matches!(
                    event,
                    MatrixEvent::Push(PushEvent::Registered { result: Ok(()), .. })
                )
            })
            .await;
        session.saved = std::fs::read(session.paths.session_file()).unwrap();
        session
    }

    async fn until(&mut self, what: &str, wanted: impl Fn(&MatrixEvent) -> bool) {
        let seen = async {
            loop {
                let event = self.events.recv().await.expect("worker stopped");
                if let MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) = &event {
                    panic!("{e}");
                }
                if wanted(&event) {
                    return;
                }
            }
        };
        let seen = tokio::time::timeout(Duration::from_secs(15), seen).await;
        seen.unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// The user logs out: until the server is asked to remove the pusher.
    async fn log_out(&self) {
        self.handle.send(MatrixCmd::Logout);
        let asked = async {
            while !self.server.requests().iter().any(removes_a_pusher) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let asked = tokio::time::timeout(Duration::from_secs(5), asked).await;
        asked.expect("the pusher is removed first");
    }

    fn answer_the_removal(&self) {
        self.removal.add_permits(1);
    }

    /// How often the server was asked for something at an address that ends with `end`.
    fn asked(&self, end: &str) -> usize {
        let requests = self.server.requests();
        requests.iter().filter(|r| r.path.ends_with(end)).count()
    }

    /// Another tab has the session: this one's worker ends, and has neither logged the
    /// device out nor touched what is saved.
    async fn assert_left_alone(mut self) {
        let stopped = tokio::time::timeout(Duration::from_secs(10), self.handle.stopped()).await;
        assert_eq!(self.asked("/logout"), 0, "the device of the other tab");
        stopped.expect("the worker ends");
        let mut told = Vec::new();
        while let Some(event) = self.events.recv().await {
            told.push(event);
        }
        let logged_out = |event: &MatrixEvent| matches!(event, MatrixEvent::LoggedOut);
        assert!(!told.iter().any(logged_out), "{told:?}");
        let saved = std::fs::read(self.paths.session_file()).expect("the session file");
        assert!(saved == self.saved, "the session file is as it was");
        assert!(self.paths.store_dir().exists());
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// The logout goes through: at the server, and then here.
    async fn assert_logged_out(mut self) {
        self.until("the logout", |event| {
            matches!(event, MatrixEvent::LoggedOut)
        })
        .await;
        assert_eq!(self.asked("/logout"), 1);
        assert!(!self.paths.session_file().exists());
        assert!(!self.paths.store_dir().exists());
        self.handle.send(MatrixCmd::Shutdown);
        while self.events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn removes_a_pusher(request: &super::spaces::fake::Request) -> bool {
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
    request.path.ends_with("/pushers/set") && body["kind"].is_null()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logout_removes_the_pusher_and_then_the_device() {
    let session = WithPusher::start("plain").await;
    session.log_out().await;
    assert_eq!(session.asked("/logout"), 0, "the pusher first");
    session.answer_the_removal();
    session.assert_logged_out().await;
}

/// Another tab took the session over while the logout waited for the pusher to go.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_ends_when_another_tab_takes_the_session_over() {
    let session = WithPusher::start("abandoned").await;
    session.log_out().await;
    session.handle.abandon();
    session.answer_the_removal();
    session.assert_left_alone().await;
}

/// The page is frozen while the logout waits for the pusher to go. Only when it runs again
/// is it known whether another tab took the session over meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_of_a_frozen_page_waits_until_the_session_is_known_to_be_its_own() {
    for taken in [true, false] {
        let session = WithPusher::start(if taken { "taken" } else { "kept" }).await;
        session.log_out().await;
        session.handle.arm_write_fence();
        session.handle.send(MatrixCmd::PauseSync);
        session.answer_the_removal();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let syncs = session.asked("/sync");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(session.asked("/logout"), 0, "nobody knows yet");
        assert_eq!(session.asked("/sync"), syncs, "a frozen page does not sync");
        if taken {
            session.handle.abandon();
            session.assert_left_alone().await;
        } else {
            session.handle.disarm_write_fence();
            session.handle.send(MatrixCmd::ResumeSync);
            session.assert_logged_out().await;
        }
    }
}

/// The page is frozen while the session's work ends, after the wait for the pusher: the
/// server is asked for the logout only once the session is known to be this page's.
#[tokio::test]
async fn the_server_is_asked_for_a_logout_only_while_the_session_is_this_pages() {
    for taken in [true, false] {
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-logout-fenced-{taken}-{}",
            std::process::id()
        ));
        let (server, paths, active) = an_indexed_session(&root).await;
        let (commands, received) = unbounded_channel();
        let (events, _heard) = crate::matrix::matrix_event_channel();
        let fenced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut worker = Worker {
            paths: paths.clone(),
            options: WorkerOptions::app(SecretStoreMode::File, false),
            commands: received,
            events,
            fenced: fenced.clone(),
            fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            fence_is_up: tokio::sync::watch::Sender::new(false),
            ended: Ended::default(),
            client_slot: ActiveClientSlot::default(),
        };
        let asked = || {
            let requests = server.requests();
            requests.iter().any(|r| r.path.ends_with("/logout"))
        };
        let mut pending = None;
        let on = {
            let logout = worker.log_out(active, &mut pending);
            tokio::pin!(logout);
            let early = tokio::time::timeout(Duration::from_millis(500), &mut logout).await;
            assert!(!asked(), "nobody knows yet");
            assert!(early.is_err(), "it waits");
            if taken {
                commands.send(MatrixCmd::Abandon).unwrap();
            } else {
                fenced.store(false, std::sync::atomic::Ordering::SeqCst);
                commands.send(MatrixCmd::ResumeSync).unwrap();
            }
            logout.await
        };
        assert_eq!(
            on, !taken,
            "the worker goes on to the login screen, or ends"
        );
        assert_eq!(asked(), !taken);
        assert_eq!(pending.is_some(), !taken);
        assert_eq!(paths.store_dir().exists(), taken);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Commands arriving while fenced/paused for a plain freeze without takeover are
/// deferred until `ResumeSync` instead of being silently dropped.
#[tokio::test(flavor = "multi_thread")]
async fn worker_buffers_commands_during_plain_freeze_and_delivers_on_resume() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-bufcmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "bufcmdtest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync");

    // Drain any queued startup events.
    while events.try_recv().is_ok() {}

    // Freeze: arm write fence and pause sync.
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Send a command with an observable worker reply (`MeasureStores`) while frozen:
    // it must stay buffered (not run while fenced) and execute once resumed.
    handle.send(MatrixCmd::MeasureStores { generation: 42 });
    let ran_while_frozen = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match events.recv().await {
                Some(MatrixEvent::DoctorStoreSizes { generation: 42, .. }) => return true,
                Some(_) => {}
                None => return false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        !ran_while_frozen,
        "command must not run while worker is fenced/paused"
    );

    // Plain resume without takeover: disarm fence and resume sync -> buffered command runs.
    handle.disarm_write_fence();
    handle.send(MatrixCmd::ResumeSync);
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::DoctorStoreSizes { generation: 42, .. }
            ) {
                return true;
            }
        }
    })
    .await
    .expect("buffered command must be delivered after ResumeSync");
    assert!(delivered);

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// A page is frozen while a message is on its way, whose answer says that the access
/// token ran out: the new tokens come while the fence is up, and nothing of them is
/// written. They are written as soon as the fence is down, not at a later try, and also
/// where the worker does not come to its next command (its stop of the sync hangs): the
/// page may load again before it does.
#[tokio::test(flavor = "multi_thread")]
async fn tokens_refreshed_while_the_page_is_frozen_are_saved_once_the_fence_is_down() {
    use std::sync::atomic::Ordering;

    let server = MockMatrixServer::start_with_room(false).await;
    // Logins get a refresh token, and one refresh is answered with new tokens.
    server.refuse_refresh.store(true, Ordering::SeqCst);
    server.refresh_once.store(true, Ordering::SeqCst);
    let root =
        std::env::temp_dir().join(format!("matrix-rat-frozen-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "frozenrefresh".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        let (mut synced, mut saw_room) = (false, false);
        while !(synced && saw_room) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => synced = true,
                MatrixEvent::Rooms(rooms) => {
                    saw_room |= rooms.iter().any(|room| room.id == "!room:localhost");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync with room");
    let saved = || std::fs::read_to_string(paths.session_file()).unwrap();
    assert!(saved().contains("\"ref_1\""), "the login's refresh token");

    // A message is on its way when the page is frozen.
    server.expire_send.store(true, Ordering::SeqCst);
    handle.send(MatrixCmd::Send {
        send: 1,
        room_id: "!room:localhost".to_owned(),
        message: crate::format::parse("hello"),
        reply_to: None,
    });
    let until = async |what: &str, most: Duration, done: &dyn Fn() -> bool| {
        tokio::time::timeout(most, async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    };
    let sent = || server.messages.load(Ordering::SeqCst);
    let while_waiting = Duration::from_secs(15);
    until("the message is on its way", while_waiting, &|| sent() == 1).await;
    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Its answer brings new tokens, with which it goes again.
    server.let_send_go.notify_one();
    until("sent again, with new tokens", while_waiting, &|| {
        sent() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        saved().contains("\"ref_1\""),
        "nothing is written while the fence is up"
    );

    // Well before a failed save would be tried again (`TOKENS_RETRY`), and with no
    // command for the worker, which is how it looks to one that is held up.
    handle.disarm_write_fence();
    until("the new tokens are saved", TOKENS_RETRY / 3, &|| {
        saved().contains("\"ref_1_again\"")
    })
    .await;

    handle.send(MatrixCmd::ResumeSync);
    handle.send(MatrixCmd::Shutdown);
    while let Some(event) = events.recv().await {
        assert!(
            !matches!(event, MatrixEvent::SessionSaved(false)),
            "a save put off by the fence is no failed one"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A burst past the 32-command freeze buffer refuses the 33rd command with an explicit
/// failure notice instead of silently dropping the oldest buffered command, and delivers
/// the first 32 commands in FIFO order once resumed.
#[tokio::test(flavor = "multi_thread")]
async fn worker_refuses_overflow_command_while_frozen_and_preserves_first_32_in_order() {
    let server = MockMatrixServer::start(false).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-bufcap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "bufcaptest".into(),
    };
    paths.create_dirs().unwrap();

    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    assert!(matches!(
        events.recv().await.unwrap(),
        MatrixEvent::NeedLogin { .. }
    ));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.base_url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                MatrixEvent::Sync(SyncStatus::Synced) => return,
                _ => {}
            }
        }
    })
    .await
    .expect("initial sync");

    while events.try_recv().is_ok() {}

    handle.arm_write_fence();
    handle.send(MatrixCmd::PauseSync);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Send 33 commands while frozen: first 32 buffer; 33rd must be refused immediately.
    for generation in 1..=33u64 {
        handle.send(MatrixCmd::Paginate {
            room_id: "!none:localhost".to_owned(),
            generation,
        });
    }
    let refusal = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(msg) => return msg,
                MatrixEvent::Paginated { generation, .. } => {
                    panic!("command {generation} ran while worker was paused");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("33rd command must receive a refusal event while paused");
    assert!(
        refusal.contains("paused"),
        "unexpected refusal wording: {refusal}"
    );
    // What the app says of big uploads past the cap is dropped without a word: it
    // says it again on resume. Before, each was refused with "The Matrix side is
    // paused", for nothing the user did (the next loop panics on that).
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: "!none:localhost".to_owned(),
        files: Vec::new(),
    }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Forget {
        uploads: vec![1],
    }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 1 }));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Told));
    handle.send(MatrixCmd::BigUpload(BigUploadCmd::Keep {
        uploads: Vec::new(),
    }));
    // A message and files past the cap go back to their conversation, as not sent.
    // Before, they were refused like any command, and never answered: their text
    // and files were neither sent nor given back.
    handle.send(MatrixCmd::Send {
        send: 7,
        room_id: "!none:localhost".to_owned(),
        message: crate::format::parse("hello"),
        reply_to: None,
    });
    handle.send(MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 8,
        room_id: "!none:localhost".to_owned(),
        files: vec![std::path::PathBuf::from("/nowhere/notes.txt").into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    });
    let not_sent = tokio::time::timeout(Duration::from_secs(5), async {
        let mut answered = Vec::new();
        while answered.len() < 2 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::TextNotSent { send, reason }
                | MatrixEvent::FilesNotSent { send, reason } => {
                    assert_eq!(reason, "Could not send: this tab is paused");
                    answered.push(send);
                }
                MatrixEvent::ActionFailed(msg) => panic!("refused, not answered: {msg}"),
                _ => {}
            }
        }
        answered
    })
    .await
    .expect("a message and files past the cap are answered");
    assert_eq!(not_sent, [7, 8]);

    // Resume: the first 32 commands must execute in exact FIFO order (1..=32), never 33.
    handle.disarm_write_fence();
    handle.send(MatrixCmd::ResumeSync);
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        let mut order = Vec::with_capacity(32);
        while order.len() < 32 {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Paginated { generation, .. } => order.push(generation),
                MatrixEvent::ActionFailed(err) => {
                    panic!("unexpected extra ActionFailed after resume: {err}");
                }
                _ => {}
            }
        }
        order
    })
    .await
    .expect("all 32 buffered commands must arrive after resume");
    let expected: Vec<u64> = (1..=32).collect();
    assert_eq!(delivered, expected);

    // Confirm command 33 does not sneak through afterwards.
    let extra_33 = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            if matches!(
                events.recv().await,
                Some(MatrixEvent::Paginated { generation: 33, .. })
            ) {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(!extra_33, "refused 33rd command must never execute");

    handle.send(MatrixCmd::Shutdown);
    handle.stopped().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// `supervise_spawned_worker` records a crash note, emits `MatrixEvent::WorkerCrashed`,
/// and closes `events` when the worker task panics — and stays silent on clean `Ok(())`.
#[tokio::test]
async fn supervise_spawned_worker_emits_worker_crashed_only_on_panic() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. Panicking inner task -> record_panic called + WorkerCrashed + channel closes.
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let recorded = Arc::new(AtomicBool::new(false));
    let recorded_flag = Arc::clone(&recorded);
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        panic!("synthetic worker panic");
    });
    let nowhere = std::env::temp_dir().join("matrix-rat-supervise-no-store");
    supervise_spawned_worker(
        inner,
        events_tx,
        session::until_closed(&nowhere),
        move || {
            recorded_flag.store(true, Ordering::SeqCst);
        },
    )
    .await;
    assert!(recorded.load(Ordering::SeqCst), "panic must be recorded");
    assert!(matches!(
        events_rx.recv().await,
        Some(MatrixEvent::WorkerCrashed)
    ));
    assert!(
        events_rx.recv().await.is_none(),
        "event channel must close right after WorkerCrashed"
    );

    // 2. Clean Ok(()) exit -> record_panic NOT called, NO WorkerCrashed, channel closes.
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let recorded = Arc::new(AtomicBool::new(false));
    let recorded_flag = Arc::clone(&recorded);
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
    });
    supervise_spawned_worker(
        inner,
        events_tx,
        session::until_closed(&nowhere),
        move || {
            recorded_flag.store(true, Ordering::SeqCst);
        },
    )
    .await;
    assert!(
        !recorded.load(Ordering::SeqCst),
        "clean exit must not record a worker panic"
    );
    assert!(
        events_rx.recv().await.is_none(),
        "clean exit must close events without WorkerCrashed"
    );
}

/// The work a crash stops answers what it owed as the runtime drops it, a moment
/// after the unwind: the crash is told only after those answers, as the app reads no
/// answer of this worker after it. Before, a send stopped part-way could answer after
/// the crash was told, and the files and caption that went were given back too.
#[tokio::test]
async fn a_crash_is_told_after_the_answers_of_the_work_it_stopped() {
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let owed = Owed::new(
        events_tx.clone(),
        MatrixEvent::TextNotSent {
            send: 3,
            reason: STOPPED.to_owned(),
        },
    );
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        panic!("synthetic worker panic");
    });
    // Dropped well after the unwind.
    let late = rt::spawn(async move {
        rt::sleep(Duration::from_millis(300)).await;
        drop(owed);
    });
    supervise_spawned_worker(inner, events_tx, async { true }, || {}).await;
    late.await.unwrap();
    let mut told = Vec::new();
    while let Some(event) = events_rx.recv().await {
        told.push(event);
    }
    assert!(
        matches!(
            told.as_slice(),
            [
                MatrixEvent::TextNotSent { send: 3, .. },
                MatrixEvent::WorkerCrashed
            ]
        ),
        "{told:?}"
    );
}

/// After a crash, the restart is announced only once no file of the crashed
/// session's stores is open any more: what the unwind dropped closes them a moment
/// later, and the next worker opens them again (or sets them aside).
#[tokio::test]
async fn a_crash_is_announced_only_once_the_stores_files_are_closed() {
    /// Tells the test once the panic unwinds the task. That comes after the panic
    /// hook, which can take long to print a backtrace: from then on the supervisor
    /// has the crash in hand, so a window measured from here is not eaten by it.
    struct Unwound(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for Unwound {
        fn drop(&mut self) {
            if let Some(told) = self.0.take() {
                let _ = told.send(());
            }
        }
    }

    let store_dir = std::env::temp_dir().join(format!(
        "matrix-rat-supervise-store-open-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&store_dir);
    std::fs::create_dir_all(&store_dir).unwrap();
    // A file of the stores the unwind left open (the blocking threads close it later).
    let open = std::fs::File::create(store_dir.join("matrix-sdk-state.sqlite3")).unwrap();
    if session::store_open_below(store_dir.clone()).await.is_none() {
        eprintln!("skipped: without /proc what is open cannot be told");
        drop(open);
        let _ = std::fs::remove_dir_all(&store_dir);
        return;
    }
    let (unwound_tx, unwound_rx) = tokio::sync::oneshot::channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        let _unwound = Unwound(Some(unwound_tx));
        panic!("synthetic worker panic");
    });
    let stores = store_dir.clone();
    let supervisor = rt::spawn(supervise_spawned_worker(
        inner,
        events_tx,
        async move { session::until_closed(&stores).await },
        || {},
    ));
    tokio::time::timeout(Duration::from_secs(10), unwound_rx)
        .await
        .expect("the task unwinds")
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(400), events_rx.recv())
            .await
            .is_err(),
        "the crash was announced while a store file was still open"
    );
    drop(open);
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), events_rx.recv()).await,
        Ok(Some(MatrixEvent::WorkerCrashed))
    ));
    supervisor.await.unwrap();
    let _ = std::fs::remove_dir_all(&store_dir);
}

/// A wait for the stores' files that never ends (a look at a folder on a mount that
/// does not answer) holds a crash's announcement for its bound only.
#[tokio::test(start_paused = true)]
async fn a_crash_is_announced_after_the_bound_when_the_stores_never_close() {
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let worker_events = events_tx.clone();
    let inner = rt::spawn(async move {
        let _hold = worker_events;
        panic!("synthetic worker panic");
    });
    // The supervisor has the crash once the task is over.
    let crashed = loop {
        if inner.is_finished() {
            break tokio::time::Instant::now();
        }
        tokio::task::yield_now().await;
    };
    let supervisor = rt::spawn(supervise_spawned_worker(
        inner,
        events_tx,
        std::future::pending(),
        || {},
    ));
    let told = tokio::time::timeout(Duration::from_secs(600), events_rx.recv())
        .await
        .expect("the crash was never announced");
    assert!(matches!(told, Some(MatrixEvent::WorkerCrashed)));
    let waited = crashed.elapsed();
    let bound = session::CLOSE_MOST + Duration::from_secs(1);
    assert!(
        waited >= bound && waited < bound + Duration::from_millis(100),
        "announced after {waited:?}"
    );
    supervisor.await.unwrap();
}

/// Unwinding a task that owns session managers and event handler drop guards drops
/// `Client` (no `Calls` handler `Arc` cycle) and aborts every background task so
/// `events` closes immediately without calling `.stop()` (`A4-1`).
#[tokio::test]
async fn worker_unwind_drops_client_and_closes_events_without_calling_stop() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let weak_client = client.downgrade();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();

    let task = rt::spawn(async move {
        let (_ignored_tx, ignored) = tokio::sync::watch::channel(safety::IgnoredSet::default());
        let own_refresh = std::sync::Arc::new(tokio::sync::watch::Sender::new(0u64));
        let own_room_names = people::OwnRoomNames::default();
        let left = left::LeftRooms::default();
        let notification_settings = client.notification_settings().await;
        let space_service =
            std::sync::Arc::new(matrix_sdk_ui::spaces::SpaceService::new(client.clone()).await);
        let people = people::People::start(
            client.clone(),
            events_tx.clone(),
            own_refresh.clone(),
            own_room_names.clone(),
            left.clone(),
            direct::Door::default(),
        );
        let relist = std::sync::Arc::new(tokio::sync::Notify::new());
        let manager = manage::Manager::new(
            client.clone(),
            events_tx.clone(),
            own_room_names.clone(),
            people.sync_poke(),
            own_refresh.clone(),
            left.clone(),
            notification_settings.clone(),
            relist,
            std::sync::Arc::clone(&space_service),
        );
        let manage_refresh = manager.refresh_signal();

        let _timelines = rooms::Timelines::new(
            client.clone(),
            events_tx.clone(),
            ignored.clone(),
            own_refresh.subscribe(),
            own_room_names,
            left.clone(),
        );
        let _people = people;
        let _manager = manager;
        let calls = calls::Calls::new(
            client.clone(),
            events_tx.clone(),
            ignored.clone(),
            left.clone(),
            true,
            notification_settings,
        );
        let _rtc_guard = calls.register_handler();
        let emote_mgr = emotes::EmoteManager::new(
            client.clone(),
            events_tx.clone(),
            left.clone(),
            space_service,
            manage_refresh.clone(),
        );
        let _emote_guards = emote_mgr.register_handlers(&client);
        let _state_guard = watch_room_state::<
            matrix_sdk::ruma::events::room::name::SyncRoomNameEvent,
        >(&client, &manage_refresh);
        let _agent = agent::Agent::new(
            client.clone(),
            events_tx.clone(),
            ignored,
            left,
            Metadata::Keep,
        );

        // Simulate an unexpected panic in the session loop — `.stop()` is never called.
        panic!("simulated mid-session unwind");
    });

    let join_err = task.await.expect_err("task should panic");
    assert!(join_err.is_panic());

    // Drain any initial event (`OwnProfile`) until EOF; must close promptly.
    let closed = rt::timeout(Duration::from_secs(3), async {
        while events_rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "all background tasks holding events_tx must abort on unwind"
    );

    // Give aborted tasks a brief turn to release their dropped futures and `Client` clones.
    let released = rt::timeout(Duration::from_secs(3), async {
        while weak_client.get().is_some() {
            tokio::task::yield_now().await;
            rt::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        released.is_ok(),
        "Client must drop on unwind with zero Arc cycle in event handlers"
    );
}

/// Unwinding a task that started a REAL `SyncService`
/// genuinely held in `State::Running` (sliding-sync request held open by the stand-in
/// server) drops `SyncStopGuard`, which stops `SyncService` so the `Client` drops
/// before any respawn. Without `SyncStopGuard`, `SyncService` stays running forever.
#[tokio::test]
async fn worker_unwind_with_real_sync_service_stops_sync_and_drops_client() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    assert!(slot.is_alive());

    let task = rt::spawn(async move {
        let sync = std::sync::Arc::new(
            SyncService::builder(client.clone())
                .with_room_list_timeline_limit(20)
                .build()
                .await
                .expect("build real SyncService against stand-in server"),
        );
        let _sync_guard = SyncStopGuard::new(sync.clone(), SyncStarted::now());
        let state = sync.state();
        sync.start().await;
        // Verify sliding-sync is genuinely held in State::Running (never fell into
        // State::Error due to invalid sliding-sync body!).
        rt::sleep(Duration::from_millis(50)).await;
        assert!(
            matches!(state.get(), State::Running),
            "SyncService must still be genuinely Running right before unwind (T1)"
        );
        // Drop `client` local and unwind without calling normal `sync.stop()`.
        drop(client);
        panic!("simulated worker panic with running SyncService");
    });

    let err = task.await.expect_err("task should panic");
    assert!(err.is_panic());
    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "SyncStopGuard must stop SyncService on unwind so Client drops before respawn"
    );
}

/// cancelling/dropping `Worker::run_session` itself mid-session against
/// a running sliding-sync stand-in drops `SyncStopGuard` and every handler/manager so
/// the `Client` drops cleanly and `events` closes.
#[tokio::test]
async fn run_session_unwind_drops_client_and_closes_events() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-run-session-unwind-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut worker = Worker {
        paths: Paths {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            log_dir: dir.join("log"),
            runtime_dir: dir.join("run"),
            profile: "test-run-session-unwind".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: slot.clone(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: left::testing::ME.to_owned(),
            device_id: "STANDIN".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let left = left::LeftRooms::default();

    let handle = rt::spawn(async move {
        let _ = worker
            .run_session(&active, None, &left, &TokenWrites::default())
            .await;
        drop(active);
        drop(worker);
    });

    // Wait until `run_session` completes setup (SyncService::build + all_rooms + LoggedIn).
    let logged_in = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = events_rx.recv().await {
            if matches!(ev, MatrixEvent::LoggedIn { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .expect("run_session must emit LoggedIn");
    assert!(logged_in);
    assert!(slot.is_alive());

    // Abort `run_session` directly (dropping every guard/manager on its stack).
    handle.abort();
    let _ = handle.await;

    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "dropping run_session mid-flight must stop SyncService and drop Client"
    );
    // Event channel closes once worker's event sender drops with run_session.
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while events_rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "events channel must close when worker drops"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `wait_client_drop_fence` honors `Shutdown` and `Logout`
/// immediately while waiting on a stuck `Client`, refuses non-control commands visibly,
/// and returns `FenceOutcome::TimedOut` when the `Client` stays alive past the bound.
#[tokio::test]
async fn worker_side_a4_4_fence_honors_shutdown_logout_and_times_out() {
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;

    // 1. Shutdown preempts the 3 s fence immediately while refusing a queued Send first.
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    tx.send(MatrixCmd::Send {
        room_id: "!a:x".to_owned(),
        message: crate::format::Outgoing::Text {
            plain: "during fence".to_owned(),
            html: None,
            mentions: None,
        },
        reply_to: None,
        send: 7,
    })
    .unwrap();
    tx.send(MatrixCmd::Shutdown).unwrap();
    let started = crate::time::Instant::now();
    let out = wait_client_drop_fence(
        || true,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(out, FenceOutcome::Shutdown);
    assert!(started.elapsed() < Duration::from_secs(1));
    // Answered as not sent, so that its text goes back to its conversation.
    assert!(matches!(
        events_rx.try_recv(),
        Ok(MatrixEvent::TextNotSent { send: 7, .. })
    ));

    // 2. Logout preempts the fence immediately.
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    tx.send(MatrixCmd::Logout).unwrap();
    let out = wait_client_drop_fence(
        || true,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(out, FenceOutcome::Logout);

    // 3. Client staying alive past timeout returns TimedOut.
    let (_tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let out = wait_client_drop_fence(
        || true,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_millis(60),
    )
    .await;
    assert_eq!(out, FenceOutcome::TimedOut);

    // 4. Dropped Client returns Dropped immediately.
    let out = wait_client_drop_fence(
        || false,
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(out, FenceOutcome::Dropped);
}

/// `run_session` emits `LoggedIn` only after `SyncService::build()`
/// and `all_rooms()` both succeed — an unauthenticated / failing setup emits no
/// `MatrixEvent::LoggedIn`.
#[tokio::test]
async fn run_session_does_not_emit_logged_in_when_setup_fails() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-no-login-on-fail");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-no-login-on-fail".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        #[cfg(not(target_family = "wasm"))]
        client_slot: ActiveClientSlot::default(),
        ended: Ended::default(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: "@alice:example.org".to_owned(),
            device_id: "DEV".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let left = left::LeftRooms::default();
    let err = worker
        .run_session(&active, None, &left, &TokenWrites::default())
        .await;
    assert!(err.is_err(), "failing session setup must return Err");
    while let Ok(ev) = events_rx.try_recv() {
        assert!(
            !matches!(ev, MatrixEvent::LoggedIn { .. }),
            "LoggedIn must not be emitted when session setup fails: {ev:?}"
        );
    }
}

/// Panics inside `MatrixCmd::Recover` and `MatrixCmd::ReportContent` emit
/// `RecoverResult(Err)` and `ReportResult(Err)` instead of wedging UI modals.
#[tokio::test]
async fn panicking_recover_and_report_content_emit_error_fallbacks() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let recovered = super::run_guarded_recover(tx.clone(), async {
        panic!("synthetic recover panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::RecoverResult(Err(_)))
    ));
    assert!(!recovered, "nothing is fetched after it");
    // Fetching what was caught while logged out follows a key that was accepted, and
    // only that; its own panic is told as well.
    for (result, goes_on) in [
        (Ok(Recovered::All), true),
        (Ok(Recovered::NotTheMainKey), true),
        (Err("no".to_owned()), false),
    ] {
        let recovered = super::run_guarded_recover(tx.clone(), async { result }).await;
        assert_eq!(recovered, goes_on);
        assert!(matches!(rx.try_recv(), Ok(MatrixEvent::RecoverResult(_))));
    }
    super::run_guarded_fetching(tx.clone(), async {
        panic!("synthetic fetching panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::Devices(DevicesEvent::Fetching(
            Fetching::Failed(Some(_))
        )))
    ));

    super::run_guarded_report_content(tx, async {
        panic!("synthetic report_content panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::ReportResult(Err(_)))
    ));
}

#[tokio::test]
async fn respawned_token_saver_emits_session_saved_true_on_initial_good_save() {
    use std::sync::{Arc, Mutex};

    let (news, changes) = tokio::sync::broadcast::channel(4);
    let told = Arc::new(Mutex::new(Vec::new()));
    let told_clone = Arc::clone(&told);
    let saver = tokio::spawn(keep_tokens_saved_with_initial(
        changes,
        true,
        Unfenced::never(),
        || std::future::ready(TokensSave::Saved),
        move |saved| told_clone.lock().unwrap().push(saved),
        Duration::from_millis(20),
    ));
    tokio::time::timeout(Duration::from_secs(2), async {
        while told.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial good save on respawned saver must emit SessionSaved(true)");
    assert_eq!(*told.lock().unwrap(), vec![true]);
    drop(news);
    saver.await.unwrap();
}

#[tokio::test]
async fn error_backoff_refuses_collect_archive_with_typed_archived_error() {
    let (tx, mut rx) = unbounded_channel::<MatrixCmd>();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut search_history = false;
    tx.send(MatrixCmd::Collect(CollectCmd::Archive {
        request: 42,
        room_id: "!a:x".to_owned(),
        span: crate::collect::Span::Everything,
        to: crate::files::SaveTo::Download,
        room_name: "Room A".to_owned(),
        file_name: "room-a.md".to_owned(),
    }))
    .unwrap();
    tx.send(MatrixCmd::Shutdown).unwrap();

    let action = wait_session_error_retry(
        &mut rx,
        &mut search_history,
        &events_tx,
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(action, ErrorRetryAction::Shutdown);
    assert!(matches!(
        events_rx.try_recv(),
        Ok(MatrixEvent::Collect(CollectEvent::Archived {
            request: 42,
            result: Err(_),
        }))
    ));
}

/// Verifies that a genuine panic unwind drops `SyncStopGuard` and stops `SyncService`
/// so the `Client` reference count drops to zero. Paired with
/// `worker_unwind_with_real_sync_service_stops_sync_and_drops_client` (which cancels
/// `run_session` directly, dropping all `run_session` locals in the same order),
/// this covers both real panic unwinding of the stop guard and `run_session` teardown.
#[tokio::test]
async fn run_session_panic_unwind_stops_sync_and_drops_client() {
    let client = left::testing::Server {
        hold_sliding_sync: true,
        ..Default::default()
    }
    .client()
    .await;
    let slot = ActiveClientSlot::default();
    slot.set(&client);
    let sync = std::sync::Arc::new(
        SyncService::builder(client.clone())
            .build()
            .await
            .expect("build SyncService against sliding-sync stand-in"),
    );
    sync.start().await;
    let mut state_stream = sync.state();
    let running = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                state_stream.get(),
                matrix_sdk_ui::sync_service::State::Running
            ) {
                return true;
            }
            if state_stream.next().await.is_none() {
                return false;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        running,
        "SyncService must reach State::Running before panic"
    );
    drop(state_stream);
    drop(client);

    let guard_handle = rt::spawn(async move {
        let _stop_guard = SyncStopGuard::new(sync, SyncStarted::now());
        panic!("synthetic mid-session panic unwind");
    });
    let join_err = guard_handle
        .await
        .expect_err("task must unwind via real panic");
    assert!(join_err.is_panic(), "must be a real panic, not an abort");

    assert!(
        slot.wait_until_dropped(Duration::from_secs(4)).await,
        "SyncStopGuard unwind drop must stop SyncService and drop Client"
    );
}

#[tokio::test]
async fn run_active_session_emits_worker_needs_restart_when_client_outlives_fence() {
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    // Hold a strong clone outside `ActiveSession` so the drop fence times out.
    let _pinned = client.clone();

    let (_cmd_tx, cmd_rx) = unbounded_channel();
    let (events_tx, mut events_rx) = crate::matrix::matrix_event_channel();
    let nowhere = std::env::temp_dir().join("matrix-rat-active-session-fence");
    let mut worker = Worker {
        paths: Paths {
            config_dir: nowhere.join("config"),
            data_dir: nowhere.join("data"),
            log_dir: nowhere.join("log"),
            runtime_dir: nowhere.join("run"),
            profile: "test-active-session-fence".into(),
        },
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: cmd_rx,
        events: events_tx,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: ActiveClientSlot::default(),
    };
    let active = session::ActiveSession {
        client,
        target: ReauthTarget {
            homeserver: "http://127.0.0.1:1".to_owned(),
            user_id: "@alice:example.org".to_owned(),
            device_id: "DEV".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        passphrase: String::new(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    let mut pending = None;
    let keep_running = worker
        .run_active_session_with_delays(
            active,
            None,
            &mut pending,
            Duration::from_millis(20),
            Duration::from_millis(60),
        )
        .await;
    assert!(
        !keep_running,
        "run_active_session must stop worker when old Client outlives fence"
    );
    let mut saw_restarting = false;
    let mut saw_needs_restart = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(ev, MatrixEvent::SessionRestarting) {
            saw_restarting = true;
        }
        if matches!(ev, MatrixEvent::WorkerNeedsRestart) {
            saw_needs_restart = true;
        }
    }
    assert!(saw_restarting, "expected SessionRestarting before retry");
    assert!(
        saw_needs_restart,
        "expected WorkerNeedsRestart when Client stayed alive past fence"
    );
}

/// The room whose message [`an_indexed_session`] indexed, and a word of it.
const INDEXED_ROOM: &str = "!indexed:localhost";
const INDEXED_WORD: &str = "mooncake";

/// A session of a fake server, in a profile of its own under `root`, whose client
/// synced a room with a message and indexed it; the server goes with it.
async fn an_indexed_session(
    root: &std::path::Path,
) -> (super::spaces::fake::Server, Paths, session::ActiveSession) {
    use super::spaces::fake;
    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    let said = serde_json::json!({
        "type": "m.room.message",
        "content": { "msgtype": "m.text", "body": format!("a {INDEXED_WORD} for everyone") },
        "sender": "@bob:localhost",
        "event_id": "$said",
        "origin_server_ts": 1_700_000_000_000_u64,
    });
    let mut room = fake::joined(false, vec![]);
    room["timeline"] = serde_json::json!({ "events": [said], "limited": false });
    let server = fake::Server::start(serde_json::json!({ "join": { INDEXED_ROOM: room } })).await;
    let _ = std::fs::remove_dir_all(root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "test".into(),
    };
    paths.create_dirs().unwrap();
    let client = session::offline_client(&paths, &server.url, "a passphrase", false)
        .await
        .unwrap();
    client
        .restore_session(matrix_sdk::AuthSession::Matrix(MatrixSession {
            meta: matrix_sdk::SessionMeta {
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
    client
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while found_in_index(&client).await == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the index never found it");
    let active = session::ActiveSession {
        target: ReauthTarget {
            homeserver: server.url.clone(),
            user_id: fake::ME.to_owned(),
            device_id: "FAKE".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        client,
        passphrase: "a passphrase".to_owned(),
        in_keyring: false,
        keyring_profile: None,
        crypto: Default::default(),
    };
    (server, paths, active)
}

/// How many messages a search of [`INDEXED_ROOM`]'s index finds.
async fn found_in_index(client: &Client) -> usize {
    let room = client
        .get_room(INDEXED_ROOM.try_into().unwrap())
        .expect("the room");
    room.search(INDEXED_WORD, 10, None)
        .await
        .map_or(0, |result| result.total_count)
}

/// Whether the search index of `paths` is closed and its room's folder gone.
async fn assert_index_closed_and_gone(paths: &Paths, held: &Client) {
    assert_eq!(
        found_in_index(held).await,
        0,
        "the room's index is still open"
    );
    assert!(!paths.search_dir().join(INDEXED_ROOM).exists());
    match session::store_open_below(paths.search_dir()).await {
        Some(open) => assert!(!open, "a file of the index is still open"),
        None => eprintln!("skipped: without /proc what is open cannot be told"),
    }
}

/// A logout during the drop fence of a restart, while the SDK's own tasks still hold
/// the client of the session that failed (`end_session` closed its stores, not its
/// search index): before the logout deletes the folders, the index of the room the
/// client opened is closed through that hold, and no file of the index is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_during_the_drop_fence_closes_the_held_search_index_first() {
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-fence-logout-index-{}",
        std::process::id()
    ));
    let (_server, paths, active) = an_indexed_session(&root).await;

    // The session failed and `end_session` closed it, while a task holds the client.
    let held = active.client.clone();
    let weak_client = active.client.downgrade();
    session::close(&paths, active).await;
    close_held_index_for_good(&paths, &weak_client, Duration::from_millis(100)).await;

    assert_index_closed_and_gone(&paths, &held).await;
    drop(held);
    let _ = std::fs::remove_dir_all(&root);
}

/// "Log out" on the re-authenticate form after a soft logout, while the SDK's own
/// tasks still hold the client of the session that ended (closed, not for good):
/// before the logout deletes the folders, the index of the room the client opened is
/// closed through that hold, and no file of the index is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_after_a_soft_logout_closes_the_held_search_index_first() {
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-soft-logout-index-{}",
        std::process::id()
    ));
    let (_server, paths, active) = an_indexed_session(&root).await;
    let held = active.client.clone();
    let (commands, command_rx) = unbounded_channel();
    let (events, mut events_rx) = crate::matrix::matrix_event_channel();
    let mut worker = Worker {
        paths: paths.clone(),
        options: WorkerOptions::app(SecretStoreMode::File, false),
        commands: command_rx,
        events,
        fenced: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fence_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        fence_is_up: tokio::sync::watch::Sender::new(false),
        ended: Ended::default(),
        client_slot: ActiveClientSlot::default(),
    };

    // The server ended the session softly; the form waits.
    let (pending, marked) = worker
        .end_soft_logout(active, &left::LeftRooms::default())
        .await;
    assert!(marked, "its store gives its drafts");
    let PendingAuth::Reauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        held: weak_client,
        ..
    } = pending
    else {
        panic!("the re-authenticate form must wait");
    };
    commands.send(MatrixCmd::Logout).unwrap();
    commands.send(MatrixCmd::Shutdown).unwrap();
    let next = worker
        .wait_for_login(
            Some((target, passphrase, in_keyring, keyring_profile)),
            weak_client,
            None,
            None,
        )
        .await;
    assert!(next.is_none());
    let mut logged_out = false;
    while let Ok(event) = events_rx.try_recv() {
        logged_out |= matches!(event, MatrixEvent::LoggedOut);
    }
    assert!(logged_out);

    assert_index_closed_and_gone(&paths, &held).await;
    drop(held);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn offline_client_tracked_registers_client_in_slot_immediately() {
    let dir = std::env::temp_dir().join(format!("matrix-rat-tracked-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let paths = Paths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        log_dir: dir.join("log"),
        runtime_dir: dir.join("run"),
        profile: "test-tracked-slot".into(),
    };
    paths.create_dirs().unwrap();
    let slot = ActiveClientSlot::default();
    assert!(!slot.is_alive());
    let (client, crypto) = session::offline_client_tracked(
        &paths,
        "http://127.0.0.1:1",
        "test-secret",
        false,
        Some(&slot),
    )
    .await
    .unwrap();
    assert!(
        slot.is_alive(),
        "offline_client_tracked must register Client immediately after build"
    );
    assert!(crypto.is_open());
    drop(client);
    assert!(!slot.is_alive());
    assert!(
        !crypto.is_open(),
        "the way to the crypto store held it open"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_room_list_is_taken_in_with_the_session_loop_s_own_waker_only() {
    // In a task of its own, as the session loop runs: the waker `block_on` polls with
    // can, in an optimised build, carry another copy of its vtable than its clones, and
    // then does not `will_wake` them although it is the same waker.
    let chained = tokio::spawn(async {
        // Keeps the wakers it waits with as the SDK's room list does (`async_cell`).
        let mut stream = crate::wakers::testing::Chains::default();
        for round in 0..50 {
            // A turn of the session loop for something else: the room list has nothing.
            tokio::select! {
                biased;
                Some(_) = stream.next() => panic!("nothing was ready"),
                () = std::future::ready(()) => {}
            }
            // Then two batches at once: one waited for, the other taken in with it, as
            // the session loop does.
            stream.give(&[round, round + 1000]);
            assert!(stream.next().await.is_some());
            while let Some(Some(_)) = crate::wakers::next_now(std::pin::Pin::new(&mut stream)).await
            {
            }
            assert!(stream.is_empty());
        }
        stream.chained()
    })
    .await
    .expect("the loop ran to its end");
    assert_eq!(
        chained, 0,
        "the room list was polled with a waker that is not the loop's"
    );
}

const TURNS: usize = 50;

/// The session loop's states (the sync's, the room list's, recovery's) keep no waker
/// for the loop's turns for other things.
#[tokio::test(flavor = "multi_thread")]
async fn a_state_of_the_sdk_keeps_no_waker_for_turns_of_the_loop_it_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = left::testing::Server::default().client().await;
    let sync = SyncService::builder(client.clone()).build().await.unwrap();

    // As the SDK hands it out (eyeball's `Subscriber`): a waker more on every turn
    // while the state stays as it is. Not started, the sync stays idle.
    let mut bare = sync.state();
    let kept = kept_over_turns(&mut bare, TURNS);
    assert!(kept >= TURNS, "the state kept {kept} wakers");

    // As the session loop has them: the wrapper keeps the loop's waker once, the
    // state one of the wrapper's (recovery's state may change meanwhile, which lets
    // go of what it kept).
    let mut state = sync_states(&sync);
    assert_eq!(kept_over_turns(&mut state, TURNS), 0);
    assert!(state.kept() <= 1, "the state kept {} wakers", state.kept());
    let mut list = list_states(&sync);
    assert_eq!(kept_over_turns(&mut list, TURNS), 0);
    assert!(
        list.kept() <= 1,
        "the room list's state kept {} wakers",
        list.kept()
    );
    let mut recovery = verify::recovery_states(&client.encryption());
    assert_eq!(kept_over_turns(&mut recovery, TURNS), 0);
    assert!(
        recovery.kept() <= 1,
        "recovery's state kept {} wakers",
        recovery.kept()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_room_list_keeps_no_waker_for_turns_of_the_loop_it_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = left::testing::Server {
        joined: vec!["!a:localhost"],
        ..Default::default()
    }
    .client()
    .await;
    let sync = SyncService::builder(client.clone()).build().await.unwrap();
    let room_list = sync.room_list_service().all_rooms().await.unwrap();

    // As the SDK hands it out, its controller kept: its page size (eyeball's
    // `Subscriber`, polled on every poll of the list) keeps a waker more on every turn.
    let (bare, controller) = room_list.entries_with_dynamic_adapters(ROOM_PAGE);
    controller.set_filter(Box::new(new_filter_non_left()));
    let mut bare = Box::pin(bare);
    let kept = kept_over_turns(&mut bare, TURNS);
    assert!(kept >= TURNS - 5, "the room list kept {kept} wakers");

    // As the session loop has it.
    let mut entries = room_list_entries(&room_list);
    assert_eq!(kept_over_turns(&mut entries, TURNS), 0);
    let settled = entries.kept();
    assert_eq!(kept_over_turns(&mut entries, TURNS), 0);
    // A stray wake would let the list be polled once more (and keep one more).
    assert!(
        entries.kept() <= settled + 2,
        "the room list kept {} wakers, {settled} after its first turns",
        entries.kept()
    );
    assert!(
        settled < TURNS / 2,
        "the room list kept {settled} wakers over its first turns"
    );
    drop(controller);
}

/// Nor for the batches it brings: each wakes it, and each poll of the list polls its
/// page size, which kept a waker each time while its controller was there (it never
/// changes), for the whole session.
#[tokio::test(flavor = "multi_thread")]
async fn the_room_list_keeps_no_waker_for_the_batches_it_brings() {
    const BATCHES: usize = 20;

    let client = left::testing::Server {
        joined: vec!["!a:localhost"],
        ..Default::default()
    }
    .client()
    .await;
    let sync = SyncService::builder(client.clone()).build().await.unwrap();
    let room_list = sync.room_list_service().all_rooms().await.unwrap();
    let mut entries = room_list_entries(&room_list);
    // As the session loop takes them in: one waited for, then what is ready with it.
    async fn batch<S: futures::Stream + Unpin>(entries: &mut S) {
        let first = rt::timeout(Duration::from_secs(10), entries.next()).await;
        assert!(matches!(first, Ok(Some(_))), "a batch came");
        while let Some(Some(_)) = crate::wakers::next_now(std::pin::Pin::new(&mut *entries)).await {
        }
    }
    // The rooms as they are.
    batch(&mut entries).await;
    let settled = entries.kept();
    for n in 0..BATCHES {
        let room = format!("!r{n}:localhost");
        let room = matrix_sdk::ruma::RoomId::parse(room.as_str()).unwrap();
        client.join_room_by_id(&room).await.unwrap();
        batch(&mut entries).await;
    }
    assert!(
        entries.kept() <= settled + 2,
        "the room list kept {} wakers after {BATCHES} batches, {settled} after its first",
        entries.kept()
    );
}

/// The order of the room list in a second session with a kept store, after a message
/// came for the room at the bottom, its latest message shown or not (`previews`; in
/// the first session they are on): the ids, top first.
async fn order_after_a_message(previews: bool) -> Vec<String> {
    use super::spaces::fake;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let said = |id: &str, at: u64, body: &str| {
        json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": "@bob:localhost",
            "origin_server_ts": at,
            "content": { "msgtype": "m.text", "body": body },
        })
    };
    // `stamp` is the room's place in the server's order.
    let room = |name: &str, stamp: u64, message: Value| {
        json!({
            "name": name,
            "initial": true,
            "bump_stamp": stamp,
            "required_state": [
                fake::state("m.room.create", "", json!({ "creator": fake::ME })),
                fake::state("m.room.member", fake::ME, json!({ "membership": "join" })),
            ],
            "timeline": [message],
        })
    };
    let news = Arc::new(AtomicBool::new(false));
    let sync = fake::syncing({
        let news = news.clone();
        move |answer| match answer {
            0 => Some(json!({
                "!top:localhost": room("Top", 200, said("$top", 2_000, "later")),
                "!low:localhost": room("Low", 100, said("$low", 1_000, "long ago")),
            })),
            1 if news.load(Ordering::SeqCst) => Some(json!({ "!low:localhost": {
                "bump_stamp": 300,
                "timeline": [said("$news", 3_000, "news")],
            } })),
            _ => None,
        }
    });
    let server = fake::Server::answering(json!({}), Box::new(sync)).await;
    let root = std::env::temp_dir().join(format!(
        "matrix-rat-order-{previews}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "order".into(),
    };
    paths.create_dirs().unwrap();
    // Reads on until the list is as `wanted`, for some seconds; answers with the last.
    async fn list_until(
        events: &mut MatrixEventRx,
        wanted: impl Fn(&[RoomSummary]) -> bool,
    ) -> Vec<RoomSummary> {
        let mut last = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(8), async {
            while !wanted(&last) {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    MatrixEvent::Rooms(rooms) => last = rooms,
                    _ => {}
                }
            }
        })
        .await;
        last
    }
    async fn logged_in(events: &mut MatrixEventRx) {
        let there = async {
            while !matches!(
                events.recv().await.expect("worker stopped"),
                MatrixEvent::LoggedIn { .. }
            ) {}
        };
        let there = tokio::time::timeout(Duration::from_secs(15), there).await;
        there.expect("logged in");
    }
    let ids = |rooms: &[RoomSummary]| -> Vec<String> {
        rooms.iter().map(|room| room.id.clone()).collect()
    };

    // The first session, with previews: each room gets its latest message.
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    handle.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    logged_in(&mut events).await;
    handle.send(MatrixCmd::Previews(true));
    let first = list_until(&mut events, |rooms| {
        rooms.len() == 2 && rooms.iter().all(|room| room.preview.is_some())
    })
    .await;
    assert!(first.iter().all(|room| room.preview.is_some()));
    assert_eq!(ids(&first), ["!top:localhost", "!low:localhost"]);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    // The second one: the message has come meanwhile.
    news.store(true, Ordering::SeqCst);
    let (handle, mut events) =
        spawn_with(paths.clone(), WorkerOptions::agent(SecretStoreMode::File));
    logged_in(&mut events).await;
    handle.send(MatrixCmd::Previews(previews));
    let last = list_until(&mut events, |rooms| {
        rooms
            .first()
            .is_some_and(|room| room.id == "!low:localhost")
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
    let shown = last.iter().any(|room| room.preview.is_some());
    assert!(previews || !shown, "no line is made while they are off");
    ids(&last)
}

/// The SDK sorts the room list by the time of each room's latest message. It keeps that
/// time with the room, and goes on with it only for rooms that are followed. Without
/// previews nobody here asks for that: the SDK's sync does, for each room it brings news
/// of. Should it stop to, the room would keep its old place, with a time from when the
/// previews were on.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_with_a_new_message_moves_up_with_previews_and_without_them() {
    for previews in [true, false] {
        assert_eq!(
            order_after_a_message(previews).await,
            ["!low:localhost", "!top:localhost"],
            "previews: {previews}"
        );
    }
}
