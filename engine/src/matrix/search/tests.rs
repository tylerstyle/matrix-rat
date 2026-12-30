use std::time::Duration;

use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

use matrix_sdk::deserialized_responses::{
    UnableToDecryptInfo, UnableToDecryptReason, UnsignedDecryptionResult,
};

use super::testing::Came::{Encrypted, InTheClear};
use super::testing::{edit, encryption, event, keep, message, text, with_edit_along};
use super::*;
use crate::matrix::left::testing::{BOB, Server};
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixCmd, MatrixHandle, spawn};
use crate::model::MsgKind;
use matrix_sdk::ruma::room_id;

#[tokio::test]
async fn a_room_left_here_gives_no_search_hits_and_loses_its_index() {
    let (kept, gone) = (room_id!("!kept:localhost"), room_id!("!gone:localhost"));
    let client = Server {
        joined: vec![kept.as_str(), gone.as_str()],
        event: Some(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$hello:localhost",
            "room_id": gone.as_str(),
            "sender": BOB,
            "origin_server_ts": 1_000,
            "content": { "msgtype": "m.text", "body": "hello there" }
        })),
        ..Server::default()
    }
    .client()
    .await;
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();
    let hit = async |left: &LeftRooms| {
        resolve_hit(
            &client,
            &ignored,
            left,
            &gone.to_owned(),
            <&EventId>::try_from("$hello:localhost").unwrap(),
            "hello",
            &crate::time::Zone::Local.now(),
            &mut HashMap::new(),
            &mut HashMap::new(),
        )
        .await
    };
    assert!(hit(&left).await.is_some());
    let both = joined_room_ids(&client, &left);
    assert!(both.contains(kept.as_str()) && both.contains(gone.as_str()));
    left.mark(gone);
    assert!(hit(&left).await.is_none());
    let joined = joined_room_ids(&client, &left);
    assert!(joined.contains(kept.as_str()) && !joined.contains(gone.as_str()));
}
use crate::paths::Paths;

/// What `message` says with `edits` in the cache.
fn says(message: &TimelineEvent, edits: &[TimelineEvent]) -> String {
    extract_event_text(message, edits).unwrap()
}

#[test]
fn an_encrypted_message_is_changed_by_an_encrypted_edit_only() {
    let sent = message("$1", text("as sent"));
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    for (came, edit_came, wanted) in [
        (Encrypted, Encrypted, "as edited"),
        (Encrypted, InTheClear, "as sent"),
        (InTheClear, InTheClear, "as edited"),
        // The room was made an encrypted one in between.
        (InTheClear, Encrypted, "as edited"),
    ] {
        let kept = [event(&edited, edit_came)];
        assert_eq!(
            says(&event(&sent, came), &kept),
            wanted,
            "{came:?}, the edit {edit_came:?}"
        );
    }
}

/// The same for an edit that the server sends along with the message.
#[test]
fn an_edit_sent_along_with_an_encrypted_message_counts_if_it_was_decrypted_with_it() {
    let sent = message("$1", text("as sent"));
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    let along = |came, edit_came| {
        says(
            &with_edit_along(sent.clone(), came, &edited, edit_came),
            &[],
        )
    };
    let decrypted = UnsignedDecryptionResult::Decrypted(encryption().into());
    assert_eq!(along(Encrypted, Some(decrypted)), "as edited");
    assert_eq!(along(Encrypted, None), "as sent");
    assert_eq!(along(InTheClear, None), "as edited");
    // How it came cannot be told.
    let locked = UnsignedDecryptionResult::UnableToDecrypt(UnableToDecryptInfo {
        session_id: None,
        reason: UnableToDecryptReason::Unknown,
    });
    assert_eq!(along(Encrypted, Some(locked)), "as sent");
    // One of another message, or by somebody else.
    for (key, value) in [("sender", BOB), ("event_id", "$other")] {
        let mut edited = edited.clone();
        if key == "sender" {
            edited[key] = value.into();
        } else {
            edited["content"]["m.relates_to"][key] = value.into();
        }
        let message = with_edit_along(sent.clone(), InTheClear, &edited, None);
        assert_eq!(says(&message, &[]), "as sent", "{key}");
    }
}

#[test]
fn an_edit_by_somebody_else_or_of_something_else_or_of_an_edit_changes_nothing() {
    let sent = event(&message("$1", text("as sent")), InTheClear);
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    let mut by_bob = edited.clone();
    by_bob["sender"] = BOB.into();
    let of_another = edit("$2", "$other", 2_000, text("as edited"));
    for other in [by_bob, of_another] {
        assert_eq!(says(&sent, &[event(&other, InTheClear)]), "as sent");
    }
    let edited_again = edit("$3", "$2", 3_000, text("once more"));
    assert_eq!(
        says(
            &event(&edited, InTheClear),
            &[event(&edited_again, InTheClear)]
        ),
        "* as edited"
    );
}

#[test]
fn the_newest_edit_that_counts_is_shown_whatever_came_after_it() {
    let sent = message("$1", text("as sent"));
    let first = edit("$2", "$1", 2_000, text("first"));
    let second = edit("$3", "$1", 3_000, text("second"));
    let third = edit("$4", "$1", 4_000, text("third"));
    let message = event(&sent, Encrypted);
    let (first, second) = (event(&first, Encrypted), event(&second, Encrypted));
    let in_the_clear = event(&third, InTheClear);
    for edits in [
        [first.clone(), second.clone(), in_the_clear.clone()],
        [in_the_clear.clone(), second.clone(), first.clone()],
    ] {
        assert_eq!(says(&message, &edits), "second");
    }
    // From the same moment: the later in the list, which has them as the timeline does.
    let as_well = event(&edit("$5", "$1", 3_000, text("as well")), Encrypted);
    let edits = [second.clone(), as_well.clone(), in_the_clear.clone()];
    assert_eq!(says(&message, &edits), "as well");
    assert_eq!(says(&message, &[as_well, second]), "second");
    // None that is kept counts: the one sent along does.
    let decrypted = UnsignedDecryptionResult::Decrypted(encryption().into());
    let along = edit("$2", "$1", 2_000, text("first"));
    let message = with_edit_along(sent, Encrypted, &along, Some(decrypted));
    assert_eq!(says(&message, &[in_the_clear]), "first");
}

/// A hit says what the timeline shows, found by the message or by its edit.
#[tokio::test]
async fn a_search_hit_says_what_the_edits_that_count_make_of_a_message() {
    let server = fake::Server::start(serde_json::json!({ "join": {
        "!sealed:localhost": fake::joined(false, vec![]),
        "!open:localhost": fake::joined(false, vec![]),
    } }))
    .await;
    let client = fake::client(&server).await;
    let sent = message("$1", text("words as sent"));
    let in_the_clear = edit("$2", "$1", 3_000, text("words in the clear"));
    let edited = edit("$3", "$1", 2_000, text("words as edited"));
    let (_, ignored) = watch::channel(IgnoredSet::default());
    let left = LeftRooms::default();
    let hit = async |room: &Room, id: &str| {
        let hit = resolve_hit(
            &client,
            &ignored,
            &left,
            &room.room_id().to_owned(),
            <&EventId>::try_from(id).unwrap(),
            "words",
            &crate::time::Zone::Local.now(),
            &mut HashMap::new(),
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        (hit.event_id, hit.snippet)
    };
    let is = |snippet: &str| ("$1".to_owned(), snippet.to_owned());

    let sealed = client.get_room(room_id!("!sealed:localhost")).unwrap();
    let kept = [event(&sent, Encrypted), event(&in_the_clear, InTheClear)];
    keep(&sealed, &kept).await;
    for id in ["$1", "$2"] {
        assert_eq!(hit(&sealed, id).await, is("words as sent"), "{id}");
    }
    keep(&sealed, &[event(&edited, Encrypted)]).await;
    for id in ["$1", "$2", "$3"] {
        assert_eq!(hit(&sealed, id).await, is("words as edited"), "{id}");
    }

    let open = client.get_room(room_id!("!open:localhost")).unwrap();
    let kept = [event(&sent, InTheClear), event(&in_the_clear, InTheClear)];
    keep(&open, &kept).await;
    for id in ["$1", "$2"] {
        assert_eq!(hit(&open, id).await, is("words in the clear"), "{id}");
    }
}

#[test]
fn sanitize_query_handles_syntax_characters() {
    assert_eq!(
        sanitize_query("http://example.com:8080/chat"),
        "http example.com 8080 chat"
    );
    assert_eq!(sanitize_query("\"unclosed (paren"), "unclosed paren");
    assert_eq!(sanitize_query(":::"), "");
}

#[test]
fn window_snippet_centers_far_match() {
    let pad = "word ".repeat(120);
    let text = format!("{pad}needle_here trailing");
    let snippet = window_snippet(&text, "needle_here");
    assert!(snippet.contains("needle_here"), "{snippet}");
    assert!(snippet.starts_with('…'), "{snippet}");
    assert!(snippet.graphemes(true).count() <= MAX_SNIPPET_CHARS + 2);
}

#[test]
fn search_hit_debug_redacts_content() {
    let hit = SearchHit {
        room_id: "!room:example.org".into(),
        event_id: "$ev1:example.org".into(),
        thread_root: Some("$root:example.org".into()),
        room_name: "Top Secret Room".into(),
        sender: "Secret Sender".into(),
        date: "Today".into(),
        snippet: "private message body".into(),
    };
    let dbg = format!("{hit:?}");
    assert!(!dbg.contains("Top Secret Room"));
    assert!(!dbg.contains("Secret Sender"));
    assert!(!dbg.contains("private message body"));
    assert!(!dbg.contains("example.org"), "{dbg}");
    assert_eq!(dbg, "SearchHit(thread: true)");

    let cmd = MatrixCmd::SearchMessages {
        generation: 7,
        query: "secret query text".into(),
    };
    let cmd_dbg = format!("{cmd:?}");
    assert!(!cmd_dbg.contains("secret query text"), "{cmd_dbg}");

    let ev = MatrixEvent::SearchResults {
        generation: 7,
        hits: vec![hit],
        done: true,
        note: Some("note detail".into()),
    };
    let ev_dbg = format!("{ev:?}");
    assert!(!ev_dbg.contains("private message body"), "{ev_dbg}");
    assert!(!ev_dbg.contains("note detail"), "{ev_dbg}");
}

#[test]
fn extract_thread_root_and_replacement_target_parse_relations() {
    let make = |raw: serde_json::Value| {
        let raw_ev: matrix_sdk::ruma::serde::Raw<AnySyncTimelineEvent> =
            serde_json::from_value(raw).expect("valid raw timeline event");
        TimelineEvent::from_plaintext(raw_ev)
    };

    let plain = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$plain:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1000,
        "content": { "msgtype": "m.text", "body": "hi" }
    }));
    assert_eq!(extract_thread_root(&plain), None);
    assert_eq!(replacement_target(&plain), None);

    let reply_only = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$reply:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1001,
        "content": {
            "msgtype": "m.text",
            "body": "reply",
            "m.relates_to": { "m.in_reply_to": { "event_id": "$root:example.org" } }
        }
    }));
    assert_eq!(extract_thread_root(&reply_only), None);

    let threaded = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$thr:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1002,
        "content": {
            "msgtype": "m.text",
            "body": "in thread",
            "m.relates_to": {
                "rel_type": "m.thread",
                "event_id": "$root:example.org",
                "m.in_reply_to": { "event_id": "$root:example.org" },
                "is_falling_back": true
            }
        }
    }));
    assert_eq!(
        extract_thread_root(&threaded).as_deref(),
        Some("$root:example.org")
    );

    let edited = make(serde_json::json!({
        "type": "m.room.message",
        "event_id": "$edit:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1003,
        "content": {
            "msgtype": "m.text",
            "body": "* edited",
            "m.new_content": { "msgtype": "m.text", "body": "edited" },
            "m.relates_to": {
                "rel_type": "m.replace",
                "event_id": "$thr:example.org"
            }
        }
    }));
    assert_eq!(
        replacement_target(&edited).as_ref().map(|id| id.as_str()),
        Some("$thr:example.org")
    );

    let threaded_sticker = make(serde_json::json!({
        "type": "m.sticker",
        "event_id": "$stk:example.org",
        "sender": "@alice:example.org",
        "origin_server_ts": 1004,
        "content": {
            "body": "wave",
            "url": "mxc://example.org/abc",
            "info": {},
            "m.relates_to": {
                "rel_type": "m.thread",
                "event_id": "$root2:example.org"
            }
        }
    }));
    assert_eq!(
        extract_thread_root(&threaded_sticker).as_deref(),
        Some("$root2:example.org")
    );
}

#[test]
fn prune_search_dir_removes_only_non_joined_room_dirs() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-prune-search-{}",
        crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let kept_dir = dir.join("!joined:example.org");
    let left_dir = dir.join("!left:example.org");
    let other_dir = dir.join("not-a-room-id");
    let stray_file = dir.join("!strayfile:example.org");
    std::fs::create_dir_all(&kept_dir).unwrap();
    std::fs::create_dir_all(&left_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(left_dir.join("seg"), b"data").unwrap();
    std::fs::write(&stray_file, b"keep").unwrap();

    let joined = HashSet::from(["!joined:example.org".to_owned()]);
    prune_search_dir(&dir, &joined);

    assert!(kept_dir.exists(), "joined room index must remain");
    assert!(!left_dir.exists(), "left room index must be pruned");
    assert!(other_dir.exists(), "non-room directory must not be touched");
    assert!(
        stray_file.exists(),
        "non-directory files must not be removed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn walk_contains(dir: &std::path::Path, needle: &[u8]) -> Option<std::path::PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = walk_contains(&path, needle) {
                return Some(found);
            }
        } else if let Ok(bytes) = std::fs::read(&path)
            && bytes.windows(needle.len()).any(|w| w == needle)
        {
            return Some(path);
        }
    }
    None
}

async fn run_search_cmd(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    generation: u64,
    query: &str,
) -> (Vec<SearchHit>, Option<String>) {
    handle.send(MatrixCmd::SearchMessages {
        generation,
        query: query.to_owned(),
    });
    let mut all = Vec::new();
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::SearchResults {
                    generation: got,
                    hits,
                    done,
                    note,
                } if got == generation => {
                    all.extend(hits);
                    if done {
                        return (all, note);
                    }
                }
                MatrixEvent::Error(err) | MatrixEvent::LoginFailed(err) => {
                    panic!("worker error during search: {err}");
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(15), wait)
        .await
        .expect("search timed out")
}

async fn poll_search_until(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    gen_counter: &mut u64,
    query: &str,
    what: &str,
    mut pred: impl FnMut(&[SearchHit]) -> bool,
) -> Vec<SearchHit> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        *gen_counter += 1;
        let (hits, _note) = run_search_cmd(handle, events, *gen_counter, query).await;
        if pred(&hits) {
            return hits;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for search condition: {what} (last hits: {hits:?})");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn register_account(homeserver: &str, name: &str, password: &str, token: &str) {
    use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
    let client = Client::builder()
        .homeserver_url(homeserver)
        .build()
        .await
        .expect("client");
    let mut request = RegisterRequest::new();
    request.username = Some(name.to_owned());
    request.password = Some(password.to_owned());
    request.inhibit_login = true;
    let session = match client.matrix_auth().register(request.clone()).await {
        Ok(_) => return,
        Err(err) => err
            .as_uiaa_response()
            .unwrap_or_else(|| panic!("registration failed: {err}"))
            .session
            .clone(),
    };
    let mut auth = RegistrationToken::new(token.to_owned());
    auth.session = session;
    request.auth = Some(AuthData::RegistrationToken(auth));
    client
        .matrix_auth()
        .register(request)
        .await
        .expect("registration with token");
}

/// STEP ZERO functional spike against a local homeserver (`--ignored --test-threads=1`):
/// verifies live plaintext + encrypted indexing with `Previews(false)`, back-pagination,
/// late decryption after verification/backup unlock, edits, redactions, restart
/// persistence, on-disk encryption, and logout cleanup.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn global_search_spike_encrypted_edits_redactions_and_restart() {
    use futures::pin_mut;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::encryption::verification::{SasState, VerificationRequestState};
    use matrix_sdk::ruma::api::client::uiaa::{MatrixUserIdentifier, Password, UserIdentifier};
    use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
    use tokio::sync::mpsc::unbounded_channel;

    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let token = std::env::var("MATRIX_RAT_TEST_REGISTRATION_TOKEN")
        .unwrap_or_else(|_| "devtoken".to_owned());
    let stamp = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let username = format!("ratsearch{stamp}");
    let password = format!("pw-{stamp}");
    register_account(&homeserver, &username, &password, &token).await;

    // Device A (plain SDK client): cross-signing + key backup + history before B exists.
    let a = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client A");
    a.matrix_auth()
        .login_username(&username, &password)
        .send()
        .await
        .expect("login A");
    a.sync_once(SyncSettings::default()).await.expect("sync A");
    if let Some(info) = a
        .encryption()
        .bootstrap_cross_signing(None)
        .await
        .err()
        .and_then(|e| e.as_uiaa_response().cloned())
    {
        let uid = a.user_id().expect("user_id").to_string();
        let mut uiaa = Password::new(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
            password.clone(),
        );
        uiaa.session = info.session;
        a.encryption()
            .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
            .await
            .expect("bootstrap cross-signing with password");
    }
    a.encryption()
        .recovery()
        .enable()
        .await
        .expect("recovery on A");

    // Room 1: plaintext with >25 old messages so initial sync misses the oldest one.
    let plain_room = a.create_room(CreateRoom::new()).await.expect("plain room");
    let plain_room_id = plain_room.room_id().to_string();
    let old_needle = format!("backpaginated_spike_{stamp}");
    plain_room
        .send(RoomMessageEventContent::text_plain(&old_needle))
        .await
        .expect("old plain");
    for i in 0..25 {
        plain_room
            .send(RoomMessageEventContent::text_plain(format!(
                "filler_plain_{i}_{stamp}"
            )))
            .await
            .expect("filler plain");
    }

    // Room 2: E2E encrypted room with a pre-B message stored in key backup (initially UTD for B).
    let mut create_enc = CreateRoom::new();
    create_enc.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let enc_room = a.create_room(create_enc).await.expect("enc room");
    let enc_room_id = enc_room.room_id().to_string();
    let utd_needle = format!("utd_unlock_spike_{stamp}");
    enc_room
        .send(RoomMessageEventContent::text_plain(&utd_needle))
        .await
        .expect("utd enc");
    let utd_thread_root_text = format!("utd_thread_root_spike_{stamp}");
    let utd_thread_reply_text = format!("utd_thread_reply_spike_{stamp}");
    let utd_thread_root_ev = enc_room
        .send(RoomMessageEventContent::text_plain(&utd_thread_root_text))
        .await
        .expect("utd thread root");
    let utd_thread_root_id = utd_thread_root_ev.response.event_id.to_string();
    let mut utd_thread_reply_content = RoomMessageEventContent::text_plain(&utd_thread_reply_text);
    utd_thread_reply_content.relates_to = Some(Relation::Thread(
        matrix_sdk::ruma::events::relation::Thread::plain(
            utd_thread_root_ev.response.event_id.clone(),
            utd_thread_root_ev.response.event_id.clone(),
        ),
    ));
    let utd_thread_reply_ev = enc_room
        .send(utd_thread_reply_content)
        .await
        .expect("utd thread reply");
    let utd_thread_reply_id = utd_thread_reply_ev.response.event_id.to_string();
    a.encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("backup steady state");

    // A stays online to answer SAS verification for B.
    let syncing_a = tokio::spawn({
        let a = a.clone();
        async move { a.sync(SyncSettings::default()).await }
    });
    let answering_a = tokio::spawn({
        let a = a.clone();
        async move {
            let (tx, mut rx) = unbounded_channel();
            a.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
                let tx = tx.clone();
                async move {
                    let _ = tx.send((ev.sender, ev.content.transaction_id.to_string()));
                }
            });
            let (user_id, flow_id) = rx.recv().await.expect("verification request");
            let req = a
                .encryption()
                .get_verification_request(&user_id, &flow_id)
                .await
                .expect("known request");
            let changes = req.changes();
            pin_mut!(changes);
            req.accept().await.expect("accept req");
            let sas = loop {
                if let VerificationRequestState::Transitioned { verification } = req.state()
                    && let Some(sas) = verification.sas()
                {
                    break sas;
                }
                changes.next().await.expect("req change");
            };
            let sas_changes = sas.changes();
            pin_mut!(sas_changes);
            sas.accept().await.expect("accept sas");
            loop {
                match sas.state() {
                    SasState::KeysExchanged { .. } => sas.confirm().await.expect("confirm sas"),
                    SasState::Done { .. } => return,
                    SasState::Cancelled(info) => panic!("A sas cancelled: {}", info.reason()),
                    _ => {}
                }
                sas_changes.next().await.expect("sas change");
            }
        }
    });

    // Device B (matrix-rat worker) with Previews(false).
    let root = std::env::temp_dir().join(format!("matrix-rat-search-spike-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "search-spike".into(),
    };
    paths.create_dirs().unwrap();
    let (b, mut events) = spawn(paths.clone());
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: username.clone(),
        password: password.clone().into(),
    });
    b.send(MatrixCmd::Previews(false));

    let mut search_gen = 0u64;
    // Wait until B sees both rooms and knows of device A.
    // Wait for A to also see B below before sending live encrypted messages.
    let (mut saw_plain, mut saw_enc, mut saw_a) = (false, false, false);
    tokio::time::timeout(Duration::from_secs(45), async {
        while !(saw_plain && saw_enc && saw_a) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Rooms(rooms) => {
                    saw_plain |= rooms.iter().any(|r| r.id == plain_room_id);
                    saw_enc |= rooms.iter().any(|r| r.id == enc_room_id);
                }
                MatrixEvent::Security(sec) => saw_a = sec.other_devices,
                MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for initial rooms");

    // Wait until A sees B's device so live E2E messages encrypt for B.
    tokio::time::timeout(Duration::from_secs(30), async {
        let uid = a.user_id().unwrap().to_owned();
        while a
            .encryption()
            .get_user_devices(&uid)
            .await
            .unwrap()
            .devices()
            .count()
            < 2
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("A never saw B");

    // 1. Live messages with Previews(false) in both plaintext and encrypted rooms.
    let live_plain = format!("live_plain_spike_{stamp}");
    let live_enc = format!("live_e2e_spike_{stamp}");
    let edit_before = format!("edit_before_spike_{stamp}");
    let edit_after = format!("edit_after_spike_{stamp}");
    let redact_needle = format!("redact_spike_{stamp}");
    let thread_root_text = format!("thread_root_spike_{stamp}");
    let thread_reply_text = format!("thread_reply_spike_{stamp}");

    plain_room
        .send(RoomMessageEventContent::text_plain(&live_plain))
        .await
        .expect("send live plain");
    enc_room
        .send(RoomMessageEventContent::text_plain(&live_enc))
        .await
        .expect("send live enc");
    let edited_ev = enc_room
        .send(RoomMessageEventContent::text_plain(&edit_before))
        .await
        .expect("send edit target");
    let thread_root_ev = enc_room
        .send(RoomMessageEventContent::text_plain(&thread_root_text))
        .await
        .expect("send thread root");
    let thread_root_id = thread_root_ev.response.event_id.to_string();
    let mut thread_reply_content = RoomMessageEventContent::text_plain(&thread_reply_text);
    thread_reply_content.relates_to = Some(Relation::Thread(
        matrix_sdk::ruma::events::relation::Thread::plain(
            thread_root_ev.response.event_id.clone(),
            thread_root_ev.response.event_id.clone(),
        ),
    ));
    let thread_reply_ev = enc_room
        .send(thread_reply_content)
        .await
        .expect("send thread reply");
    let thread_reply_id = thread_reply_ev.response.event_id.to_string();
    let red_ev = plain_room
        .send(RoomMessageEventContent::text_plain(&redact_needle))
        .await
        .expect("send redact target");

    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &live_plain,
        "live plain",
        |h| {
            h.iter()
                .any(|x| x.room_id == plain_room_id && x.snippet.contains(&live_plain))
        },
    )
    .await;
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &live_enc,
        "live enc",
        |h| {
            h.iter().any(|x| {
                x.room_id == enc_room_id && x.thread_root.is_none() && x.snippet.contains(&live_enc)
            })
        },
    )
    .await;
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &thread_reply_text,
        "encrypted thread reply",
        |h| {
            h.iter().any(|x| {
                x.room_id == enc_room_id
                    && x.event_id == thread_reply_id
                    && x.thread_root.as_deref() == Some(thread_root_id.as_str())
                    && x.snippet.contains(&thread_reply_text)
            })
        },
    )
    .await;
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &redact_needle,
        "redact target",
        |h| !h.is_empty(),
    )
    .await;

    // UTD messages should NOT be searchable while locked.
    search_gen += 1;
    let (utd_before, _) = run_search_cmd(&b, &mut events, search_gen, &utd_needle).await;
    assert!(
        utd_before.is_empty(),
        "locked UTD message must not match before verification: {utd_before:?}"
    );
    search_gen += 1;
    let (utd_reply_before, _) =
        run_search_cmd(&b, &mut events, search_gen, &utd_thread_reply_text).await;
    assert!(
        utd_reply_before.is_empty(),
        "locked UTD thread reply must not match before verification: {utd_reply_before:?}"
    );

    // 2. Back-pagination indexes older history in plain_room.
    // Confirm old_needle isn't in the initial sync window first.
    search_gen += 1;
    let (before_page, _) = run_search_cmd(&b, &mut events, search_gen, &old_needle).await;
    assert!(
        before_page.is_empty(),
        "old message beyond initial sync limit unexpectedly present before pagination"
    );
    b.send(MatrixCmd::OpenRoom {
        room_id: plain_room_id.clone(),
        generation: 10,
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut paginating = false;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline {
                    room_id,
                    reached_start,
                    messages,
                    ..
                } if room_id == plain_room_id => {
                    if messages.iter().any(|m| m.body.contains(&old_needle)) || reached_start {
                        break;
                    }
                    if !paginating {
                        paginating = true;
                        b.send(MatrixCmd::Paginate {
                            room_id: plain_room_id.clone(),
                            generation: 10,
                        });
                    }
                }
                MatrixEvent::Paginated {
                    generation: 10,
                    reached_start,
                } => {
                    if reached_start {
                        break;
                    }
                    paginating = false;
                    b.send(MatrixCmd::Paginate {
                        room_id: plain_room_id.clone(),
                        generation: 10,
                    });
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out paginating old plain message");
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &old_needle,
        "back-paginated",
        |h| {
            h.iter()
                .any(|x| x.room_id == plain_room_id && x.snippet.contains(&old_needle))
        },
    )
    .await;

    // 3. Edit updates index (old text gone, new text present + snippet updated).
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &edit_before,
        "edit before",
        |h| !h.is_empty(),
    )
    .await;
    let replacement = RoomMessageEventContent::text_plain(&edit_after).make_replacement(
        matrix_sdk::ruma::events::room::message::ReplacementMetadata::new(
            edited_ev.response.event_id.clone(),
            None,
        ),
    );
    enc_room.send(replacement).await.expect("send replacement");
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &edit_after,
        "edit after",
        |h| {
            h.iter()
                .any(|x| x.room_id == enc_room_id && x.snippet.contains(&edit_after))
        },
    )
    .await;
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &edit_before,
        "old edited text removed",
        |h| h.is_empty(),
    )
    .await;

    // 4. Redaction removes from index.
    plain_room
        .redact(&red_ev.response.event_id, None, None)
        .await
        .expect("redact");
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &redact_needle,
        "redacted text removed",
        |h| h.is_empty(),
    )
    .await;

    // 5. Open encrypted room, verify B with A -> backup unlocks -> late decryption indexes UTD.
    b.send(MatrixCmd::OpenRoom {
        room_id: enc_room_id.clone(),
        generation: 20,
    });
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let MatrixEvent::Timeline {
                room_id, messages, ..
            } = events.recv().await.expect("worker stopped")
                && room_id == enc_room_id
                && messages.iter().any(|m| m.kind == MsgKind::Undecryptable)
            {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for UTD in enc room");

    // Wait until A sees B's device before requesting SAS.
    tokio::time::timeout(Duration::from_secs(30), async {
        let uid = a.user_id().unwrap().to_owned();
        while a
            .encryption()
            .get_user_devices(&uid)
            .await
            .unwrap()
            .devices()
            .count()
            < 2
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("A never saw B");

    b.send(MatrixCmd::Verification(crate::matrix::VerifyCmd::Request));
    let (mut verified, mut backup_enabled, mut unlocked) = (false, false, false);
    tokio::time::timeout(Duration::from_secs(60), async {
        use crate::matrix::{BackupStatus, DeviceTrust, VerifyCmd, VerifyStage};
        let mut confirmed = false;
        while !(verified && backup_enabled && unlocked) {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Verification(u) => match u.stage {
                    VerifyStage::Requested => {
                        b.send(MatrixCmd::Verification(VerifyCmd::Answer {
                            flow: u.flow,
                            answer: crate::matrix::Answer::Accept,
                        }));
                    }
                    VerifyStage::Compare { .. } if !confirmed => {
                        confirmed = true;
                        b.send(MatrixCmd::Verification(VerifyCmd::Answer {
                            flow: u.flow,
                            answer: crate::matrix::Answer::Match,
                        }));
                    }
                    VerifyStage::Cancelled { reason } => panic!("B cancelled: {reason}"),
                    _ => {}
                },
                MatrixEvent::Security(s) => {
                    verified = s.device == DeviceTrust::Verified;
                    backup_enabled = s.backup == BackupStatus::Enabled;
                }
                MatrixEvent::Timeline {
                    room_id, messages, ..
                } if room_id == enc_room_id => {
                    unlocked = messages
                        .iter()
                        .any(|m| m.body == utd_needle && m.kind != MsgKind::Undecryptable);
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out verifying & decrypting UTD");
    tokio::time::timeout(Duration::from_secs(10), answering_a)
        .await
        .expect("A answer timeout")
        .expect("A answer join");

    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &utd_needle,
        "late decrypted UTD",
        |h| {
            h.iter()
                .any(|x| x.room_id == enc_room_id && x.snippet.contains(&utd_needle))
        },
    )
    .await;
    poll_search_until(
        &b,
        &mut events,
        &mut search_gen,
        &utd_thread_reply_text,
        "late decrypted UTD thread reply",
        |h| {
            h.iter().any(|x| {
                x.room_id == enc_room_id
                    && x.event_id == utd_thread_reply_id
                    && x.thread_root.as_deref() == Some(utd_thread_root_id.as_str())
                    && x.snippet.contains(&utd_thread_reply_text)
            })
        },
    )
    .await;

    // 6. On-disk search index files contain no plaintext needles.
    for needle in [
        &live_plain,
        &live_enc,
        &old_needle,
        &utd_needle,
        &utd_thread_reply_text,
        &edit_after,
        &thread_reply_text,
    ] {
        if let Some(leaked) = walk_contains(&paths.search_dir(), needle.as_bytes()) {
            panic!(
                "plaintext search term leaked to disk in {}",
                leaked.display()
            );
        }
    }

    // 7. Shutdown and restart: persisted encrypted index reopens with offline_client.
    b.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}

    let (b2, mut events2) = spawn(paths.clone());
    let mut gen2 = 0u64;
    tokio::time::timeout(Duration::from_secs(30), async {
        let (mut p, mut e) = (false, false);
        while !(p && e) {
            if let MatrixEvent::Rooms(rooms) = events2.recv().await.expect("worker2 stopped") {
                p |= rooms.iter().any(|r| r.id == plain_room_id);
                e |= rooms.iter().any(|r| r.id == enc_room_id);
            }
        }
    })
    .await
    .expect("timed out restoring rooms on restart");

    for needle in [
        &live_plain,
        &live_enc,
        &old_needle,
        &utd_needle,
        &edit_after,
        &thread_reply_text,
    ] {
        poll_search_until(
            &b2,
            &mut events2,
            &mut gen2,
            needle,
            "persisted after restart",
            |h| h.iter().any(|x| x.snippet.contains(needle)),
        )
        .await;
    }
    let edited_id_str = edited_ev.response.event_id.to_string();
    let (edited_hits, _) = run_search_cmd(&b2, &mut events2, gen2 + 1, &edit_after).await;
    gen2 += 1;
    assert!(
        edited_hits
            .iter()
            .any(|x| x.room_id == enc_room_id && x.event_id == edited_id_str),
        "edited search hit must carry original event_id {edited_id_str}: {edited_hits:?}"
    );
    let (thr_hits, _) = run_search_cmd(&b2, &mut events2, gen2 + 1, &thread_reply_text).await;
    gen2 += 1;
    assert!(
        thr_hits.iter().any(|x| {
            x.room_id == enc_room_id
                && x.event_id == thread_reply_id
                && x.thread_root.as_deref() == Some(thread_root_id.as_str())
        }),
        "restarted search must preserve thread_root {thread_root_id}: {thr_hits:?}"
    );

    // 7b. Leaving a room excludes its hits immediately and prunes its index directory.
    b2.send(MatrixCmd::Manage(crate::matrix::ManageCmd::Leave {
        room_id: plain_room_id.clone(),
    }));
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let MatrixEvent::Rooms(rooms) = events2.recv().await.expect("worker2 stopped")
                && !rooms.iter().any(|r| r.id == plain_room_id)
            {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for left room to leave room list");
    gen2 += 1;
    let (left_hits, _) = run_search_cmd(&b2, &mut events2, gen2, &live_plain).await;
    assert!(
        left_hits.is_empty(),
        "left room must not return search hits: {left_hits:?}"
    );
    b2.send(MatrixCmd::Shutdown);
    while events2.recv().await.is_some() {}
    assert!(
        !paths.search_dir().join(&plain_room_id).exists(),
        "left room index directory must be pruned on shutdown"
    );
    assert!(
        paths.search_dir().join(&enc_room_id).exists(),
        "joined room index directory must remain"
    );

    // 8. Logout removes search_dir() completely.
    let (b3, mut events3) = spawn(paths.clone());
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let MatrixEvent::Rooms(rooms) = events3.recv().await.expect("worker3 stopped")
                && rooms.iter().any(|r| r.id == enc_room_id)
            {
                break;
            }
        }
    })
    .await
    .expect("timed out restoring worker3 before logout");
    b3.send(MatrixCmd::Logout);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if matches!(
                events3.recv().await.expect("worker3 stopped"),
                MatrixEvent::NeedLogin { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for NeedLogin after Logout");
    assert!(
        !paths.search_dir().exists(),
        "search_dir should be removed on Logout"
    );
    assert!(
        !paths.store_dir().exists(),
        "store_dir should be removed on Logout"
    );

    b3.send(MatrixCmd::Shutdown);
    while events3.recv().await.is_some() {}
    syncing_a.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// A panic inside global message search delivers a terminal `SearchResults`
/// (`done: true` with an error note) instead of leaving the popup spinning.
#[tokio::test]
async fn panicking_global_search_emits_done_results_with_error_note() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    super::searching(7, tx, async {
        panic!("synthetic global search panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::SearchResults {
            generation: 7,
            ref hits,
            done: true,
            note: Some(_),
        }) if hits.is_empty()
    ));
}
