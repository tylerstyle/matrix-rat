use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::app::crash::tests::click;
use crate::app::tests::test_probes;
use crate::config::Config;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::modal::Modal;
use crate::model::RoomKind;
use crate::theme::ColorScheme;
use crate::ui::hit::HitId;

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

/// A new worker is not the one that was crashing, also if nobody said that one's end: what
/// it says of a message counts.
#[test]
fn a_new_worker_is_not_crashing() {
    use crate::matrix::{MatrixEvent, MatrixHandle};

    let mut app = App::demo();
    app.on_matrix(MatrixEvent::WorkerCrashing);
    assert!(app.worker_crashing);
    app.attach_worker(MatrixHandle::for_test().0);
    assert!(!app.worker_crashing);
}

#[test]
fn worker_crash_preserves_draft_surfaces_clickable_pill_and_reattaches_cleanly() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::ui;

    let (handle1, mut cmds1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle1),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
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
        lineage: Default::default(),
    }]));
    app.composer.set_text("important unsent draft");
    app.saving.insert("save-key".to_owned());
    app.timeline.loading_older = true;
    let gen_before = app.generation;
    while cmds1.try_recv().is_ok() {}

    // Crash with auto-restart enabled: old handle dropped, draft preserved, guards cleared.
    app.on_worker_crashed(true);
    assert!(app.saving.is_empty());
    assert!(!app.timeline.loading_older);
    assert_eq!(app.composer.text(), "important unsent draft");
    assert!(app.worker_restarting());
    assert!(!app.worker_stopped());
    // Old handle was dropped so its command channel is closed.
    assert!(cmds1.try_recv().is_err());

    // Exhausted crash: persistent fail-visible status pill `✕ connection stopped  Restart`.
    app.on_worker_crashed(false);
    assert!(app.worker_stopped());
    app.toast = None; // After toast expires, the persistent status pill remains visible.

    // Renders cleanly at 80x24 and narrow/tiny widths without panicking, registering WorkerRestart.
    for (w, h, must_have_hit) in [(80, 24, true), (36, 12, true), (22, 8, true), (5, 3, false)] {
        let backend = TestBackend::new(w, h);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        if must_have_hit {
            let rect = app
                .hits
                .rect_of(HitId::WorkerRestart)
                .unwrap_or_else(|| panic!("expected WorkerRestart hit at {w}x{h}"));
            assert!(rect.width >= 9, "Restart pill width at {w}x{h}: {rect:?}");
        }
    }

    // Draw at 80x24 and click the `[ Restart ]` pill -> requests manual worker restart.
    let backend = TestBackend::new(80, 24);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let pill = app
        .hits
        .rect_of(HitId::WorkerRestart)
        .expect("WorkerRestart hit at 80x24");
    // Verify rendered status bar text contains both `connection stopped` and `Restart`.
    let status_row: String = (0..80)
        .map(|x| term.backend().buffer()[(x, 23)].symbol())
        .collect();
    assert!(
        status_row.contains("connection stopped"),
        "status bar missing 'connection stopped': {status_row:?}"
    );
    assert!(
        status_row.contains("Restart"),
        "status bar missing 'Restart' pill: {status_row:?}"
    );

    // Command palette exposes `Action::RestartWorker` ("Restart connection") while stopped.
    let palette_ctx = app.palette_context();
    assert!(palette_ctx.worker_can_restart);
    let mut palette = crate::palette::Palette::open(palette_ctx);
    palette.set_query("restart connection".to_owned());
    assert!(
        matches!(
            palette.selected_entry().map(|e| &e.target),
            Some(crate::palette::Target::Action(Action::RestartWorker))
        ),
        "command palette must surface Restart connection when worker is stopped"
    );

    app.on_event(click(pill.x, pill.y));
    assert!(
        app.take_worker_restart_request(),
        "clicking [ Restart ] pill must request worker restart"
    );
    assert!(!app.take_worker_restart_request());

    // Attach a fresh worker and receive LoggedIn: re-sends Previews + OpenRoom with bumped generation, keeps draft.
    let (handle2, mut cmds2) = MatrixHandle::for_test();
    app.attach_worker(handle2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert_eq!(app.composer.text(), "important unsent draft");
    assert!(app.generation > gen_before);
    let mut emitted = Vec::new();
    while let Ok(cmd) = cmds2.try_recv() {
        emitted.push(cmd);
    }
    assert!(
        emitted.iter().any(|c| matches!(c, MatrixCmd::Previews(_))),
        "respawned worker must receive MatrixCmd::Previews: {emitted:?}"
    );
    assert!(
        emitted.iter().any(|c| matches!(
            c,
            MatrixCmd::OpenRoom { room_id, generation }
                if room_id == "!a:x" && *generation == app.generation
        )),
        "respawned worker must re-open active room with bumped generation: {emitted:?}"
    );
}

// + M2: a crashed worker or A4-4 5-second `SessionRestarting` backoff
/// must NEVER fall into `--demo` mode: Send, SendFiles, Delete/Redact, and Logout
/// (when worker is down) refuse cleanly with a toast and keep composer/attachments/
/// timeline intact.
#[test]
fn worker_crash_and_session_restarting_never_enter_demo_mode() {
    use crate::action::{Action, Pane};
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::modal::{Modal, Setting, SettingsMenu};
    use crate::model::{ItemRef, Message, OWN_NAME};
    use crate::upload::{Chosen, Source};

    let (handle, mut cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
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
        lineage: Default::default(),
    }]));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:x".to_owned(),
        generation: app.generation,
        messages: vec![Message {
            id: "$m1".to_owned(),
            item: Some(ItemRef::Event("$m1".to_owned())),
            sender: OWN_NAME.to_owned(),
            body: "existing message".to_owned(),
            own: true,
            ..Message::default()
        }],
        reached_start: true,
        detached: None,
    });
    while cmds.try_recv().is_ok() {}

    // --- Part 1: A4-4 5-second SessionRestarting backoff ---
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert!(!app.is_demo());
    assert!(!app.worker_live());
    assert!(app.worker_restarting());

    app.composer.set_text("typed during backoff");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "typed during backoff");
    assert_eq!(app.messages().len(), 1);
    assert!(
        cmds.try_recv().is_err(),
        "Send must not fire during backoff"
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Not connected")),
        "expected Not connected toast: {:?}",
        app.toast
    );

    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(
        app.messages().len(),
        1,
        "message must not be deleted locally"
    );
    assert!(cmds.try_recv().is_err());

    // --- Part 2: Worker crash (self.matrix = None) ---
    app.on_worker_crashed(true);
    assert!(
        !app.is_demo(),
        "worker crash must never flip app into demo mode"
    );

    app.composer.set_text("typed while crashed");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "typed while crashed");
    assert_eq!(
        app.messages().len(),
        1,
        "crashed live app must NOT push a fake local demo message"
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Not connected")),
        "expected Not connected toast on Send while crashed: {:?}",
        app.toast
    );

    // Files attached while crashed must stay in composer and not be "sent" locally.
    app.attach_files(vec![Chosen {
        source: Source::Bytes {
            name: "pic.png".to_owned(),
            mime: "image/png".to_owned(),
            data: vec![1, 2, 3].into(),
            small: None,
            video: None,
        },
        name: "pic.png".to_owned(),
        size: 3,
    }]);
    assert!(app.send_attachments());
    assert_eq!(app.attachments().len(), 1, "attachments must be kept");
    assert_eq!(app.composer.text(), "typed while crashed");
    assert_eq!(app.messages().len(), 1);

    // Delete/Redact refuses instead of locally removing the message.
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(app.messages().len(), 1);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Not connected")),
        "expected Not connected toast on Delete while crashed: {:?}",
        app.toast
    );

    // Settings -> Log out says connection must be restarted, NEVER "The demo has no account".
    app.open_modal(Modal::Settings(SettingsMenu::select_on(
        Setting::Logout,
        false,
        app.platform,
    )));
    app.change_setting(Setting::Logout, 0);
    let toast = app.toast.as_ref().map(|(t, _)| t.as_str()).unwrap_or("");
    assert!(
        !toast.contains("demo"),
        "Logout while crashed must not claim demo mode: {toast:?}"
    );
    assert!(
        toast.contains("Not connected"),
        "Logout while crashed must explain why: {toast:?}"
    );

    // Drafts edited while crashed flush once the respawned worker logs in.
    let (handle2, mut cmds2) = MatrixHandle::for_test();
    app.attach_worker(handle2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut emitted = Vec::new();
    while let Ok(cmd) = cmds2.try_recv() {
        emitted.push(cmd);
    }
    assert!(
        emitted.iter().any(
            |c| matches!(c, MatrixCmd::SaveDraft { text, .. } if text == "typed while crashed")
        ),
        "draft typed while worker was down must flush after restart: {emitted:?}"
    );
}

/// Restart resets verification flow counters (`newest`/`dismissed`)
/// so flow 1 from a respawned `Verifier` opens its popup; restores handed files to the
/// composer; resets `GlobalSearch`/`StickerPicker` spinners; and re-fetches open
/// `UserInfo` and `Pinned` modals.
#[test]
fn restart_resets_verify_flow_counter_restores_handed_files_and_refreshes_modals() {
    use crate::config::Config;
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, VerifyStage, VerifyUpdate,
    };
    use crate::modal::{Modal, PinnedPopup, StickerPicker};
    use crate::upload::{Chosen, Source};

    let (handle, mut cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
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
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));

    // Verification saw flow 3, and flow 1 was dismissed and ended unsigned earlier.
    app.verify.newest = 3;
    app.verify.dismissed = Some(1);
    app.verify.unsigned = Some(1);
    app.verify.deferred = true;
    app.open_modal(Modal::Verify(crate::verify::VerifyPopup::flow()));

    // Hand a file batch to the worker (in-flight when restart happens).
    app.composer.set_text("file caption");
    app.attach_files(vec![Chosen {
        source: Source::Bytes {
            name: "doc.pdf".to_owned(),
            mime: "application/pdf".to_owned(),
            data: vec![7, 8, 9].into(),
            small: None,
            video: None,
        },
        name: "doc.pdf".to_owned(),
        size: 3,
    }]);
    assert!(app.send_attachments());
    assert!(app.attachments().is_empty(), "file handed to worker");
    while cmds.try_recv().is_ok() {}

    // Restart session.
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert_eq!(app.verify.newest, 0);
    assert_eq!(app.verify.dismissed, None);
    assert_eq!(app.verify.unsigned, None);
    assert!(!app.verify.deferred);
    assert!(
        app.modal.is_none(),
        "stale Flow Verify popup must close on restart"
    );
    assert_eq!(
        app.attachments().len(),
        1,
        "handed file batch must return to composer instead of vanishing"
    );
    assert_eq!(app.composer.text(), "file caption");

    // Fresh LoggedIn followed by flow 1 from the new Verifier must open the popup.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
        flow: 1,
        peer: "Other device".to_owned(),
        own: true,
        one_device: false,
        this_device: false,
        peer_verified: false,
        stage: VerifyStage::Requested,
    }));
    // (It waits behind the caption that came back, and the status line opens it.)
    assert!(app.verify.deferred);
    app.perform(crate::action::Action::Verify(crate::verify::Button::Show));
    assert!(
        matches!(app.modal, Some(Modal::Verify(_))),
        "flow 1 after restart must open Verify popup (not be dropped as < old newest)"
    );

    // GlobalSearch and StickerPicker loading flags clear on restart.
    let mut gs = crate::app::global_search::GlobalSearch::new(1);
    gs.searching = true;
    gs.pending_at = Some(crate::time::Instant::now());
    app.open_modal(Modal::GlobalSearch(gs));
    app.clear_in_flight_for_restart();
    match &app.modal {
        Some(Modal::GlobalSearch(s)) => {
            assert!(!s.searching);
            assert!(s.pending_at.is_none());
        }
        _ => panic!("expected GlobalSearch modal"),
    }

    app.open_modal(Modal::Stickers(StickerPicker::new(
        "!a:x".to_owned(),
        "",
        &app.emotes.catalog,
        true,
    )));
    app.clear_in_flight_for_restart();
    match &app.modal {
        Some(Modal::Stickers(p)) => assert!(!p.loading),
        _ => panic!("expected Stickers modal"),
    }

    // Open Pinned modal is re-fetched on LoggedIn after restart.
    app.open_modal(Modal::Pinned(PinnedPopup::open(
        "!a:x".to_owned(),
        "Room A".to_owned(),
        true,
    )));
    while cmds.try_recv().is_ok() {}
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut refetched_pinned = false;
    while let Ok(cmd) = cmds.try_recv() {
        if matches!(cmd, MatrixCmd::FetchPinned { room_id } if room_id == "!a:x") {
            refetched_pinned = true;
        }
    }
    assert!(
        refetched_pinned,
        "open Pinned modal must re-fetch on restart"
    );

    // Open UserInfo modal is re-fetched on LoggedIn after restart.
    app.open_modal(Modal::UserInfo(Box::new(
        crate::people::UserInfoPopup::new(
            "@bob:x".to_owned(),
            Some("!a:x".to_owned()),
            None,
            None,
            false,
            0,
            1,
            1,
            true,
        ),
    )));
    while cmds.try_recv().is_ok() {}
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut refetched_user = false;
    while let Ok(cmd) = cmds.try_recv() {
        if matches!(cmd, MatrixCmd::FetchUserProfile { user_id, .. } if user_id == "@bob:x") {
            refetched_user = true;
        }
    }
    assert!(
        refetched_user,
        "open UserInfo modal must re-fetch on restart"
    );
}

/// After `attach_worker`, the worker remains `Restarting` (not live)
/// until `LoggedIn`, so commands in the startup window are cleanly refused without being
/// lost or duplicated on `LoggedIn`; and `LoggedIn` does not re-clear in-flight work.
#[test]
fn attach_worker_stays_not_live_until_logged_in_and_does_not_duplicate_files() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::upload::{Chosen, Source};

    let (handle1, _cmds1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle1),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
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
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));

    // Worker crashes -> shell respawns and calls `attach_worker`.
    app.on_worker_crashed(true);
    let (handle2, mut cmds2) = MatrixHandle::for_test();
    app.attach_worker(handle2);
    assert!(
        !app.worker_live(),
        "respawned worker must NOT count as live before LoggedIn"
    );
    assert!(app.worker_restarting());

    // Attempt to send a file with caption before LoggedIn arrives -> refused, nothing sent,
    // attachment & caption kept cleanly.
    app.composer.set_text("caption before login");
    app.attach_files(vec![Chosen {
        source: Source::Bytes {
            name: "pic.png".to_owned(),
            mime: "image/png".to_owned(),
            data: vec![1, 2, 3].into(),
            small: None,
            video: None,
        },
        name: "pic.png".to_owned(),
        size: 3,
    }]);
    assert!(app.send_attachments());
    assert!(
        cmds2.try_recv().is_err(),
        "must NOT send SendFiles while respawned worker has not emitted LoggedIn"
    );
    assert_eq!(app.attachments().len(), 1);
    assert_eq!(app.composer.text(), "caption before login");

    // Now LoggedIn arrives -> worker becomes live, single attachment remains (no duplication).
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(app.worker_live());
    assert_eq!(app.attachments().len(), 1);
    assert_eq!(app.composer.text(), "caption before login");

    // Now Enter actually sends it once.
    app.perform(Action::Send);
    assert!(app.attachments().is_empty());
    assert!(app.composer.is_empty());
}

/// Covers pagination and dig recovery across session restarts:
/// - a late `PaginateFailed` refused during `SessionRestarting` backoff does NOT
///   poison `auto_fill_failed` after `LoggedIn`, while an active load failure does;
/// - `clear_in_flight_for_restart` resets `auto_fill_failed`, cancels active viewer
///   dig (`viewer_loading_older() == false`), and stops find-bar dig with a clear note;
/// - `viewer_can_paginate_older()` is false while disconnected (`Restarting` / `Stopped`).
#[test]
fn restart_clears_auto_fill_viewer_and_search_dig_and_ignores_stale_paginate_failed() {
    use crate::action::{Action, Pane};
    use crate::config::Config;
    use crate::images::testing::remote_image;
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::modal::Modal;
    use crate::model::{ItemRef, Message};

    let key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));

    let (handle, _cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
        id: "!a:x".to_owned(),
        name: "Room A".to_owned(),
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
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    let generation = app.generation;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a:x".to_owned(),
        generation,
        messages: vec![Message {
            id: "$img".to_owned(),
            item: Some(ItemRef::Event("$img".to_owned())),
            sender: "Alice".to_owned(),
            body: "cat.png".to_owned(),
            image: Some(remote_image("mxc://x/pic", Some((100, 100)))),
            ..Message::default()
        }],
        reached_start: false,
        detached: None,
    });

    // 1. Live viewer dig + PaginateFailed while loading -> sets auto_fill_failed;
    // SessionRestarting clears both auto_fill_failed and viewer dig, and a late
    // PaginateFailed with the same generation must NOT re-poison auto_fill_failed.
    assert!(app.viewer_can_paginate_older());
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.on_event(key(KeyCode::Char('o')));
    app.on_event(key(KeyCode::Left));
    assert!(app.viewer_loading_older());
    assert!(app.timeline.loading_older);

    // A real failure while loading DOES set auto_fill_failed.
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation,
        newer: false,
    });
    assert!(app.timeline.auto_fill_failed);
    assert!(!app.timeline.loading_older);

    // Start a second dig, then hit SessionRestarting -> both clear; late PaginateFailed
    // from backoff leaves auto_fill_failed == false through LoggedIn.
    app.on_event(key(KeyCode::Left));
    assert!(app.viewer_loading_older());
    app.on_matrix(MatrixEvent::SessionRestarting);
    assert!(!app.timeline.auto_fill_failed);
    assert!(!app.timeline.loading_older);
    assert!(!app.viewer_loading_older());
    assert!(
        !app.viewer_can_paginate_older(),
        "viewer must not claim it can paginate during SessionRestarting"
    );
    app.on_matrix(MatrixEvent::PaginateFailed {
        generation,
        newer: false,
    });
    assert!(
        !app.timeline.auto_fill_failed,
        "late PaginateFailed after SessionRestarting must not poison auto_fill_failed"
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(!app.timeline.auto_fill_failed);
    app.on_event(key(KeyCode::Esc));

    // 2. Find-bar dig in progress when SessionRestarting arrives -> digging cleared
    // with a clear restart note instead of staying stuck on "looking in older messages…".
    app.perform(Action::Search);
    if let Some(Modal::Search(bar)) = &mut app.modal {
        bar.query.insert("needle");
    }
    app.on_event(key(KeyCode::Enter));
    if let Some(Modal::Search(bar)) = &app.modal {
        assert!(bar.digging > 0, "find bar should start digging while live");
    } else {
        panic!("expected Search modal");
    }
    app.on_matrix(MatrixEvent::SessionRestarting);
    if let Some(Modal::Search(bar)) = &app.modal {
        assert_eq!(bar.digging, 0, "restart must clear active find-bar dig");
        assert_eq!(
            bar.note,
            Some("connection restarted · Enter tries again"),
            "restart must tell the user Enter tries again"
        );
    } else {
        panic!("expected Search modal");
    }
    app.modal = None;

    // 3. Stopped worker also disables viewer_can_paginate_older().
    app.on_worker_crashed(false);
    assert!(!app.viewer_can_paginate_older());
}
