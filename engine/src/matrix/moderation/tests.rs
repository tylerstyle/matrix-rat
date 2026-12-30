//! Against a homeserver (`MATRIX_RAT_TEST_HOMESERVER`), with alice's worker and bob: pinning,
//! forwarding and deleting. They are ignored unless asked for. Without a server: `pinned/tests.rs`,
//! `forward/tests.rs`.

mod roles;

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::time::Duration;

use futures::FutureExt;
use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::RoomId;

use super::super::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, RoomDetails, spawn,
};
use crate::format;
use crate::model::{Message, RoomPower};
use crate::paths::Paths;

fn hs() -> String {
    std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
}

async fn login_worker(
    tag: &str,
    homeserver: &str,
    username: &str,
    password: &str,
) -> (PathBuf, MatrixHandle, crate::matrix::MatrixEventRx, String) {
    let root = std::env::temp_dir().join(format!("matrix-rat-mod-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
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
        homeserver: homeserver.to_owned(),
        username: username.to_owned(),
        password: password.to_owned().into(),
    });
    let user_id = loop {
        match tokio::time::timeout(Duration::from_secs(60), events.recv())
            .await
            .expect("timed out logging in")
            .expect("worker stopped")
        {
            MatrixEvent::LoggedIn { user_id } => break user_id,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    };
    (root, handle, events, user_id)
}

async fn login_bob(homeserver: &str) -> (Client, String) {
    let bob = Client::builder()
        .homeserver_url(homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat moderation test")
        .send()
        .await
        .unwrap();
    let id = bob.user_id().unwrap().to_string();
    (bob, id)
}

async fn create_room(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    name: &str,
    encrypted: bool,
) -> String {
    handle.send(MatrixCmd::Manage(ManageCmd::Create {
        request: 0,
        name: name.to_owned(),
        topic: None,
        alias: None,
        encrypted,
    }));
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(ManageEvent::Opened { result, .. }) => {
                    return result.expect("Create room failed");
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for Created room")
}

async fn wait_done(
    events: &mut crate::matrix::MatrixEventRx,
    expected: Change,
) -> Result<(), String> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(
                    ManageEvent::Done { change, result, .. }
                    | ManageEvent::StepDone { change, result, .. },
                ) if change == expected => {
                    return result;
                }
                MatrixEvent::Manage(ManageEvent::Invited { change, result, .. })
                    if change == expected =>
                {
                    return result.map(|_| ()).map_err(|failed| failed.text);
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for ManageEvent::Done")
}

async fn wait_info(
    handle: &MatrixHandle,
    events: &mut crate::matrix::MatrixEventRx,
    room_id: &str,
    phase: &str,
    pred: impl Fn(&RoomDetails) -> bool,
) -> RoomDetails {
    handle.send(MatrixCmd::Manage(ManageCmd::Info {
        room_id: room_id.to_owned(),
    }));
    let mut last: Option<RoomDetails> = None;
    let res = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Manage(ManageEvent::Info {
                    room_id: id,
                    result: Ok(details),
                }) if id == room_id => {
                    if pred(&details) {
                        return *details;
                    }
                    last = Some(*details);
                }
                MatrixEvent::Manage(ManageEvent::Info {
                    room_id: id,
                    result: Err(err),
                }) if id == room_id => panic!("{phase}: ManageEvent::Info failed: {err}"),
                MatrixEvent::Error(err) => panic!("{phase}: {err}"),
                _ => {}
            }
        }
    })
    .await;
    match res {
        Ok(details) => details,
        Err(_) => {
            let diag = last.map(|d| {
                let members: Vec<_> = d
                    .members
                    .iter()
                    .map(|m| {
                        (
                            m.own,
                            m.role,
                            m.power_level,
                            m.invited,
                            m.banned,
                            m.bannable,
                            m.unbannable,
                        )
                    })
                    .collect();
                format!(
                    "joined={}, invited={}, loading={}, err={:?}, members={members:?}",
                    d.joined, d.invited, d.members_loading, d.members_error
                )
            });
            panic!("{phase}: timed out waiting for ManageEvent::Info; last={diag:?}");
        }
    }
}

async fn wait_power(
    events: &mut crate::matrix::MatrixEventRx,
    room_id: &str,
    pred: impl Fn(&RoomPower) -> bool,
) -> RoomPower {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::RoomPower { room_id: id, power } if id == room_id && pred(&power) => {
                    return power;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for RoomPower")
}

async fn wait_timeline_msg(
    events: &mut crate::matrix::MatrixEventRx,
    room_id: &str,
    pred: impl Fn(&[Message]) -> Option<Message>,
) -> Message {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline {
                    room_id: id,
                    messages,
                    ..
                } if id == room_id => {
                    if let Some(found) = pred(&messages) {
                        return found;
                    }
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for Timeline message")
}

/// The message `id` once it is deleted and `done` accepts how; on a time-out, what
/// was seen of it last.
async fn wait_deleted(
    events: &mut crate::matrix::MatrixEventRx,
    room_id: &str,
    id: &str,
    done: impl Fn(&crate::model::Deletion) -> bool,
) -> Message {
    use crate::model::{DeletedBy, Deletion};
    let mut last: Option<Option<Deletion>> = None;
    let found = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Timeline {
                    room_id: rid,
                    messages,
                    ..
                } if rid == room_id => {
                    let Some(message) = messages.iter().find(|m| m.event_id() == Some(id)) else {
                        continue;
                    };
                    if message.deleted.as_ref().is_some_and(&done) {
                        return message.clone();
                    }
                    last = Some(message.deleted.clone());
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    })
    .await;
    found.unwrap_or_else(|_| {
        // Test data only: written out whole.
        let seen = match last {
            None => "never seen".to_owned(),
            Some(None) => "not deleted".to_owned(),
            Some(Some(Deletion { reason, by })) => {
                let by = match by {
                    DeletedBy::Sender => "the sender".to_owned(),
                    DeletedBy::Us => "us".to_owned(),
                    DeletedBy::Other { user_id, name } => format!("{name:?} ({user_id})"),
                };
                format!("reason {reason:?}, by {by}")
            }
        };
        panic!("timed out waiting for the deletion; seen last: {seen}")
    })
}

async fn invite_and_join_bob(
    alice: &MatrixHandle,
    alice_events: &mut crate::matrix::MatrixEventRx,
    bob: &Client,
    room_id: &str,
    bob_id: &str,
) {
    alice.send(MatrixCmd::Manage(ManageCmd::Invite {
        request: 1,
        room_id: room_id.to_owned(),
        user_id: bob_id.to_owned(),
        share: true,
        despite: None,
    }));
    wait_done(alice_events, Change::Invite).await.unwrap();
    let rid = <&RoomId>::try_from(room_id).unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            bob.sync_once(SyncSettings::default()).await.unwrap();
            if bob.join_room_by_id(rid).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("timed out joining room as bob");
}

async fn cleanup_rooms(
    workers: Vec<(&MatrixHandle, &mut crate::matrix::MatrixEventRx, &[String])>,
    bob: Option<&Client>,
    bob_room_ids: &[String],
    roots: Vec<PathBuf>,
) {
    for (handle, events, leave_ids) in workers {
        handle.send(MatrixCmd::Manage(ManageCmd::StopInfo));
        for id in leave_ids {
            handle.send(MatrixCmd::Manage(ManageCmd::Leave {
                room_id: id.clone(),
            }));
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    match events.recv().await {
                        Some(MatrixEvent::Manage(ManageEvent::Left { room_id, .. }))
                            if room_id == *id =>
                        {
                            break;
                        }
                        None => break,
                        _ => {}
                    }
                }
            })
            .await;
        }
        handle.send(MatrixCmd::Logout);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(MatrixEvent::NeedLogin { .. }) | None => break,
                    _ => {}
                }
            }
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while events.recv().await.is_some() {}
        })
        .await;
    }
    if let Some(bob) = bob {
        let _ = bob.sync_once(SyncSettings::default()).await;
        for id in bob_room_ids {
            if let Ok(rid) = <&RoomId>::try_from(id.as_str())
                && let Some(room) = bob.get_room(rid)
            {
                let _ = room.leave().await;
                let _ = room.forget().await;
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), bob.matrix_auth().logout()).await;
    }
    for root in roots {
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_pin_and_unpin_sync_and_fetch_unloaded() {
    let hs = hs();
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let (root1, h1, mut ev1, _) = login_worker("pin1", &hs, &alice_user, &alice_pass).await;
    let (root2, h2, mut ev2, _) = login_worker("pin2", &hs, &alice_user, &alice_pass).await;

    let room_id = create_room(&h1, &mut ev1, "matrix-rat mod pin test", false).await;
    let cleanup_ids = vec![room_id.clone()];

    let outcome = AssertUnwindSafe(async {
        // Wait for second client to know about the room before fetching pinned.
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev2.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("second client did not see room");

        h1.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        h1.send(MatrixCmd::Send {
            send: 0,
            room_id: room_id.clone(),
            message: format::parse("pin worthy message"),
            reply_to: None,
        });
        let msg = wait_timeline_msg(&mut ev1, &room_id, |msgs| {
            msgs.iter()
                .find(|m| m.body.contains("pin worthy message") && m.event_id().is_some())
                .cloned()
        })
        .await;
        let event_id = msg.event_id().unwrap().to_owned();

        // Pin from client 1.
        h1.send(MatrixCmd::Pin {
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            pinned: true,
        });
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev1.recv().await.expect("worker stopped") {
                    MatrixEvent::PinnedEvents { room_id: id, ids }
                        if id == room_id && ids.contains(&event_id) =>
                    {
                        break;
                    }
                    MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                        panic!("pin failed: {err}")
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for PinnedEvents");

        // Client 2 (without having opened the room's timeline!) fetches pinned events via load_or_fetch_event.
        h2.send(MatrixCmd::FetchPinned {
            room_id: room_id.clone(),
        });
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev2.recv().await.expect("worker stopped") {
                    MatrixEvent::PinnedList {
                        room_id: id,
                        items,
                        error,
                    } if id == room_id => {
                        if items
                            .iter()
                            .any(|it| it.event_id == event_id && it.snippet.contains("pin worthy"))
                        {
                            assert!(error.is_none());
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        h2.send(MatrixCmd::FetchPinned {
                            room_id: room_id.clone(),
                        });
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("client 2 did not fetch pinned message");

        // Unpin from client 1 -> FetchPinned on client 2 returns empty.
        h1.send(MatrixCmd::Pin {
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            pinned: false,
        });
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let MatrixEvent::PinnedEvents { room_id: id, ids } =
                    ev1.recv().await.expect("worker stopped")
                    && id == room_id
                    && ids.is_empty()
                {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for unpin");

        h2.send(MatrixCmd::FetchPinned {
            room_id: room_id.clone(),
        });
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let MatrixEvent::PinnedList {
                    room_id: id,
                    items,
                    error: None,
                } = ev2.recv().await.expect("worker stopped")
                    && id == room_id
                {
                    if items.is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    h2.send(MatrixCmd::FetchPinned {
                        room_id: room_id.clone(),
                    });
                }
            }
        })
        .await
        .expect("client 2 did not see unpinned empty list");
    })
    .catch_unwind()
    .await;

    cleanup_rooms(
        vec![(&h1, &mut ev1, &cleanup_ids), (&h2, &mut ev2, &[])],
        None,
        &[],
        vec![root1, root2],
    )
    .await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_forward_text_reply_and_attachment_as_standalone_copies() {
    let hs = hs();
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let (root, handle, mut events, _) =
        login_worker("forward", &hs, &alice_user, &alice_pass).await;

    let src_room = create_room(&handle, &mut events, "matrix-rat mod fwd src", false).await;
    let dst_room = create_room(&handle, &mut events, "matrix-rat mod fwd dst", false).await;
    let cleanup_ids = vec![src_room.clone(), dst_room.clone()];
    let sample_file = root.join("forward-note.txt");
    std::fs::write(&sample_file, b"hello forwarded attachment\n").unwrap();

    let outcome = AssertUnwindSafe(async {
        handle.send(MatrixCmd::OpenRoom {
            room_id: src_room.clone(),
            generation: 1,
        });
        handle.send(MatrixCmd::Send {
            send: 0,
            room_id: src_room.clone(),
            message: format::parse("root message"),
            reply_to: None,
        });
        let base = wait_timeline_msg(&mut events, &src_room, |msgs| {
            msgs.iter()
                .find(|m| m.body.contains("root message") && m.event_id().is_some())
                .cloned()
        })
        .await;
        let base_id = base.event_id().unwrap().to_owned();

        // Send a reply to strip when forwarded, plus a file attachment.
        handle.send(MatrixCmd::Send {
            send: 0,
            room_id: src_room.clone(),
            message: format::parse("forwarded standalone reply"),
            reply_to: Some(base_id),
        });
        let reply_msg = wait_timeline_msg(&mut events, &src_room, |msgs| {
            msgs.iter()
                .find(|m| m.body.contains("forwarded standalone reply") && m.event_id().is_some())
                .cloned()
        })
        .await;
        let reply_event_id = reply_msg.event_id().unwrap().to_owned();

        handle.send(MatrixCmd::SendFiles {
            metadata: crate::picture_metadata::Metadata::Keep,
            send: 0,
            room_id: src_room.clone(),
            files: vec![sample_file.clone().into()],
            caption: None,
            reply_to: None,
            noted: Vec::new(),
        });
        let file_msg = wait_timeline_msg(&mut events, &src_room, |msgs| {
            msgs.iter()
                .find(|m| m.file.is_some() && m.event_id().is_some())
                .cloned()
        })
        .await;
        let file_event_id = file_msg.event_id().unwrap().to_owned();

        // Forward both to dst_room.
        for eid in [reply_event_id, file_event_id] {
            handle.send(MatrixCmd::Forward {
                from_room_id: src_room.clone(),
                event_id: eid,
                to_room_id: dst_room.clone(),
                number: None,
            });
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match events.recv().await.expect("worker stopped") {
                        MatrixEvent::ForwardResult {
                            to_room_id, result, ..
                        } if to_room_id == dst_room => {
                            result.expect("ForwardResult failed");
                            break;
                        }
                        MatrixEvent::Error(err) => panic!("{err}"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for ForwardResult");
        }

        // Open dst_room and verify standalone reply + file arrived without reply relation.
        // Wait for both in one pass because both may already be present in the initial snapshot.
        handle.send(MatrixCmd::OpenRoom {
            room_id: dst_room.clone(),
            generation: 2,
        });
        let copied_text = wait_timeline_msg(&mut events, &dst_room, |msgs| {
            let text = msgs
                .iter()
                .find(|m| m.body.contains("forwarded standalone reply"))?;
            let has_file = msgs.iter().any(|m| {
                m.file
                    .as_ref()
                    .is_some_and(|f| f.name == "forward-note.txt")
            });
            has_file.then(|| text.clone())
        })
        .await;
        assert!(
            copied_text.reply_to.is_none() && copied_text.reply_event.is_none(),
            "expected standalone forward without reply relation: {copied_text:?}"
        );
    })
    .catch_unwind()
    .await;

    cleanup_rooms(
        vec![(&handle, &mut events, &cleanup_ids)],
        None,
        &[],
        vec![root],
    )
    .await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}

/// A moderator deletes a message with a reason: its sender sees the reason and the
/// moderator's name. The sender deletes one of their own with a reason: the others
/// see "Message deleted" with the reason, and no one named.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn server_deleted_messages_say_who_and_why() {
    use crate::model::{DeletedBy, Deletion, ItemRef, MsgKind};
    let hs = hs();
    let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let alice_pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let (root_a, h_a, mut ev_a, alice_id) =
        login_worker("deleted-a", &hs, &alice_user, &alice_pass).await;
    let (root_b, h_b, mut ev_b, bob_id) = login_worker("deleted-b", &hs, "bob", "bobpass").await;

    let room_id = create_room(&h_a, &mut ev_a, "matrix-rat deletion reason test", false).await;
    let cleanup_ids = vec![room_id.clone()];

    let outcome = AssertUnwindSafe(async {
        h_a.send(MatrixCmd::Manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        }));
        wait_done(&mut ev_a, Change::Invite).await.unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev_b.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("bob invite timed out");
        h_b.send(MatrixCmd::Manage(ManageCmd::Join {
            request: 0,
            target: room_id.clone(),
            via: Vec::new(),
        }));
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match ev_b.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("bob join timed out");
        for (handle, events) in [(&h_a, &mut ev_a), (&h_b, &mut ev_b)] {
            handle.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });
            wait_power(events, &room_id, |_| true).await;
        }

        // Bob says two things; alice sees both.
        let mut ids = Vec::new();
        for body in ["bob spam", "bob wrong room"] {
            h_b.send(MatrixCmd::Send {
                send: 0,
                room_id: room_id.clone(),
                message: format::parse(body),
                reply_to: None,
            });
            let sent = wait_timeline_msg(&mut ev_b, &room_id, |msgs| {
                msgs.iter()
                    .find(|m| m.body == body && m.event_id().is_some())
                    .cloned()
            })
            .await;
            ids.push(sent.event_id().unwrap().to_owned());
        }
        let (spam, wrong_room) = (ids[0].clone(), ids[1].clone());
        wait_timeline_msg(&mut ev_a, &room_id, |msgs| {
            msgs.iter()
                .find(|m| m.event_id() == Some(wrong_room.as_str()))
                .cloned()
        })
        .await;

        // Alice, the room's admin, deletes bob's message with a reason.
        h_a.send(MatrixCmd::Redact {
            room_id: room_id.clone(),
            item: ItemRef::Event(spam.clone()),
            reason: Some("spam link".into()),
        });
        let ours = wait_deleted(&mut ev_a, &room_id, &spam, |_| true).await;
        assert_eq!(
            ours.deleted,
            Some(Deletion {
                reason: Some("spam link".into()),
                by: DeletedBy::Us,
            })
        );
        assert_eq!(ours.deleted_line(), "Deleted by you: spam link");
        // Bob sees who deleted it, by name, and why. The reason may come a moment
        // before the name.
        let seen = wait_deleted(&mut ev_b, &room_id, &spam, |deletion| {
            matches!(&deletion.by, DeletedBy::Other { name, .. } if !name.starts_with('@'))
        })
        .await;
        let Some(Deletion {
            reason,
            by: DeletedBy::Other { user_id, name },
        }) = &seen.deleted
        else {
            panic!("not deleted by someone else: {:?}", seen.deleted);
        };
        assert_eq!(reason.as_deref(), Some("spam link"));
        assert_eq!(user_id, &alice_id);
        assert!(!name.is_empty() && name != &alice_id);
        assert_eq!(
            (seen.kind, seen.body.as_str()),
            (MsgKind::Redacted, "Message deleted")
        );
        assert_eq!(seen.deleted_line(), format!("Deleted by {name}: spam link"));

        // Bob deletes his own message with a reason: alice sees no one named.
        h_b.send(MatrixCmd::Redact {
            room_id: room_id.clone(),
            item: ItemRef::Event(wrong_room.clone()),
            reason: Some("sent to the wrong room".into()),
        });
        let seen = wait_deleted(&mut ev_a, &room_id, &wrong_room, |deletion| {
            deletion.reason.is_some()
        })
        .await;
        assert_eq!(
            seen.deleted,
            Some(Deletion {
                reason: Some("sent to the wrong room".into()),
                by: DeletedBy::Sender,
            })
        );
        assert_eq!(
            seen.deleted_line(),
            "Message deleted: sent to the wrong room"
        );
    })
    .catch_unwind()
    .await;

    cleanup_rooms(
        vec![
            (&h_a, &mut ev_a, &cleanup_ids),
            (&h_b, &mut ev_b, &cleanup_ids),
        ],
        None,
        &[],
        vec![root_a, root_b],
    )
    .await;
    if let Err(err) = outcome {
        std::panic::resume_unwind(err);
    }
}
