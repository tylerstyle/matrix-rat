//! Against a homeserver, through the worker (`--ignored`): messages, encrypted ones and their edits
//! are found, deleted ones are not, also after the app was started again; the index on the disk
//! holds no plain text.

use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::Client;
use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};
use matrix_sdk::ruma::events::InitialStateEvent;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::message::{Relation, RoomMessageEventContent};

use crate::matrix::search::SearchHit;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, spawn};
use crate::model::MsgKind;
use crate::paths::Paths;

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
