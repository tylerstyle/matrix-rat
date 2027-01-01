//! Against a homeserver (`MATRIX_RAT_TEST_HOMESERVER`): rooms made, changed, joined and left by two
//! accounts, as the user would do it. They are ignored unless asked for.

use super::{
    ServerWorker, access, answer, done, info, left, managed, next_manage, opened,
    test_server_and_accounts,
};
use crate::matrix::access::{RoomAllow, RoomGuestAccess};
use crate::matrix::manage::{
    Change, ManageCmd, ManageEvent, MemberRole, NotifyLevel, RoomDetails, RoomHistory, RoomJoinRule,
};
use crate::matrix::spaces::SpaceEdit;
use crate::matrix::testing::{Listen, News};
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;
use crate::picture_metadata::Metadata;
use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::{RoomId, RoomOrAliasId, UserId};
use std::time::Duration;

/// The answer to a request for a direct chat that was not to be made: the room
/// of the chat there is, or `None`.
async fn looked_for_chat(events: &mut crate::matrix::MatrixEventRx, wanted: u64) -> Option<String> {
    loop {
        match next_manage(events).await {
            ManageEvent::NoDirectChat { request, .. } if request == wanted => return None,
            ManageEvent::Opened { request, result } if request == wanted => {
                return Some(result.unwrap());
            }
            _ => {}
        }
    }
}

/// The whole life of a room against a local homeserver: create, invite bob, bob
/// joins, he shows up with the right role, rename, favourite, notifications, a
/// direct chat (reused the second time), joining by address, readable errors,
/// removing bob, then leave and forget.
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_room_from_creation_to_forgetting() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-manage-{}", std::process::id()));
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
        homeserver: homeserver.clone(),
        username,
        password: password.into(),
    });
    let manage = |command: ManageCmd| handle.send(MatrixCmd::Manage(command));
    let own = loop {
        match events.recv().await.expect("worker stopped") {
            MatrixEvent::LoggedIn { user_id } => break user_id,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    };

    let bob = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    bob.matrix_auth()
        .login_username("bob", "bobpass")
        .initial_device_display_name("matrix-rat manage test")
        .send()
        .await
        .unwrap();
    let bob_id = bob.user_id().unwrap().to_string();

    // Readable errors: a room that does not exist, a user id that is our own.
    let server = own.split_once(':').unwrap().1.to_owned();
    manage(ManageCmd::Join {
        request: 0,
        target: format!("#matrix-rat-no-such-room-{}:{server}", std::process::id()),
        via: Vec::new(),
    });
    let err = opened(&mut events).await.unwrap_err();
    assert!(err.starts_with("Could not join: not found"), "{err}");
    manage(ManageCmd::DirectChat {
        request: 0,
        create: true,
        user_id: own.clone(),
    });
    assert!(opened(&mut events).await.unwrap_err().contains("your own"));

    // A private room: encrypted, and we are its admin (or owner).
    let tag = std::process::id();
    manage(ManageCmd::Create {
        request: 0,
        name: format!("matrix-rat manage test {tag}"),
        topic: Some("made by a test\u{1b}[31m".into()),
        alias: None,
        encrypted: true,
    });
    let room_id = opened(&mut events).await.unwrap();
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    // The first answers may come before the sync has brought the room's state, and
    // that comes in pieces: the name can be there before the topic.
    let details = info(&mut events, &room_id, |d| {
        d.name.contains("manage test")
            && !d.topic.is_empty()
            && d.encrypted == Some(true)
            && d.members.len() == 1
            && d.can_invite
            && d.can_rename
            && d.can_set_topic
    })
    .await;
    assert_eq!(details.name, format!("matrix-rat manage test {tag}"));
    // What the server stored is shown without its escape character.
    assert_eq!(details.topic, "made by a test[31m");
    assert_eq!(details.encrypted, Some(true));
    assert!(!details.direct);
    assert!(details.can_rename && details.can_set_topic && details.can_invite);
    let me = &details.members[0];
    assert!(me.own && !me.removable && me.user_id == own);
    assert!(me.role >= MemberRole::Admin, "{:?}", me.role);

    // Invite bob: he is listed as invited, after us.
    let invite = MatrixCmd::Manage(ManageCmd::Invite {
        request: 1,
        room_id: room_id.clone(),
        user_id: bob_id.clone(),
        share: true,
        despite: None,
    });
    let mut news = News::of(&handle, &mut events, invite);
    done(&mut news, Change::Invite).await;
    let details = info(&mut news, &room_id, |d| d.members.len() == 2).await;
    let listed = &details.members[1];
    assert!(listed.user_id == bob_id && listed.invited && listed.removable);
    assert_eq!(listed.role, MemberRole::User);
    assert_eq!((details.joined, details.invited), (1, 1));

    // Bob joins with a plain client: joined now, still an ordinary member.
    bob.sync_once(SyncSettings::default()).await.unwrap();
    bob.join_room_by_id(<&RoomId>::try_from(room_id.as_str()).unwrap())
        .await
        .unwrap();
    let details = info(&mut events, &room_id, |d| {
        d.members.len() == 2 && d.members.iter().all(|m| !m.invited)
    })
    .await;
    assert_eq!((details.joined, details.invited), (2, 0));
    assert_eq!(details.members[1].role, MemberRole::User);
    assert!(details.members[0].own);

    // Name, topic, favourite, notifications.
    manage(ManageCmd::SetName {
        room_id: room_id.clone(),
        name: format!("matrix-rat renamed {tag}"),
    });
    done(&mut events, Change::Name).await;
    manage(ManageCmd::SetTopic {
        room_id: room_id.clone(),
        topic: "a new topic".into(),
    });
    done(&mut events, Change::Topic).await;
    manage(ManageCmd::SetFavourite {
        room_id: room_id.clone(),
        on: true,
    });
    done(&mut events, Change::Favourite(true)).await;
    manage(ManageCmd::SetNotify {
        room_id: room_id.clone(),
        level: NotifyLevel::Mute,
    });
    done(&mut events, Change::Notify).await;
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    let details = info(&mut events, &room_id, |d| {
        // Shown when the test fails: which of the changes did not arrive.
        eprintln!(
            "details: favourite={} topic={} name={} notify={:?} loading={} members={}",
            d.favourite,
            d.topic == "a new topic",
            d.name.contains("renamed"),
            d.notify,
            d.members_loading,
            d.members.len()
        );
        d.favourite
            && d.topic == "a new topic"
            && d.name.contains("renamed")
            && d.notify == Some(NotifyLevel::Mute)
            && !d.members_loading
    })
    .await;
    assert_eq!(details.members.len(), 2);
    manage(ManageCmd::SetNotify {
        room_id: room_id.clone(),
        level: NotifyLevel::Mentions,
    });
    done(&mut events, Change::Notify).await;
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    info(&mut events, &room_id, |d| {
        d.notify == Some(NotifyLevel::Mentions)
    })
    .await;

    // Joining a room we are in already just shows it.
    manage(ManageCmd::Join {
        request: 0,
        target: room_id.clone(),
        via: Vec::new(),
    });
    assert_eq!(opened(&mut events).await.unwrap(), room_id);

    // Looking for a chat makes none: nothing with a stranger, and with bob only
    // what earlier runs may have left behind (invitations of his are declined
    // here, so that the rest starts from nothing).
    manage(ManageCmd::DirectChat {
        request: 41,
        create: false,
        user_id: format!("@matrix-rat-nobody-{tag}:{server}"),
    });
    assert!(looked_for_chat(&mut events, 41).await.is_none());
    for _ in 0..20 {
        manage(ManageCmd::DirectChat {
            request: 42,
            create: false,
            user_id: bob_id.clone(),
        });
        let Some(stale) = looked_for_chat(&mut events, 42).await else {
            break;
        };
        manage(ManageCmd::Leave {
            room_id: stale.clone(),
        });
        left(&mut events, &stale).await;
    }
    // Bob invites us to a chat: that is the chat with him, not a reason for a
    // second one. It is found without being asked to make anything.
    let own_id = UserId::parse(&own).unwrap();
    let from_bob = bob.create_dm(&own_id).await.unwrap();
    let wait = async {
        loop {
            manage(ManageCmd::DirectChat {
                request: 43,
                create: false,
                user_id: bob_id.clone(),
            });
            if let Some(found) = looked_for_chat(&mut events, 43).await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("the invitation from bob was not found");
    assert_eq!(found, from_bob.room_id().as_str());
    // Declined; then there is no chat again.
    manage(ManageCmd::Leave {
        room_id: found.clone(),
    });
    left(&mut events, &found).await;
    let _ = from_bob.leave().await;
    let _ = from_bob.forget().await;
    manage(ManageCmd::DirectChat {
        request: 44,
        create: false,
        user_id: bob_id.clone(),
    });
    assert!(looked_for_chat(&mut events, 44).await.is_none());

    // A direct chat with bob: created once (encrypted, direct), reused afterwards.
    manage(ManageCmd::DirectChat {
        request: 0,
        create: true,
        user_id: bob_id.clone(),
    });
    let chat = opened(&mut events).await.unwrap();
    assert_ne!(chat, room_id);
    manage(ManageCmd::Info {
        room_id: chat.clone(),
    });
    // (The state comes in pieces: that it is direct can be known before that it is
    // encrypted.)
    let details = info(&mut events, &chat, |d| d.direct && d.encrypted.is_some()).await;
    assert_eq!(details.encrypted, Some(true));
    manage(ManageCmd::DirectChat {
        request: 45,
        create: false,
        user_id: bob_id.clone(),
    });
    assert_eq!(looked_for_chat(&mut events, 45).await, Some(chat.clone()));

    // A public room is found and joined by its address.
    let alias = format!("matrix-rat-manage-{tag}");
    manage(ManageCmd::Create {
        request: 0,
        name: format!("matrix-rat public test {tag}"),
        topic: None,
        alias: Some(alias.clone()),
        encrypted: false,
    });
    let public = opened(&mut events).await.unwrap();
    bob.join_room_by_id_or_alias(
        <&RoomOrAliasId>::try_from(format!("#{alias}:{server}").as_str()).unwrap(),
        &[],
    )
    .await
    .unwrap();
    manage(ManageCmd::Info {
        room_id: public.clone(),
    });
    // `server_members` can report both members before Sliding Sync delivers
    // the room's alias state event, so wait for synced state too.
    let details = info(&mut events, &public, |d| d.joined == 2 && d.alias.is_some()).await;
    assert_eq!(details.alias, Some(format!("#{alias}:{server}")));
    assert_eq!(details.encrypted, Some(false));
    // The address is taken now.
    manage(ManageCmd::Create {
        request: 0,
        name: "matrix-rat duplicate".into(),
        topic: None,
        alias: Some(alias.clone()),
        encrypted: false,
    });
    let err = opened(&mut events).await.unwrap_err();
    assert!(err.contains("already taken"), "{err}");

    // Remove bob from the first room. (He is seen in it before: while its members are loaded, the
    // details can have us alone, as after the removal.)
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    info(&mut events, &room_id, |d| d.members.len() == 2).await;
    let kick = MatrixCmd::Manage(ManageCmd::Kick {
        request: 1,
        room_id: room_id.clone(),
        user_id: bob_id.clone(),
        reason: None,
    });
    let mut news = News::of(&handle, &mut events, kick);
    done(&mut news, Change::Kick).await;
    let details = info(&mut news, &room_id, |d| d.members.len() == 1).await;
    assert!(details.members[0].own);

    // Leave and forget all three; they are gone from the client afterwards.
    manage(ManageCmd::StopInfo);
    for id in [&room_id, &chat, &public] {
        manage(ManageCmd::Leave {
            room_id: id.clone(),
        });
        loop {
            if let ManageEvent::Left {
                room_id, result, ..
            } = next_manage(&mut events).await
            {
                assert_eq!(&room_id, id);
                result.unwrap();
                break;
            }
        }
    }
    // Forgotten rooms cannot be looked at any more.
    manage(ManageCmd::Info {
        room_id: room_id.clone(),
    });
    // (An answer from before the leaving may still be on its way, and the client
    // may know the room for a moment longer: what counts is that the looking
    // fails in the end.)
    let mut asked_again = 0;
    loop {
        if let ManageEvent::Info {
            room_id: about,
            result,
        } = next_manage(&mut events).await
            && about == room_id
        {
            if result.is_err() {
                break;
            }
            assert!(asked_again < 2, "a forgotten room can still be looked at");
            asked_again += 1;
            tokio::time::sleep(Duration::from_secs(2)).await;
            manage(ManageCmd::Info {
                room_id: room_id.clone(),
            });
        }
    }

    // Bob tidies up too.
    bob.sync_once(SyncSettings::default()).await.unwrap();
    for id in [&room_id, &chat, &public] {
        if let Some(room) = bob.get_room(<&RoomId>::try_from(id.as_str()).unwrap()) {
            let _ = room.leave().await;
            let _ = room.forget().await;
        }
    }
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = bob.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn low_priority_tag_syncs_and_clears_favourite() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
    let root = std::env::temp_dir().join(format!("matrix-rat-lowprio-{}", std::process::id()));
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
        homeserver,
        username,
        password: password.into(),
    });
    loop {
        match events.recv().await.expect("worker stopped") {
            MatrixEvent::LoggedIn { .. } => break,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    }

    handle.send(MatrixCmd::Manage(ManageCmd::Create {
        request: 0,
        name: format!("matrix-rat lowprio {}", std::process::id()),
        topic: None,
        alias: None,
        encrypted: false,
    }));
    let room_id = opened(&mut events).await.expect("created room");

    async fn wait_category(
        events: &mut impl Listen,
        room_id: &str,
        wanted: crate::matrix::RoomCategory,
    ) {
        let wait = events.hear(|event| match event {
            MatrixEvent::Rooms(list) => {
                let there = list.iter().any(|r| r.id == room_id && r.category == wanted);
                there.then_some(())
            }
            MatrixEvent::Error(err) => panic!("{err}"),
            _ => None,
        });
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("timed out waiting for room category sync");
    }

    // 1. Favourite on -> RoomCategory::Favourite & details.favourite.
    let favourite = MatrixCmd::Manage(ManageCmd::SetFavourite {
        room_id: room_id.clone(),
        on: true,
    });
    let mut news = News::of(&handle, &mut events, favourite);
    done(&mut news, Change::Favourite(true)).await;
    wait_category(&mut news, &room_id, crate::matrix::RoomCategory::Favourite).await;

    // 2. Low priority on -> replaces Favourite (mutually exclusive).
    let low_priority = MatrixCmd::Manage(ManageCmd::SetLowPriority {
        room_id: room_id.clone(),
        on: true,
    });
    let mut news = News::of(&handle, &mut events, low_priority);
    done(&mut news, Change::LowPriority(true)).await;
    wait_category(
        &mut news,
        &room_id,
        crate::matrix::RoomCategory::LowPriority,
    )
    .await;
    handle.send(MatrixCmd::Manage(ManageCmd::Info {
        room_id: room_id.clone(),
    }));
    let d = info(&mut events, &room_id, |d| d.low_priority && !d.favourite).await;
    assert!(d.low_priority && !d.favourite);

    // 3. Favourite on -> clears LowPriority.
    let favourite = MatrixCmd::Manage(ManageCmd::SetFavourite {
        room_id: room_id.clone(),
        on: true,
    });
    let mut news = News::of(&handle, &mut events, favourite);
    done(&mut news, Change::Favourite(true)).await;
    wait_category(&mut news, &room_id, crate::matrix::RoomCategory::Favourite).await;
    handle.send(MatrixCmd::Manage(ManageCmd::Info {
        room_id: room_id.clone(),
    }));
    let d = info(&mut events, &room_id, |d| d.favourite && !d.low_priority).await;
    assert!(d.favourite && !d.low_priority);

    // Clean up.
    handle.send(MatrixCmd::Manage(ManageCmd::Leave { room_id }));
    let _ = next_manage(&mut events).await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

async fn wait_knocked(events: &mut crate::matrix::MatrixEventRx, wanted_req: u64) {
    loop {
        if let ManageEvent::Knocked { request, result } = next_manage(events).await
            && request == wanted_req
        {
            result.expect("knock failed");
            return;
        }
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): Alice sets knock join rule, Bob previews
/// and knocks with a reason, Alice sees the request and accepts it, and
/// Bob joins the room.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn knock_room_bob_knocks_alice_sees_and_accepts() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("knock-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("knock-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bob_id = bob.user_id.clone();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat knock {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;

        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        info(&mut alice.events, &room_id, |d| {
            d.join_rule == Some(RoomJoinRule::Knock)
        })
        .await;

        let server = alice
            .user_id
            .split_once(':')
            .map(|(_, s)| s.to_owned())
            .unwrap();
        bob.manage(ManageCmd::Preview {
            request: 10,
            target: room_id.clone(),
            via: vec![server.clone()],
        });
        let preview = loop {
            if let ManageEvent::Preview {
                request: 10,
                result,
            } = next_manage(&mut bob.events).await
            {
                break result.expect("preview knock room");
            }
        };
        assert_eq!(
            preview.join_rule,
            crate::matrix::directory::PreviewJoinRule::Knock
        );

        bob.manage(ManageCmd::Knock {
            request: 11,
            target: room_id.clone(),
            via: vec![server.clone()],
            reason: Some("let me in please".into()),
        });
        wait_knocked(&mut bob.events, 11).await;

        let details = info(&mut alice.events, &room_id, |d| {
            d.knock_requests.iter().any(|k| k.user_id == bob_id)
        })
        .await;
        let knock = details
            .knock_requests
            .iter()
            .find(|k| k.user_id == bob_id)
            .unwrap();
        assert_eq!(knock.reason.as_deref(), Some("let me in please"));

        alice.manage(ManageCmd::AcceptKnock {
            request: 13,
            room_id: room_id.clone(),
            user_id: bob_id.clone(),
            share: true,
            despite: None,
        });
        done(&mut alice.events, Change::AcceptKnock).await;

        bob.manage(ManageCmd::Join {
            request: 12,
            target: room_id.clone(),
            via: vec![server],
        });
        let joined = opened(&mut bob.events).await.unwrap();
        assert_eq!(joined, room_id);

        info(&mut alice.events, &room_id, |d| {
            d.joined == 2 && d.knock_requests.is_empty()
        })
        .await;
    })
    .catch_unwind()
    .await;

    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// A room picture from bytes in memory (the browser's): bytes
/// that are no picture are refused by the worker too, a picture is set (the
/// room's details show it, its content is what was given) and removed again.
/// Setup as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_room_picture_from_bytes_is_set_and_removed() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::MediaSource;

    use crate::files::Source;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("picture-bytes", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bytes = |name: &str, data: &[u8]| Source::Bytes {
        name: name.to_owned(),
        mime: "image/png".to_owned(),
        data: data.into(),
        video: None,
        small: None,
    };

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat picture {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        // Called a picture, typed as one by the browser, and none: refused.
        alice.manage(ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: room_id.clone(),
            source: bytes("crest.png", b"no picture at all"),
        });
        let refused = loop {
            if let ManageEvent::Done {
                change: Change::RoomAvatar,
                result,
                ..
            } = next_manage(&mut alice.events).await
            {
                break result.expect_err("bytes that are no picture were taken");
            }
        };
        assert_eq!(refused, "crest.png is not a supported image");

        let mut png = Vec::new();
        crate::images::demo_picture(48, 30)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        alice.manage(ManageCmd::SetRoomAvatar {
            metadata: Metadata::Keep,
            room_id: room_id.clone(),
            source: bytes("Pictures/crest.png", &png),
        });
        done(&mut alice.events, Change::RoomAvatar).await;
        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let details = info(&mut alice.events, &room_id, |d| d.avatar_url.is_some()).await;
        // What the server holds is what was given.
        let mxc = details.avatar_url.unwrap();
        let checker = matrix_sdk::Client::builder()
            .homeserver_url(&hs)
            .build()
            .await
            .unwrap();
        checker
            .matrix_auth()
            .login_username(&alice_user, &alice_pass)
            .initial_device_display_name("matrix-rat picture test")
            .send()
            .await
            .unwrap();
        let request = MediaRequestParameters {
            source: MediaSource::Plain(OwnedMxcUri::from(mxc)),
            format: MediaFormat::File,
        };
        let held = checker.media().get_media_content(&request, false).await;
        let _ = checker.logout().await;
        assert_eq!(held.expect("the room picture could not be fetched"), png);

        let mut news = alice.ask(ManageCmd::RemoveRoomAvatar {
            room_id: room_id.clone(),
        });
        done(&mut news, Change::RemoveRoomAvatar).await;
        info(&mut news, &room_id, |d| d.avatar_url.is_none()).await;
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): join-rule and history-visibility changes
/// push live `ManageEvent::Info` updates to another joined member.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn room_settings_join_rule_and_history_sync_to_member() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("sync-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("sync-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bob_id = bob.user_id.clone();

    // Shown when the test fails: what bob saw of the room each time (no ids).
    let seen = |d: &RoomDetails| {
        eprintln!(
            "bob saw: in={} joined={} invited={} members={} loading={} error={} rule={:?} history={:?}",
            d.history_visibility.is_some(),
            d.joined,
            d.invited,
            d.members.len(),
            d.members_loading,
            d.members_error.is_some(),
            d.join_rule,
            d.history_visibility,
        );
    };
    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat settings sync {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.clone(),
            user_id: bob_id,
            share: true,
            despite: None,
        });
        done(&mut alice.events, Change::Invite).await;

        bob.manage(ManageCmd::Join {
            request: 2,
            target: room_id.clone(),
            via: Vec::new(),
        });
        assert_eq!(opened(&mut bob.events).await.unwrap(), room_id);

        bob.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        // Until a sync brings bob's join, his counts are (0, 0): the server's
        // member list answers that (see `MemberList::agrees`).
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.joined == 2
        })
        .await;

        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Knock,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.join_rule == Some(RoomJoinRule::Knock)
        })
        .await;

        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Public,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.join_rule == Some(RoomJoinRule::Public)
        })
        .await;

        alice.manage(ManageCmd::SetHistoryVisibility {
            room_id: room_id.clone(),
            visibility: RoomHistory::Invited,
        });
        done(&mut alice.events, Change::HistoryVisibility).await;
        info(&mut bob.events, &room_id, |d| {
            seen(d);
            d.history_visibility == Some(RoomHistory::Invited)
        })
        .await;
    })
    .catch_unwind()
    .await;

    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): guest access is changed, and read back from the
/// server, which the sync does not tell of.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn guest_access_is_changed_and_read_back() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, ..) = test_server_and_accounts();
    let mut alice = ServerWorker::login("guests", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();
    let outcome = AssertUnwindSafe(async {
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat guests {}", std::process::id()),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());
        // A new room says something of its own: only the changes are looked at.
        for (request, guests) in [
            (2, RoomGuestAccess::Forbidden),
            (3, RoomGuestAccess::CanJoin),
            (4, RoomGuestAccess::Forbidden),
        ] {
            alice.manage(ManageCmd::SetGuestAccess {
                room_id: room_id.clone(),
                access: guests,
            });
            done(&mut alice.events, Change::GuestAccess(guests)).await;
            assert_eq!(access(&mut alice, request, &room_id).await.1, guests);
        }
    })
    .catch_unwind()
    .await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): a room is put into the server's public directory,
/// where another account finds it, and taken out again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_room_is_listed_in_the_public_directory_and_taken_off() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("listed-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("listed-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let outcome = AssertUnwindSafe(async {
        let name = format!("matrix-rat listing {}", std::process::id());
        alice.manage(ManageCmd::Create {
            request: 1,
            name: name.clone(),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());
        assert!(!access(&mut alice, 2, &room_id).await.0);
        for (request, listed) in [(3, true), (4, false)] {
            alice.manage(ManageCmd::SetListed {
                room_id: room_id.clone(),
                listed,
            });
            done(&mut alice.events, Change::Listed(listed)).await;
            assert_eq!(access(&mut alice, request, &room_id).await.0, listed);
            // As someone else on the server finds it, or does not: the server's search
            // may take a moment to follow.
            let mut generation = request * 1000;
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    generation += 1;
                    bob.handle.send(MatrixCmd::SearchDirectory {
                        generation,
                        query: name.clone(),
                        server: None,
                    });
                    let found = loop {
                        match bob.events.recv().await.expect("worker stopped") {
                            MatrixEvent::DirectoryResults(page)
                                if page.generation == generation =>
                            {
                                break page.rooms.iter().any(|room| room.room_id == room_id);
                            }
                            MatrixEvent::DirectoryError {
                                generation: about,
                                message,
                            } if about == generation => panic!("{message}"),
                            _ => {}
                        }
                    };
                    if found == listed {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            })
            .await
            .expect("the directory did not follow");
        }
    })
    .catch_unwind()
    .await;
    bob.cleanup(&[]).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): a room that lets the members of a space in is
/// joined by one of them without an invitation, which was refused before; and the
/// space is taken out of the rule again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_member_of_a_space_joins_a_room_that_lets_them_in() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("spaces-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("spaces-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();
    let bob_id = bob.user_id.clone();
    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::CreateSpace {
            request: 1,
            name: format!("matrix-rat members {tag}"),
            topic: None,
            alias: None,
        });
        let space_id = loop {
            if let ManageEvent::SpaceCreated { result, .. } = next_manage(&mut alice.events).await {
                break result.unwrap();
            }
        };
        cleanup_rooms.push(space_id.clone());
        alice.manage(ManageCmd::Create {
            request: 2,
            name: format!("matrix-rat for members {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Invite {
            request: 1,
            room_id: space_id.clone(),
            user_id: bob_id,
            share: true,
            despite: None,
        });
        done(&mut alice.events, Change::Invite).await;
        let join = |request, target: &str| ManageCmd::Join {
            request,
            target: target.to_owned(),
            via: Vec::new(),
        };
        bob.manage(join(3, &space_id));
        assert_eq!(opened(&mut bob.events).await.as_ref(), Ok(&space_id));
        // In the space, and still not let into the room.
        bob.manage(join(4, &room_id));
        assert!(opened(&mut bob.events).await.is_err());

        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let before = info(&mut alice.events, &room_id, |d| {
            d.join_rule == Some(RoomJoinRule::Invite)
        })
        .await;
        assert_eq!(before.allow, RoomAllow::default());
        assert!(before.known_rules.is_some_and(|rules| rules.restricted));
        let mut news = alice.ask(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Restricted,
            add: vec![space_id.clone()],
            remove: Vec::new(),
        });
        done(&mut news, Change::JoinRule).await;
        let after = info(&mut news, &room_id, |d| {
            d.join_rule == Some(RoomJoinRule::Restricted)
        })
        .await;
        assert_eq!(after.allow.spaces.len(), 1);
        assert_eq!(after.allow.spaces[0].id, space_id);
        assert!(after.allow.spaces[0].name.is_some());

        bob.manage(join(5, &room_id));
        assert_eq!(opened(&mut bob.events).await.as_ref(), Ok(&room_id));

        // Without the space the rule would name nobody.
        alice.manage(ManageCmd::SetJoinRule {
            room_id: room_id.clone(),
            rule: RoomJoinRule::Restricted,
            add: Vec::new(),
            remove: vec![space_id.clone()],
        });
        loop {
            if let ManageEvent::Done {
                change: Change::JoinRule,
                result,
                ..
            } = next_manage(&mut alice.events).await
            {
                assert_eq!(result, Err(crate::manage::NO_SPACE_CHOSEN.to_owned()));
                break;
            }
        }
    })
    .catch_unwind()
    .await;
    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): enabling encryption on a fresh unencrypted
/// room succeeds and updates `RoomDetails.encrypted` to `Some(true)`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn enabling_encryption_in_fresh_room() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("enc-alice", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat enc {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let room_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(room_id.clone());

        alice.manage(ManageCmd::Info {
            room_id: room_id.clone(),
        });
        let before = info(&mut alice.events, &room_id, |d| {
            d.encrypted == Some(false) && d.settings_power.can_encrypt
        })
        .await;
        assert_eq!(before.encrypted, Some(false));

        let mut news = alice.ask(ManageCmd::EnableEncryption {
            room_id: room_id.clone(),
        });
        done(&mut news, Change::EnableEncryption).await;

        let after = info(&mut news, &room_id, |d| d.encrypted == Some(true)).await;
        assert_eq!(after.encrypted, Some(true));
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// End-to-end check against a local homeserver (`MATRIX_RAT_TEST_USER` +
/// `MATRIX_RAT_TEST_PASSWORD`): create a space and a child room, link the room
/// under the space, and verify `ManageCmd::Info` reports the space in
/// `RoomDetails.in_spaces`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn room_info_reports_joined_ancestor_spaces() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
    let mut alice = ServerWorker::login("spaces-alice", &hs, &alice_user, &alice_pass).await;
    let mut cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        let space_name = format!("matrix-rat info space {tag}");
        alice.manage(ManageCmd::CreateSpace {
            request: 1,
            name: space_name.clone(),
            topic: None,
            alias: None,
        });
        let space_id = loop {
            if let ManageEvent::SpaceCreated { request: 1, result } =
                next_manage(&mut alice.events).await
            {
                break result.expect("create space");
            }
        };
        cleanup_rooms.push(space_id.clone());

        // Wait until the sync brings the newly created space into the local store
        // so `EditSpace` sees `is_space() == true` and `RoomState::Joined`.
        alice.manage(ManageCmd::Info {
            room_id: space_id.clone(),
        });
        info(&mut alice.events, &space_id, |d| {
            d.space.is_some() && d.joined == 1
        })
        .await;

        alice.manage(ManageCmd::Create {
            request: 2,
            name: format!("matrix-rat info child {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let child_id = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(child_id.clone());

        alice.manage(ManageCmd::Info {
            room_id: child_id.clone(),
        });
        let initial = info(&mut alice.events, &child_id, |d| d.joined == 1).await;
        assert!(initial.in_spaces.is_empty(), "{:?}", initial.in_spaces);

        let mut news = alice.ask(ManageCmd::EditSpace {
            request: 3,
            space_id: space_id.clone(),
            child_id: child_id.clone(),
            edit: SpaceEdit::Add,
        });
        managed(&mut news, "the room in the space", |event| match event {
            ManageEvent::SpaceEdited {
                request: 3, result, ..
            } => Some(result.clone()),
            _ => None,
        })
        .await
        .expect("add child to space");

        let linked = info(&mut news, &child_id, |d| {
            d.in_spaces.iter().any(|s| s == &space_name)
        })
        .await;
        assert_eq!(linked.in_spaces, vec![space_name]);
    })
    .catch_unwind()
    .await;

    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

/// The first room list that is `ready`.
async fn rooms_until(
    events: &mut impl Listen,
    ready: impl Fn(&[crate::matrix::RoomSummary]) -> bool,
) -> Vec<crate::matrix::RoomSummary> {
    let wait = events.hear(|event| match event {
        MatrixEvent::Rooms(rooms) if ready(rooms) => Some(rooms.clone()),
        MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
        _ => None,
    });
    tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the room list")
}

/// The rooms of `rooms` the app leaves out of its list as replaced.
fn left_out(rooms: &[crate::matrix::RoomSummary]) -> std::collections::HashSet<String> {
    crate::replaced::superseded(rooms.iter().map(|room| {
        let joined = !matches!(
            room.category,
            crate::matrix::RoomCategory::Invite | crate::matrix::RoomCategory::Knock
        );
        (room.id.as_str(), &room.lineage, joined)
    }))
}

/// Replaced rooms end to end (setup as for the other end-to-end tests): Alice makes
/// a public room and Bob joins it; Bob may not upgrade it, Alice does. Bob's old
/// room then says where it continues (the banner, with its button), and stays in
/// his list until "Go to new room" joins him to the new room, which leads back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn an_upgraded_room_is_followed_into_its_new_room() {
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;

    let (hs, alice_user, alice_pass, bob_user, bob_pass) = test_server_and_accounts();
    let mut alice = ServerWorker::login("upgrade-alice", &hs, &alice_user, &alice_pass).await;
    let mut bob = ServerWorker::login("upgrade-bob", &hs, &bob_user, &bob_pass).await;
    let mut cleanup_rooms = Vec::new();

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        alice.manage(ManageCmd::Create {
            request: 1,
            name: format!("matrix-rat upgrade {tag}"),
            topic: None,
            alias: None,
            encrypted: false,
        });
        let old = opened(&mut alice.events).await.unwrap();
        cleanup_rooms.push(old.clone());
        alice.manage(ManageCmd::SetJoinRule {
            room_id: old.clone(),
            rule: RoomJoinRule::Public,
            add: Vec::new(),
            remove: Vec::new(),
        });
        done(&mut alice.events, Change::JoinRule).await;
        let server = alice
            .user_id
            .split_once(':')
            .map(|(_, s)| s.to_owned())
            .unwrap();
        bob.manage(ManageCmd::Join {
            request: 2,
            target: old.clone(),
            via: vec![server],
        });
        assert_eq!(opened(&mut bob.events).await.unwrap(), old);

        // Bob may not close the room. Just after his join his client may not have
        // the room's permissions yet: that is said, and asked again until they are
        // there, so that what is checked is his rights, not the timing.
        let mut request = 100;
        let refused = loop {
            bob.manage(ManageCmd::Upgrade {
                request,
                room_id: old.clone(),
            });
            match answer(&mut bob.events, request).await {
                Err(err) if err == crate::manage::PERMISSIONS_NOT_YET && request < 130 => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    request += 1;
                }
                other => break other,
            }
        };
        assert_eq!(refused, Err(crate::manage::NO_UPGRADE_RIGHTS.to_owned()));

        // Alice may. (Whether a new room is bridged may still be looked up, and her
        // client may not have the room's permissions yet either.)
        let mut request = 10;
        let (new, mut news) = loop {
            let mut news = alice.ask(ManageCmd::Upgrade {
                request,
                room_id: old.clone(),
            });
            match answer(&mut news, request).await {
                Ok(new) => break (new, news),
                Err(err)
                    if (err.contains("still looking")
                        || err == crate::manage::PERMISSIONS_NOT_YET)
                        && request < 20 =>
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    request += 1;
                }
                Err(err) => panic!("{err}"),
            }
        };
        cleanup_rooms.push(new.clone());
        assert_ne!(new, old);

        // Bob's list: the old room says where it continues, and stays while he
        // is not in the new one.
        let rooms = rooms_until(&mut bob.events, |rooms| {
            rooms
                .iter()
                .any(|r| r.id == old && r.lineage.successor.as_deref() == Some(new.as_str()))
        })
        .await;
        let summary = rooms.iter().find(|r| r.id == old).unwrap();
        assert!(summary.lineage.tombstoned);
        let (text, go) = crate::replaced::banner(&summary.lineage, None).unwrap();
        assert!(text.contains("continues in"), "{text}");
        assert!(go);
        assert!(!left_out(&rooms).contains(&old));

        // Closed once: not again (once Alice's client knows it is closed).
        rooms_until(&mut news, |rooms| {
            rooms.iter().any(|r| r.id == old && r.lineage.tombstoned)
        })
        .await;
        alice.manage(ManageCmd::Upgrade {
            request: 21,
            room_id: old.clone(),
        });
        assert_eq!(
            answer(&mut alice.events, 21).await,
            Err(crate::manage::UPGRADED_ALREADY.to_owned())
        );

        // "Go to new room": Bob joins it; then the old room leaves his list, and
        // the new one leads back.
        let mut news = bob.ask(ManageCmd::FollowTombstone {
            request: 30,
            room_id: old.clone(),
        });
        assert_eq!(answer(&mut news, 30).await, Ok(new.clone()));
        let rooms = rooms_until(&mut news, |rooms| {
            rooms.iter().any(|r| {
                r.id == new
                    && !matches!(r.category, crate::matrix::RoomCategory::Invite)
                    && r.lineage.predecessor.as_deref() == Some(old.as_str())
            })
        })
        .await;
        assert!(left_out(&rooms).contains(&old));
        let summary = rooms.iter().find(|r| r.id == new).unwrap();
        assert!(!summary.lineage.tombstoned);
        assert!(!summary.lineage.predecessor_via.is_empty());
    })
    .catch_unwind()
    .await;

    bob.cleanup(&cleanup_rooms).await;
    alice.cleanup(&cleanup_rooms).await;
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
