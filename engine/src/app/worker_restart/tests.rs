use crate::app::App;
use crate::app::tests::test_probes;
use crate::config::Config;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::modal::Modal;
use crate::model::RoomKind;
use crate::theme::ColorScheme;

/// A4-4: When the worker restarts a session (emitting `Error` then a second
/// `LoggedIn` + `Rooms`), `App` clears all in-flight request guards and modal busy
/// flags, preserves composer drafts and open rooms, emits a fresh `OpenRoom` with a
/// bumped generation, and re-issues active modal watches (`Manage`, `Devices`,
/// `Keywords`, `Identity`).
#[test]
fn session_restart_clears_in_flight_guards_reopens_room_and_reissues_watches() {
    let (handle, mut cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        test_probes(),
        Some(handle),
        ColorScheme::Dark,
    );

    let room_summary = |id: &str, encrypted: bool| crate::matrix::RoomSummary {
        id: id.to_owned(),
        name: "Room A".to_owned(),
        category: crate::matrix::RoomCategory::Room,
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
        encrypted,
        call_participants: 0,
        lineage: Default::default(),
    };

    // Initial login and open encrypted room `!a:x`.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![room_summary("!a:x", true)]));
    app.identity_watch();
    let gen_before = app.generation;

    // Type an unsent draft and wedge every in-flight guard + open a busy RoomInfo modal.
    app.composer.set_text("unsent draft text");
    app.saving.insert("file-key".to_owned());
    app.timeline.loading_older = true;
    app.timeline.loading_newer = true;
    app.pending_jump = Some(crate::app::global_search::PendingJump {
        room_id: "!a:x".to_owned(),
        event_id: "$e1".to_owned(),
        thread_root: None,
        generation: 99,
    });
    app.devices.recovery_request = Some(7);
    app.verify.setting_up = true;
    app.open_archive();
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.archive_runs(), "archive guard should be armed");
    assert!(app.reload_loses().archive);
    // Switch modal to a busy RoomInfo for `!a:x`.
    let mut info = crate::manage::InfoPopup::new("!a:x", "Room A", RoomKind::Room);
    info.busy = Some("Saving…");
    app.open_modal(Modal::RoomInfo(Box::new(info)));
    while cmds.try_recv().is_ok() {}

    // Session error followed by second LoggedIn + Rooms.
    app.on_matrix(MatrixEvent::Error("temporary failure".to_owned()));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![room_summary("!a:x", true)]));

    // Every in-flight guard cleared, draft preserved.
    assert!(app.saving.is_empty());
    assert!(!app.timeline.loading_older);
    assert!(!app.timeline.loading_newer);
    assert!(app.pending_jump.is_none());
    assert!(!app.archive_runs());
    assert!(app.devices.recovery_request.is_none());
    assert!(!app.verify.setting_up);
    assert_eq!(app.composer.text(), "unsent draft text");
    assert!(app.generation > gen_before);
    match &app.modal {
        Some(Modal::RoomInfo(popup)) => assert!(popup.busy.is_none()),
        other => panic!("expected RoomInfo modal preserved without busy, got {other:?}"),
    }

    let mut emitted = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        emitted.push(cmd);
    }
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::OpenRoom { room_id, generation }
                if room_id == "!a:x" && *generation == app.generation
        )),
        "expected fresh OpenRoom for !a:x on restart: {emitted:?}"
    );
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::Manage(crate::matrix::ManageCmd::Info { room_id }) if room_id == "!a:x"
        )),
        "expected ManageCmd::Info watch re-issued on restart: {emitted:?}"
    );
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::Identity(crate::matrix::IdentityCmd::Watch(Some(w)))
                if w.room_id == "!a:x"
        )),
        "expected IdentityCmd::Watch re-issued on restart: {emitted:?}"
    );

    // Also verify Devices and Keywords modal watches re-issue on restart.
    app.open_modal(Modal::Sessions(Box::default()));
    while cmds.try_recv().is_ok() {}
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut dev_cmds = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        dev_cmds.push(cmd);
    }
    assert!(
        dev_cmds.iter().any(|c| matches!(
            c,
            MatrixCmd::Devices(crate::matrix::DevicesCmd::Watch(Some(_)))
        )),
        "expected DevicesCmd::Watch re-issued on restart: {dev_cmds:?}"
    );

    app.open_modal(Modal::Keywords(crate::keywords::KeywordsPopup::new(None)));
    while cmds.try_recv().is_ok() {}
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut kw_cmds = Vec::new();
    while let Ok(cmd) = cmds.try_recv() {
        kw_cmds.push(cmd);
    }
    assert!(
        kw_cmds.iter().any(|c| matches!(
            c,
            MatrixCmd::Keywords(crate::matrix::KeywordsCmd::Watch(Some(_)))
        )),
        "expected KeywordsCmd::Watch re-issued on restart: {kw_cmds:?}"
    );
}
