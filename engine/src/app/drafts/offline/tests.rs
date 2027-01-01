use crate::app::App;
use crate::app::drafts::tests::logged_in_to_a_and_b;

/// Quitting while the live worker is down persists both the open
/// composer draft AND drafts edited in other rooms during the outage to a private
/// (`0600`) profile file, and the next start restores and flushes them to the store.
#[test]
fn quitting_while_worker_down_persists_drafts_0600_and_restores_on_next_start() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir =
        std::env::temp_dir().join(format!("matrix-rat-pending-drafts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("pending-drafts.json");

    let make_rooms = || {
        vec![
            RoomSummary {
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
            },
            RoomSummary {
                id: "!b:x".to_owned(),
                name: "Room B".to_owned(),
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
            },
        ]
    };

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
    app.on_matrix(MatrixEvent::Rooms(make_rooms()));

    // Worker crashes into Stopped (e.g. fence/budget exhausted).
    app.on_worker_crashed(false);
    assert!(!app.worker_live());

    // Type in Room A and press Enter -> kept.
    app.composer.set_text("secret paragraph in room A");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "secret paragraph in room A");

    // Switch to Room B during the outage and write a second draft.
    app.show_room(1);
    app.composer.set_text("second draft in room B");

    // Quit while worker is down -> collect & persist privately (0600).
    let unsaved = app
        .take_unsaved_drafts_for_quit()
        .expect("must capture both rooms' offline drafts");
    assert_eq!(unsaved.owner, "@alice:x");
    assert_eq!(unsaved.drafts.len(), 2);
    let dbg = format!("{unsaved:?}");
    assert!(
        !dbg.contains("secret paragraph") && !dbg.contains("!a:x") && !dbg.contains("@alice:x"),
        "PendingDraftsFile Debug must never leak owner, text, or room IDs: {dbg}"
    );
    crate::app::write_pending_drafts(&file, &unsaved);
    assert!(file.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "pending-drafts.json must be owner-only 0600");
    }

    // Next start parses without deleting until flushed to the live LoggedIn worker.
    let loaded = match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
        crate::app::PendingDraftsLoad::Ready(drafts) => drafts,
        other => panic!("expected Ready drafts, got {other:?}"),
    };
    assert!(file.exists(), "loading must parse before deleting the file");
    assert_eq!(loaded.len(), 2);

    let (handle2, mut cmds2) = MatrixHandle::for_test();
    let mut app2 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle2),
        crate::theme::ColorScheme::Dark,
    );
    app2.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(app2.restore_and_flush_pending_drafts("@alice:x", loaded));
    app2.on_matrix(MatrixEvent::Rooms(make_rooms()));

    let mut saved_cmds = Vec::new();
    while let Ok(cmd) = cmds2.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            saved_cmds.push((room_id, text));
        }
    }
    assert!(
        saved_cmds.contains(&("!a:x".to_owned(), "secret paragraph in room A".to_owned())),
        "Room A draft must flush to worker store on next start: {saved_cmds:?}"
    );
    assert!(
        saved_cmds.contains(&("!b:x".to_owned(), "second draft in room B".to_owned())),
        "Room B draft must flush to worker store on next start: {saved_cmds:?}"
    );
    assert_eq!(app2.composer.text(), "secret paragraph in room A");
    app2.show_room(1);
    assert_eq!(app2.composer.text(), "second draft in room B");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Verifies in-memory `OfflineDrafts` survives `NeedReauth` and quit before login
/// (the real terminal shell defers reading `pending-drafts.json` until `LoggedIn`,
/// which is covered by the shell lifecycle test in `shell::terminal`).
#[test]
fn restored_offline_drafts_survive_need_reauth_and_quit_before_logged_in() {
    use crate::config::Config;
    use crate::matrix::{
        MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RoomCategory, RoomSummary,
    };

    let room = |id: &str| RoomSummary {
        id: id.to_owned(),
        name: id.to_owned(),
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
    };
    // Two rooms were written in while there was no worker; the next one is starting.
    let written_offline = || {
        let (handle, _commands) = MatrixHandle::for_test();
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
        app.on_matrix(MatrixEvent::Rooms(vec![room("!a:x"), room("!b:x")]));
        app.on_worker_crashed(true);
        app.composer.set_text("draft one");
        app.show_room(1);
        app.composer.set_text("draft two");
        app.save_draft();
        let (next, _commands) = MatrixHandle::for_test();
        app.attach_worker(next);
        app
    };

    // 1. Written offline -> NeedReauth -> quit -> both drafts are returned for quit write.
    let mut app1 = written_offline();
    app1.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:x".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    let persisted = app1
        .take_unsaved_drafts_for_quit()
        .expect("NeedReauth reset must keep offline drafts");
    assert_eq!(persisted.owner, "@alice:x");
    assert_eq!(persisted.drafts.len(), 2);

    // 2. Written offline -> quit before LoggedIn -> both drafts are returned for quit write.
    let early = written_offline()
        .take_unsaved_drafts_for_quit()
        .expect("quit before LoggedIn must preserve pending drafts");
    assert_eq!(early.owner, "@alice:x");
    assert_eq!(early.drafts.len(), 2);

    // 3. Within one run: crash -> type offline -> respawn hits NeedReauth -> quit keeps drafts.
    let (h3, _c3) = MatrixHandle::for_test();
    let mut app3 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h3),
        crate::theme::ColorScheme::Dark,
    );
    app3.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app3.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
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
    app3.on_worker_crashed(true);
    app3.composer.set_text("typed during outage");
    app3.save_draft();
    let (h4, _c4) = MatrixHandle::for_test();
    app3.attach_worker(h4);
    app3.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:x".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    assert!(
        !app3.worker_restarting(),
        "respawn landing on NeedReauth must clear restarting status"
    );
    let in_run = app3
        .take_unsaved_drafts_for_quit()
        .expect("in-run NeedReauth after crash must keep offline draft");
    assert_eq!(in_run.owner, "@alice:x");
    assert_eq!(in_run.drafts.len(), 1);
    assert_eq!(in_run.drafts[0].text, "typed during outage");
}

/// After account A's offline drafts flush, switching accounts via `NeedLogin` ->
/// `LoggedIn` as account B lets B record and persist its own offline drafts on crash.
#[test]
fn offline_drafts_owner_resets_across_account_switch() {
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let make_room = |id: &str| {
        vec![RoomSummary {
            id: id.to_owned(),
            name: "Room".to_owned(),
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
        }]
    };

    let (h1, _c1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    // Account A crashes, edits offline, reconnects and flushes.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(make_room("!a:x")));
    app.on_worker_crashed(true);
    app.composer.set_text("alice draft");
    app.save_draft();
    let (h2, _c2) = MatrixHandle::for_test();
    app.attach_worker(h2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    // Session ends for good -> user logs in as Bob.
    app.composer.take();
    app.save_draft();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@bob:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(make_room("!b:x")));
    app.on_worker_crashed(false);
    app.composer.set_text("bob offline draft");
    let payload = app
        .take_unsaved_drafts_for_quit()
        .expect("Bob's offline draft must be persisted after account switch");
    assert_eq!(payload.owner, "@bob:x");
    assert_eq!(payload.drafts.len(), 1);
    assert_eq!(payload.drafts[0].room_id, "!b:x");
    assert_eq!(payload.drafts[0].text, "bob offline draft");
}

/// A draft of a room not open that the store refused, written again while the worker
/// is down, is kept with the drafts written then: a quit writes it to disk.
#[test]
fn a_refused_draft_written_again_while_the_worker_is_down_is_kept_for_quit() {
    use crate::matrix::MatrixEvent;
    const DRAFT: &str = "notes for room A";

    let (mut app, _commands) = logged_in_to_a_and_b();
    app.composer.set_text(DRAFT);
    app.show_room(1);
    let save = app.hand_over_for_test("!a:x", None);
    app.on_matrix(MatrixEvent::DraftNotSaved {
        room_id: "!a:x".to_owned(),
        thread: None,
        save,
    });
    app.on_worker_crashed(false);
    app.save_idle_draft(std::time::Duration::ZERO);

    let kept = app
        .take_unsaved_drafts_for_quit()
        .expect("the draft must be kept");
    assert!(
        kept.drafts
            .iter()
            .any(|draft| draft.room_id == "!a:x" && draft.text == DRAFT),
        "{:?}",
        kept.drafts
    );
}

/// Older session `SaveDraft`s (> 10 s before crash) are kept in memory for reconnect
/// re-sync only and are NEVER written in plain text to `pending-drafts.json` on quit,
/// whereas recent saves and offline edits ARE written.
#[test]
fn old_session_drafts_stay_out_of_plaintext_quit_file_but_recent_and_offline_persist() {
    use std::time::Duration;

    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let room = |id: &str| RoomSummary {
        id: id.to_owned(),
        name: id.to_owned(),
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
    };

    // 1. Quit while down: old draft excluded, recent + offline edit included.
    let (h1, _c1) = MatrixHandle::for_test();
    let mut app1 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    app1.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app1.on_matrix(MatrixEvent::Rooms(vec![
        room("!old:x"),
        room("!recent:x"),
        room("!offline:x"),
    ]));
    app1.composer.set_text("old saved draft");
    app1.save_draft();
    let save = app1.hand_over_for_test("!old:x", None);
    app1.on_matrix(MatrixEvent::DraftSaved {
        room_id: "!old:x".to_owned(),
        thread: None,
        save,
    });
    app1.age_sent_draft_for_test("!old:x", Duration::from_secs(60));
    app1.show_room(1);
    app1.composer.set_text("just saved draft");
    app1.save_draft();
    app1.on_worker_crashed(false);
    app1.show_room(2);
    app1.composer.set_text("edited offline");
    let payload = app1
        .take_unsaved_drafts_for_quit()
        .expect("recent and offline drafts must persist");
    let ids: Vec<&str> = payload.drafts.iter().map(|d| d.room_id.as_str()).collect();
    assert!(
        !ids.contains(&"!old:x"),
        "old session draft must NOT land in plaintext quit file: {ids:?}"
    );
    assert!(ids.contains(&"!recent:x"));
    assert!(ids.contains(&"!offline:x"));

    // 2. Reconnect without quit: old draft is still re-sent in memory.
    let (h2, _c2) = MatrixHandle::for_test();
    let mut app2 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h2),
        crate::theme::ColorScheme::Dark,
    );
    app2.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app2.on_matrix(MatrixEvent::Rooms(vec![room("!old:x")]));
    app2.composer.set_text("old saved draft");
    app2.save_draft();
    app2.age_sent_draft_for_test("!old:x", Duration::from_secs(60));
    app2.on_worker_crashed(true);
    let (h3, mut c3) = MatrixHandle::for_test();
    app2.attach_worker(h3);
    app2.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut resent = Vec::new();
    while let Ok(cmd) = c3.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            resent.push((room_id, text));
        }
    }
    assert!(
        resent
            .iter()
            .any(|(r, t)| r == "!old:x" && t == "old saved draft"),
        "reconnect must still re-send old draft from memory: {resent:?}"
    );
}

/// `NeedReauth` stashes unsaved open composer text (typed before the 3 s idle save)
/// into `offline_drafts` so quitting before reauth still persists it.
#[test]
fn need_reauth_stashes_unsaved_open_composer_draft_before_reset() {
    use crate::config::Config;
    use crate::matrix::{
        MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RoomCategory, RoomSummary,
    };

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
    // Type text without waiting for IDLE or calling save_draft().
    app.composer.set_text("typed two seconds before reauth");
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:x".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "expired".into(),
    });
    assert!(app.composer.is_empty());
    let payload = app
        .take_unsaved_drafts_for_quit()
        .expect("unsaved composer text before NeedReauth must survive reset");
    assert_eq!(payload.owner, "@alice:x");
    assert_eq!(payload.drafts.len(), 1);
    assert_eq!(payload.drafts[0].text, "typed two seconds before reauth");
}
