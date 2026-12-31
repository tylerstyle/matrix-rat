use std::time::Duration;

use anyhow::Result;
use matrix_sdk::config::SyncSettings;

use crate::matrix::rooms::tests::timelines_of;
use crate::matrix::{MatrixCmd, MatrixEvent};

/// The futures of handling a command stay small, and with them the stack it takes.
/// Whatever `Timelines::handle` waits for inline is part of its future, and, in a
/// build without optimisation (the tests', and the one the server suite runs), each
/// place that waits holds copies of it on the function's stack as well: nothing
/// there is shared between the arms. A command in a thread (`InThread`,
/// `OpenThread`) is handled inside another, with that stack twice.
///
/// Measured in 1.6 (debug, x86-64): the SDK's timeline build was a future of 13.4
/// KB inside every wait for a timeline; `handle` waited for one at fifteen places,
/// a future of 14.8 KB and 484 KB of stack, and the big uploads' wait, the
/// fifteenth, took the server suite's thread test past the 2 MiB of the worker's
/// thread. With the build on the heap (`room_timeline`, `threads::open`): 2.8 KB,
/// a timeline's 216 bytes, 139 KB of stack. The budgets leave room to grow, and
/// fail well before a wait of that size comes back.
#[tokio::test]
async fn the_futures_of_handling_a_command_stay_small() {
    use crate::matrix::MatrixCmd;
    use std::mem::size_of_val;

    const HANDLE: usize = 4096;
    const TIMELINE: usize = 1024;
    // Only measured: nothing is polled, so nothing is asked of the server.
    let client = matrix_sdk::Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (mut timelines, _events) = timelines_of(client, &crate::matrix::left::LeftRooms::default());

    let handle = timelines.handle_in_session(MatrixCmd::InThread {
        root: "$root:localhost".into(),
        command: Box::new(MatrixCmd::CloseRoom),
    });
    let size = size_of_val(&handle);
    drop(handle);
    assert!(
        size <= HANDLE,
        "the future of Timelines::handle is {size} bytes, over {HANDLE}: put what it waits for on the heap"
    );
    let timeline = size_of_val(&timelines.timeline("!room:localhost"));
    let active = size_of_val(&timelines.active_timeline("!room:localhost"));
    for (what, size) in [("timeline", timeline), ("active_timeline", active)] {
        assert!(
            size <= TIMELINE,
            "the future of Timelines::{what} is {size} bytes, over {TIMELINE}: is the SDK's build on the heap?"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_an_invitation_to_a_room_left_before_brings_it_back_only_when_it_works() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::ruma::room_id;

    let (asked, refused, gone) = (
        room_id!("!asked:localhost"),
        room_id!("!refused:localhost"),
        room_id!("!gone:localhost"),
    );
    // Only the one invitation can be accepted: any other join gets no room back.
    let server = fake::Server::answering(
        serde_json::json!({
            "join": { "!gone:localhost": fake::joined(false, vec![]) },
            "invite": {
                "!asked:localhost": fake::invited(false),
                "!refused:localhost": fake::invited(false),
            },
        }),
        Box::new(|request| {
            (request.path == "/_matrix/client/v3/rooms/!asked:localhost/join")
                .then(|| fake::Reply::Json(r#"{"room_id":"!asked:localhost"}"#.to_owned()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let left = LeftRooms::default();
    for room in [asked, refused, gone] {
        left.mark(room);
    }
    let (mut timelines, mut events) = timelines_of(client, &left);
    let mut failure = async || {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::ActionFailed(text)) => return text,
                    Some(_) => {}
                    None => panic!("the worker stopped"),
                }
            }
        })
        .await
        .expect("expected the join to fail")
    };
    // Accepting fails: still a room that was left.
    timelines
        .handle(MatrixCmd::Join {
            room_id: refused.to_string(),
        })
        .await;
    assert!(failure().await.starts_with("Could not join"));
    assert!(left.is_left(refused));
    // A room left here that looks joined has no invitation to accept: it stays gone.
    timelines
        .handle(MatrixCmd::Join {
            room_id: gone.to_string(),
        })
        .await;
    assert!(failure().await.contains("not in this room"));
    assert!(left.is_left(gone));
    // Accepted: a room like any other.
    timelines
        .handle(MatrixCmd::Join {
            room_id: asked.to_string(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while left.is_left(asked) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the room is back once joined");
}

/// An invitation that is accepted, and nobody says whether that worked.
#[tokio::test]
async fn a_join_without_an_answer_is_told_as_not_known_and_not_waited_for_for_ever() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use matrix_sdk::ruma::room_id;

    let joins = |request: &fake::Request| request.path.ends_with("/join");
    let room = room_id!("!asked:localhost");
    let server = fake::Server::answering(
        serde_json::json!({ "invite": { room.as_str(): fake::invited(false) } }),
        Box::new(move |request| joins(request).then_some(fake::Reply::Never)),
    )
    .await;
    let client = fake::waiting_client(&server).await;
    let left = LeftRooms::default();
    left.mark(room);
    let (mut timelines, mut events) = timelines_of(client, &left);
    let began = tokio::time::Instant::now();
    timelines
        .handle(MatrixCmd::Join {
            room_id: room.to_string(),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !server.requests().iter().any(joins) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it asks");
    // Nothing answers from here on: the clock goes straight to the next limit.
    tokio::time::pause();
    let told = tokio::time::timeout(Duration::from_secs(3600), async {
        loop {
            if let MatrixEvent::ActionFailed(told) = events.recv().await.unwrap() {
                return told;
            }
        }
    })
    .await
    .expect("waited for ever");
    assert_eq!(
        told,
        "It is not known whether you joined the room: the server did not answer in time"
    );
    assert!(began.elapsed() < Duration::from_secs(201));
    assert!(left.is_left(room), "still a room that was left");
}

#[tokio::test]
async fn edit_history_task_survives_list_threads_and_aborts_on_new_lookup_or_stop() {
    use crate::matrix::MatrixCmd;
    use crate::matrix::left::{LeftRooms, testing::Server};
    use crate::model::ItemRef;
    use matrix_sdk::ruma::room_id;

    let room = room_id!("!open:localhost");
    let client = Server {
        joined: vec![room.as_str()],
        ..Server::default()
    }
    .client()
    .await;
    let left = LeftRooms::default();
    let (mut timelines, _events) = timelines_of(client, &left);

    // 1. Listing threads must NOT abort a running edit-history lookup.
    let running = crate::rt::spawn(std::future::pending::<()>());
    let running_handle = running.abort_handle();
    timelines.edit_history = Some(running);
    timelines.list_threads(room.to_string(), None, false, 1);
    tokio::task::yield_now().await;
    assert!(
        !running_handle.is_finished(),
        "list_threads must leave an in-flight edit_history lookup running"
    );

    // 2. Starting a new FetchEditHistory aborts the earlier lookup.
    timelines
        .handle(MatrixCmd::FetchEditHistory {
            request: 2,
            room_id: room.to_string(),
            item: ItemRef::Event("$ev:localhost".into()),
        })
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !running_handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("new FetchEditHistory aborts the previous lookup");

    // 3. stop() aborts any running edit-history lookup.
    let running2 = crate::rt::spawn(std::future::pending::<()>());
    let running2_handle = running2.abort_handle();
    timelines.edit_history = Some(running2);
    timelines.stop().await;
    assert!(timelines.edit_history.is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !running2_handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stop() aborts a running edit_history lookup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn edit_history_returns_four_versions_newest_first_and_ignores_other_sender_replace() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;

    use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
    use crate::matrix::manage::{ManageCmd, ManageEvent};
    use crate::model::ItemRef;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("edithist-alice", &hs, &alice_user, &alice_pass).await;
    let bob = Client::builder()
        .homeserver_url(&hs)
        .build()
        .await
        .expect("build bob client");
    bob.matrix_auth()
        .login_username(&bob_user, &bob_pass)
        .initial_device_display_name("edithist-bob")
        .send()
        .await
        .expect("login bob");
    let bob_user_id = bob.user_id().expect("bob user_id").to_string();

    let mut cleanup_rooms = Vec::new();
    let mut bob_joined_room: Option<matrix_sdk::ruma::OwnedRoomId> = None;

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat edit-history {tag}"),
            topic: None,
            alias: None,
            encrypted: true,
        });
        let room_id = loop {
            if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                    .await
                    .expect("timed out waiting for room creation")
                    .expect("alice worker stopped")
            {
                break result.expect("room creation failed");
            }
        };
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_user_id.clone(),
            share: true,
            despite: None,
        });
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Invited { .. })) =
                    alice.events.recv().await
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for invite");

        // Bob syncs and joins the encrypted room.
        let parsed_room_id: matrix_sdk::ruma::OwnedRoomId =
            room_id.as_str().try_into().expect("valid room id");
        let mut bob_sync = bob
            .sync_once(SyncSettings::default())
            .await
            .expect("bob initial sync")
            .next_batch;
        let bob_room = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let Some(r) = bob.get_room(&parsed_room_id) {
                    break r;
                }
                bob_sync = bob
                    .sync_once(SyncSettings::default().token(bob_sync.clone()))
                    .await
                    .expect("bob wait invite sync")
                    .next_batch;
            }
        })
        .await
        .expect("bob never heard of the invitation");
        bob_room.join().await.expect("bob join room");
        bob_joined_room = Some(parsed_room_id.clone());
        let _ = bob
            .sync_once(SyncSettings::default().token(bob_sync))
            .await
            .expect("bob post-join sync");

        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });

        // Alice sends the original message and edits it three times.
        let orig_body = format!("v0 original {tag}");
        alice.handle.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: crate::format::Outgoing::Text {
                plain: orig_body.clone(),
                html: None,
                mentions: Default::default(),
            },
            reply_to: None,
        });
        let (orig_item, orig_event_id) = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                }) = alice.events.recv().await
                    && rid == room_id
                    && let Some(msg) = messages.iter().find(|m| m.body == orig_body)
                    && let Some(ItemRef::Event(id)) = &msg.item
                {
                    break (ItemRef::Event(id.clone()), id.clone());
                }
            }
        })
        .await
        .expect("timed out waiting for alice original message");

        let revisions = [
            format!("v1 first edit {tag}"),
            format!("v2 second edit {tag}"),
            format!("v3 third edit {tag}"),
        ];
        for rev in &revisions {
            // Ensure distinct server timestamps across edits even on fast local servers.
            tokio::time::sleep(Duration::from_millis(20)).await;
            alice.handle.send(MatrixCmd::Edit {
                send: 0,
                room_id: room_id.clone(),
                item: orig_item.clone(),
                message: crate::format::Outgoing::Text {
                    plain: rev.clone(),
                    html: None,
                    mentions: Default::default(),
                },
            });
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    }) = alice.events.recv().await
                        && rid == room_id
                        && messages.iter().any(|m| {
                            m.item.as_ref() == Some(&orig_item) && m.body == *rev && m.edited
                        })
                    {
                        break;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for edit {rev}"));
        }

        // Bob sends a forged m.replace targeting Alice's event in the same encrypted room.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let bob_joined = bob.get_room(&parsed_room_id).expect("bob room after join");
        bob_joined
            .send_raw(
                "m.room.message",
                serde_json::json!({
                    "msgtype": "m.text",
                    "body": "* forged by bob",
                    "m.new_content": {
                        "msgtype": "m.text",
                        "body": "forged by bob"
                    },
                    "m.relates_to": {
                        "rel_type": "m.replace",
                        "event_id": orig_event_id
                    }
                }),
            )
            .await
            .expect("bob forged m.replace send_raw");
        // Give the homeserver a moment to index Bob's relation before Alice queries /relations.
        tokio::time::sleep(Duration::from_millis(200)).await;

        alice.handle.send(MatrixCmd::FetchEditHistory {
            request: 91,
            room_id: room_id.clone(),
            item: orig_item.clone(),
        });
        let history = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(MatrixEvent::EditHistory {
                    request: 91,
                    result,
                }) = alice.events.recv().await
                {
                    break result.expect("FetchEditHistory failed");
                }
            }
        })
        .await
        .expect("timed out waiting for FetchEditHistory");

        let bodies: Vec<&str> = history.versions.iter().map(|v| v.body.as_str()).collect();
        assert_eq!(
            bodies,
            vec![
                revisions[2].as_str(),
                revisions[1].as_str(),
                revisions[0].as_str(),
                orig_body.as_str(),
            ],
            "expected 4 versions newest first without Bob's forged edit: {bodies:?}"
        );
        assert!(!history.versions[0].original);
        assert!(!history.versions[1].original);
        assert!(!history.versions[2].original);
        assert!(history.versions[3].original);
        assert!(
            history
                .versions
                .iter()
                .all(|v| v.timestamp.is_some() && !v.undecryptable),
            "all decrypted versions should carry timestamps"
        );
        assert!(
            history.stopped.is_none(),
            "unexpected stop: {:?}",
            history.stopped
        );
    })
    .catch_unwind()
    .await;

    if let Some(rid) = bob_joined_room
        && let Some(r) = bob.get_room(&rid)
    {
        let _ = r.leave().await;
    }
    let _ = bob.matrix_auth().logout().await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// Discriminates `L-1` / `R3-9` (`rooms.rs:1478`): `MatrixCmd::ForwardMessage` passes
/// `self.media.budget_handle()` into `moderation::forward_message`, so a cross-boundary
/// media forward waits on the shared `ByteBudget` until released and then succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn forward_message_command_hands_media_budget_handle_to_moderation() {
    use std::io::Read as _;
    use std::sync::Arc;

    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
    use matrix_sdk_base::crypto::AttachmentEncryptor;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::matrix::left::LeftRooms;

    let plain = b"forwarded-via-timelines".to_vec();
    let mut cursor = std::io::Cursor::new(plain.clone());
    let mut encryptor = AttachmentEncryptor::new(&mut cursor);
    let mut ciphertext = Vec::new();
    encryptor.read_to_end(&mut ciphertext).unwrap();
    let keys = encryptor.finish();
    let enc_file = EncryptedFile::new(
        "mxc://localhost/enc-fwd".into(),
        keys.encryption_info,
        keys.hashes,
    );
    let enc_file_json = serde_json::to_value(&enc_file).unwrap();
    let event_json = json!({
        "type": "m.room.message",
        "event_id": "$src1:localhost",
        "room_id": "!src:localhost",
        "sender": "@alice:localhost",
        "origin_server_ts": 1_700_000_000_000u64,
        "content": {
            "msgtype": "m.file",
            "body": "note.bin",
            "filename": "note.bin",
            "file": enc_file_json,
            "info": { "mimetype": "application/octet-stream", "size": plain.len() }
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ct = Arc::new(ciphertext);
    let ev = Arc::new(event_json);
    let state_checked = Arc::new(tokio::sync::Notify::new());
    let enc_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let enc_hit_notify = Arc::new(tokio::sync::Notify::new());
    let state_checked_srv = Arc::clone(&state_checked);
    let enc_hit_srv = Arc::clone(&enc_hit);
    let enc_hit_notify_srv = Arc::clone(&enc_hit_notify);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let ct = Arc::clone(&ct);
            let ev = Arc::clone(&ev);
            let state_checked = Arc::clone(&state_checked_srv);
            let enc_hit = Arc::clone(&enc_hit_srv);
            let enc_hit_notify = Arc::clone(&enc_hit_notify_srv);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&chunk[..n]);
                            if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break at + 4;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                let content_len: usize = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut body_read = req.len() - head_end;
                while body_read < content_len {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => body_read += n,
                    }
                }
                let path = head.split(' ').nth(1).unwrap_or("");
                let path_only = path.split('?').next().unwrap_or("");
                let write_json = |val: serde_json::Value| -> Vec<u8> {
                    let s = val.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                        s.len()
                    )
                    .into_bytes()
                };
                let mut notify_state_checked = false;
                if path_only.ends_with("/sync") {
                    let sync = json!({
                        "next_batch": "b1",
                        "rooms": {
                            "join": {
                                "!src:localhost": { "state": { "events": [] }, "timeline": { "events": [] } },
                                "!dst:localhost": { "state": { "events": [] }, "timeline": { "events": [] } }
                            }
                        }
                    });
                    let _ = sock.write_all(&write_json(sync)).await;
                } else if path_only.ends_with("/versions") {
                    let _ = sock
                        .write_all(&write_json(json!({ "versions": ["v1.11"] })))
                        .await;
                } else if path_only.ends_with("/config") {
                    let _ = sock
                        .write_all(&write_json(json!({ "m.upload.size": 500_000_000u64 })))
                        .await;
                } else if path_only.contains("/event/") {
                    let _ = sock.write_all(&write_json((*ev).clone())).await;
                } else if path_only.contains("/relations/") {
                    let _ = sock.write_all(&write_json(json!({ "chunk": [] }))).await;
                } else if path_only.ends_with("/enc-fwd") {
                    enc_hit.store(true, std::sync::atomic::Ordering::SeqCst);
                    enc_hit_notify.notify_one();
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        ct.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&ct).await;
                } else if path_only.contains("/media/") && path_only.contains("/upload") {
                    let _ = sock
                        .write_all(&write_json(
                            json!({ "content_uri": "mxc://localhost/reup" }),
                        ))
                        .await;
                } else if path_only.contains("/send/") {
                    let _ = sock
                        .write_all(&write_json(json!({ "event_id": "$dst1:localhost" })))
                        .await;
                } else if path_only.contains("/state/m.room.encryption") {
                    let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    notify_state_checked = true;
                } else {
                    let _ = sock.write_all(&write_json(json!({}))).await;
                }
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
                if notify_state_checked {
                    state_checked.notify_one();
                }
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    client
        .restore_session(AuthSession::Matrix(MatrixSession {
            meta: SessionMeta {
                user_id: "@alice:localhost".try_into().unwrap(),
                device_id: "TEST".into(),
            },
            tokens: SessionTokens {
                access_token: "tok".into(),
                refresh_token: None,
            },
        }))
        .await
        .unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();

    let (event_tx, mut events) = crate::matrix::matrix_event_channel();
    let (_ignored_tx, ignored) =
        tokio::sync::watch::channel(crate::matrix::rooms::IgnoredSet::default());
    let (_own_refresh_tx, own_refresh) = tokio::sync::watch::channel(0);
    let mut timelines = crate::matrix::rooms::Timelines::new(
        client.clone(),
        event_tx.clone(),
        ignored,
        own_refresh,
        crate::matrix::people::OwnRoomNames::default(),
        LeftRooms::default(),
    );
    let budget = crate::matrix::media::ByteBudget::new(128);
    timelines.media =
        crate::matrix::media::Media::with_budget_for_test(client, event_tx, budget.clone());

    let exclusive = budget.acquire(250_000_000).await.unwrap();
    timelines
        .handle(MatrixCmd::Forward {
            from_room_id: "!src:localhost".to_owned(),
            to_room_id: "!dst:localhost".to_owned(),
            event_id: "$src1:localhost".to_owned(),
            number: None,
        })
        .await;

    async fn next_forward_result(
        rx: &mut crate::matrix::MatrixEventRx,
    ) -> (String, Result<(), String>) {
        loop {
            let ev = rx.recv().await.expect("event channel open");
            if let MatrixEvent::ForwardResult {
                to_room_id, result, ..
            } = ev
            {
                return (to_room_id, result);
            }
        }
    }

    // Wait until the forward task has completed `/event/`, `/relations/`, and
    // `/state/m.room.encryption` so we know it has reached the media download step.
    tokio::time::timeout(Duration::from_secs(5), state_checked.notified())
        .await
        .expect("forward must finish room encryption check before waiting on budget");
    if tokio::time::timeout(Duration::from_millis(100), enc_hit_notify.notified())
        .await
        .is_ok()
    {
        panic!("ForwardMessage fetched encrypted media while download budget was held");
    }
    assert!(
        !enc_hit.load(std::sync::atomic::Ordering::SeqCst),
        "encrypted media endpoint must not be hit while download budget is held"
    );
    drop(exclusive);

    let (to_room_id, result) =
        tokio::time::timeout(Duration::from_secs(5), next_forward_result(&mut events))
            .await
            .expect("ForwardResult timed out after releasing budget");
    assert!(
        enc_hit.load(std::sync::atomic::Ordering::SeqCst),
        "encrypted media endpoint must be hit once budget is released"
    );
    assert_eq!(to_room_id, "!dst:localhost");
    result.expect("forwarded message must succeed once budget is released");
}

/// Nothing says that a pin is on its way, so a failure that is not told looks like one that worked.
#[tokio::test]
async fn pinning_a_message_that_panics_is_told_as_not_done() {
    let (events, mut told) = crate::matrix::matrix_event_channel();
    super::tell_pins(events, "!room:localhost".to_owned(), async {
        panic!("a secret message")
    })
    .await;
    assert!(matches!(
        told.try_recv(),
        Ok(MatrixEvent::ActionFailed(why)) if why.starts_with("Could not update pinned message")
    ));
    assert!(told.try_recv().is_err(), "told twice");
}

/// The browser gives no request up by itself; the key may be here without the backup's answer.
#[tokio::test(start_paused = true)]
async fn a_key_backup_that_never_answers_does_not_hold_up_decrypting_again() {
    let within = Duration::from_secs(90);
    let asking = super::key_from_backup(std::future::pending(), within);
    tokio::time::timeout(Duration::from_secs(3_600), asking)
        .await
        .expect("waited for the backup");
}
