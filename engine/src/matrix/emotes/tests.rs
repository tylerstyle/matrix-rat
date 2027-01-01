use std::time::Duration;

use matrix_sdk::Client;

use super::CacheState;
use super::catalog::EmotePack;
use super::events::{MAX_IMAGES_PER_PACK, MAX_NAME_WIDTH, MAX_SHORTCODE_LEN, is_valid_mxc};
use crate::matrix::MatrixEvent;
use crate::matrix::manage::{ManageEvent, RoomDetails};
use crate::text::{is_blank, sanitize_line};

/// Nothing in `pack` is over its limit, or could do something on the screen.
pub(super) fn assert_tame(pack: &EmotePack) {
    let clean = |text: &str| assert_eq!(sanitize_line(text), text);
    let name = |text: &str| {
        clean(text);
        assert!(!is_blank(text));
        assert!(crate::text::width(text) <= MAX_NAME_WIDTH.max(MAX_SHORTCODE_LEN));
    };
    let code = |text: &str| {
        clean(text);
        assert!(!is_blank(text) && text.len() <= MAX_SHORTCODE_LEN);
        assert!(!text.contains(|c: char| c.is_whitespace() || c == ':'));
    };
    name(&pack.name);
    assert!(pack.emojis.len() <= MAX_IMAGES_PER_PACK);
    assert!(pack.stickers.len() <= MAX_IMAGES_PER_PACK);
    for emoji in &pack.emojis {
        code(&emoji.shortcode);
        assert!(is_valid_mxc(&emoji.url));
        assert_eq!(emoji.pack_name, pack.name);
        if let Some(body) = &emoji.body {
            name(body);
        }
    }
    for sticker in &pack.stickers {
        code(&sticker.shortcode);
        name(&sticker.name);
        assert!(is_valid_mxc(&sticker.url));
        assert_eq!(sticker.pack_name, pack.name);
        assert!(sticker.dimensions.is_none_or(|(w, h)| w > 0 && h > 0));
        if let Some(mime) = &sticker.mime {
            assert!(mime.len() <= 64 && mime.is_ascii() && !mime.contains(['"', '<', ' ']));
        }
    }
}

#[test]
fn packs_wanted_without_a_room_leave_the_last_room_out() {
    let mut state = CacheState::default();
    state.want(Some("!a:example.org".into()));
    assert!(state.requested);
    assert_eq!(state.active_room.as_deref(), Some("!a:example.org"));
    state.want(None);
    assert!(state.requested);
    assert_eq!(state.active_room, None);
}

/// The details of `room` that `event` brings, if they name its pack `key`.
fn details_with_pack(
    event: &Option<MatrixEvent>,
    room: &str,
    key: &str,
) -> Option<Box<RoomDetails>> {
    match event {
        Some(MatrixEvent::Manage(ManageEvent::Info {
            room_id,
            result: Ok(details),
        })) if room_id == room && details.image_packs.iter().any(|p| p.state_key == key) => {
            Some(details.clone())
        }
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn sdk_image_packs_space_inheritance_and_global_toggle_round_trip() {
    use std::collections::BTreeMap;
    use std::panic::AssertUnwindSafe;

    use futures::FutureExt;
    use matrix_sdk::ruma::events::room::image_pack::{ImagePackImage, RoomImagePackEventContent};
    use matrix_sdk::ruma::{OwnedMxcUri, RoomId};

    use super::super::manage::ManageCmd;
    use super::super::spaces::SpaceEdit;
    use super::super::{MatrixCmd, Paths, spawn};

    let hs = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let pass = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let root = std::env::temp_dir().join(format!("matrix-rat-packs-{}", std::process::id()));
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
        homeserver: hs.clone(),
        username: user.clone(),
        password: pass.clone().into(),
    });
    loop {
        match tokio::time::timeout(Duration::from_secs(60), events.recv())
            .await
            .expect("timed out logging in")
            .expect("worker stopped")
        {
            MatrixEvent::LoggedIn { .. } => break,
            MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
            _ => {}
        }
    }

    // Separate lightweight client using the same account to send `m.room.image_pack`
    // state events directly to the homeserver while the worker syncs via RoomListService.
    let writer = Client::builder()
        .homeserver_url(&hs)
        .build()
        .await
        .expect("build writer client");
    writer
        .matrix_auth()
        .login_username(&user, &pass)
        .await
        .expect("writer login");

    let mut cleanup_rooms = Vec::new();
    let mut toggled_on: Option<(String, String)> = None;

    let outcome = AssertUnwindSafe(async {
        let tag = std::process::id();
        let space_name = format!("matrix-rat pack space {tag}");
        handle.send(MatrixCmd::Manage(ManageCmd::CreateSpace {
            request: 1,
            name: space_name.clone(),
            topic: None,
            alias: None,
        }));
        let space_id = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::SpaceCreated { request: 1, result })) =
                    events.recv().await
                {
                    break result.expect("create space");
                }
            }
        })
        .await
        .expect("space created timeout");
        cleanup_rooms.push(space_id.clone());

        // Wait for space to sync before adding a child.
        handle.send(MatrixCmd::Manage(ManageCmd::Info {
            room_id: space_id.clone(),
        }));
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Info {
                    room_id,
                    result: Ok(d),
                })) = events.recv().await
                    && room_id == space_id
                    && d.space.is_some()
                    && d.joined == 1
                {
                    break;
                }
            }
        })
        .await
        .expect("space info sync timeout");

        let create_room = |req: u64, name: String| {
            handle.send(MatrixCmd::Manage(ManageCmd::Create {
                request: req,
                name,
                topic: None,
                alias: None,
                encrypted: false,
            }));
        };
        create_room(2, format!("matrix-rat pack room A {tag}"));
        let room_a = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Opened { request: 2, result })) =
                    events.recv().await
                {
                    break result.expect("create room A");
                }
            }
        })
        .await
        .expect("room A created timeout");
        cleanup_rooms.push(room_a.clone());

        create_room(3, format!("matrix-rat pack room B {tag}"));
        let room_b = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Opened { request: 3, result })) =
                    events.recv().await
                {
                    break result.expect("create room B");
                }
            }
        })
        .await
        .expect("room B created timeout");
        cleanup_rooms.push(room_b.clone());

        handle.send(MatrixCmd::Manage(ManageCmd::EditSpace {
            request: 4,
            space_id: space_id.clone(),
            child_id: room_a.clone(),
            edit: SpaceEdit::Add,
        }));
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::SpaceEdited {
                    request: 4,
                    result,
                    ..
                })) = events.recv().await
                {
                    result.expect("add room A to space");
                    break;
                }
            }
        })
        .await
        .expect("space edited timeout");

        // Wait for SpaceService to see Room A as a child of Space S.
        handle.send(MatrixCmd::Manage(ManageCmd::Info {
            room_id: room_a.clone(),
        }));
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::Manage(ManageEvent::Info {
                    room_id,
                    result: Ok(d),
                })) = events.recv().await
                    && room_id == room_a
                    && d.in_spaces.iter().any(|s| s == &space_name)
                {
                    break;
                }
            }
        })
        .await
        .expect("room A space ancestor sync timeout");

        // Sync writer once so it knows the rooms, then send m.room.image_pack events.
        writer
            .sync_once(Default::default())
            .await
            .expect("writer sync");

        let make_pack_content = |display: &str, code: &str, mxc: &str| {
            let mut images = BTreeMap::new();
            images.insert(code.to_owned(), ImagePackImage::new(OwnedMxcUri::from(mxc)));
            let mut content = RoomImagePackEventContent::new(images);
            content.pack.display_name = Some(display.to_owned());
            content
        };

        let space_rid = RoomId::parse(&space_id).unwrap();
        let room_a_rid = RoomId::parse(&room_a).unwrap();
        let space_joined = writer.get_room(&space_rid).expect("writer space");
        let room_a_joined = writer.get_room(&room_a_rid).expect("writer room A");

        space_joined
            .send_state_event_for_key(
                "space_pack",
                make_pack_content("Space Pack", "space_blob", "mxc://localhost/space1"),
            )
            .await
            .expect("send space_pack");
        room_a_joined
            .send_state_event_for_key(
                "room_pack",
                make_pack_content("Room Pack", "room_blob", "mxc://localhost/room1"),
            )
            .await
            .expect("send room_pack");

        // 4. Request packs for Room A -> verify room_pack then space_pack via SDK. The room's
        // details are told when they change, and only then: they can come before the catalog.
        handle.send(MatrixCmd::EnsureEmotePacks {
            room_id: Some(room_a.clone()),
        });
        let mut details_a = None;
        let catalog_a = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let event = events.recv().await;
                if let Some(details) = details_with_pack(&event, &room_a, "room_pack") {
                    details_a = Some(details);
                } else if let Some(MatrixEvent::EmotePacks {
                    room_id: Some(rid),
                    catalog,
                }) = event
                    && rid == room_a
                {
                    let has_room = catalog
                        .packs
                        .iter()
                        .any(|p| p.global_target() == Some((room_a.as_str(), "room_pack")));
                    let has_space = catalog
                        .packs
                        .iter()
                        .any(|p| p.global_target() == Some((space_id.as_str(), "space_pack")));
                    if has_room && has_space {
                        break catalog;
                    }
                }
            }
        })
        .await
        .expect("timed out waiting for room_pack and space_pack through RoomListService");

        let room_pos = catalog_a
            .packs
            .iter()
            .position(|p| p.global_target() == Some((room_a.as_str(), "room_pack")))
            .unwrap();
        let space_pos = catalog_a
            .packs
            .iter()
            .position(|p| p.global_target() == Some((space_id.as_str(), "space_pack")))
            .unwrap();
        assert!(
            room_pos < space_pos,
            "room pack must precede space pack: {room_pos} vs {space_pos}"
        );
        assert!(!catalog_a.packs[room_pos].is_enabled_globally);
        assert!(!catalog_a.packs[space_pos].is_enabled_globally);

        // Also verify ManageCmd::Info on Room A reports room_pack in RoomDetails.image_packs.
        let details_a = match details_a {
            Some(details) => details,
            None => tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    let event = events.recv().await;
                    if let Some(details) = details_with_pack(&event, &room_a, "room_pack") {
                        break details;
                    }
                }
            })
            .await
            .expect("RoomDetails.image_packs did not report room_pack"),
        };
        let info_pack = details_a
            .image_packs
            .iter()
            .find(|p| p.state_key == "room_pack")
            .unwrap();
        assert_eq!(info_pack.name, "Room Pack");
        assert!(!info_pack.is_enabled_globally);

        // 5. Request packs for Room B -> neither pack appears.
        handle.send(MatrixCmd::EnsureEmotePacks {
            room_id: Some(room_b.clone()),
        });
        let catalog_b_before = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(MatrixEvent::EmotePacks {
                    room_id: Some(rid),
                    catalog,
                }) = events.recv().await
                    && rid == room_b
                {
                    break catalog;
                }
            }
        })
        .await
        .expect("room B catalog before toggle");
        assert!(
            !catalog_b_before.packs.iter().any(|p| {
                p.global_target() == Some((room_a.as_str(), "room_pack"))
                    || p.global_target() == Some((space_id.as_str(), "space_pack"))
            }),
            "Room B must not inherit Room A or Space S packs before global toggle"
        );

        // 6. Toggle room_pack globally ON.
        toggled_on = Some((room_a.clone(), "room_pack".to_owned()));
        handle.send(MatrixCmd::SetImagePackEnabledGlobally {
            room_id: room_a.clone(),
            state_key: "room_pack".to_owned(),
            enabled: true,
        });
        let mut saw_result = false;
        let mut saw_catalog = false;
        tokio::time::timeout(Duration::from_secs(30), async {
            while !saw_result || !saw_catalog {
                match events.recv().await {
                    Some(MatrixEvent::ImagePackGlobalResult {
                        room_id,
                        state_key,
                        enabled: true,
                        result,
                    }) if room_id == room_a && state_key == "room_pack" => {
                        result.expect("global toggle ON");
                        saw_result = true;
                    }
                    Some(MatrixEvent::EmotePacks {
                        room_id: Some(rid),
                        catalog,
                    }) if rid == room_b => {
                        if let Some(pack) = catalog
                            .packs
                            .iter()
                            .find(|p| p.global_target() == Some((room_a.as_str(), "room_pack")))
                            && pack.is_enabled_globally
                        {
                            saw_catalog = true;
                        }
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for global ON in Room B");

        // 7. Toggle room_pack globally OFF.
        handle.send(MatrixCmd::SetImagePackEnabledGlobally {
            room_id: room_a.clone(),
            state_key: "room_pack".to_owned(),
            enabled: false,
        });
        toggled_on = None;
        let mut saw_off_result = false;
        let mut saw_off_catalog = false;
        tokio::time::timeout(Duration::from_secs(30), async {
            while !saw_off_result || !saw_off_catalog {
                match events.recv().await {
                    Some(MatrixEvent::ImagePackGlobalResult {
                        room_id,
                        state_key,
                        enabled: false,
                        result,
                    }) if room_id == room_a && state_key == "room_pack" => {
                        result.expect("global toggle OFF");
                        saw_off_result = true;
                    }
                    Some(MatrixEvent::EmotePacks {
                        room_id: Some(rid),
                        catalog,
                    }) if rid == room_b => {
                        let still_has = catalog
                            .packs
                            .iter()
                            .any(|p| p.global_target() == Some((room_a.as_str(), "room_pack")));
                        if !still_has {
                            saw_off_catalog = true;
                        }
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for global OFF in Room B");
    })
    .catch_unwind()
    .await;

    if let Some((rid, key)) = toggled_on {
        handle.send(MatrixCmd::SetImagePackEnabledGlobally {
            room_id: rid,
            state_key: key,
            enabled: false,
        });
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = events.recv().await {
                if matches!(ev, MatrixEvent::ImagePackGlobalResult { .. }) {
                    break;
                }
            }
        })
        .await;
    }
    handle.send(MatrixCmd::Manage(ManageCmd::StopInfo));
    for rid in &cleanup_rooms {
        handle.send(MatrixCmd::Manage(ManageCmd::Leave {
            room_id: rid.clone(),
        }));
        let _ = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(ev) = events.recv().await {
                if matches!(
                    ev,
                    MatrixEvent::Manage(ManageEvent::Left { room_id, .. }) if room_id == *rid
                ) {
                    break;
                }
            }
        })
        .await;
    }
    let _ = writer.matrix_auth().logout().await;
    handle.send(MatrixCmd::Logout);
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(ev) = events.recv().await {
            if matches!(ev, MatrixEvent::NeedLogin { .. }) {
                break;
            }
        }
    })
    .await;
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);

    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
