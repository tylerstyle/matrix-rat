use crate::app::App;

#[test]
fn damaged_oversized_newer_and_symlink_pending_drafts_are_handled_safely() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-safety-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");

    // 1. Corrupt JSON is set aside as pending-drafts.json.damaged (never deleted unread).
    std::fs::write(&file, b"{corrupt json").unwrap();
    assert_eq!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::DamagedSetAside
    );
    assert!(!file.exists());
    assert_eq!(
        std::fs::read(dir.join("pending-drafts.json.damaged")).unwrap(),
        b"{corrupt json"
    );

    // 2. Oversized file (> 16 MiB) is rejected via bounded read and set aside.
    let oversized = vec![b'x'; 16 * 1024 * 1024 + 64];
    std::fs::write(&file, &oversized).unwrap();
    assert_eq!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::DamagedSetAside
    );
    assert!(!file.exists());
    assert!(dir.join("pending-drafts.json.damaged.1").exists());

    // 3. Newer schema version is left untouched and locked.
    let newer = br#"{"version":99,"owner":"@alice:x","drafts":[]}"#;
    std::fs::write(&file, newer).unwrap();
    assert_eq!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::Locked
    );
    assert_eq!(std::fs::read(&file).unwrap(), newer);
    let _ = std::fs::remove_file(&file);

    // 4. Symlink is refused without reading or removing the target.
    #[cfg(unix)]
    {
        let target = dir.join("elsewhere.txt");
        std::fs::write(&target, b"do not touch").unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert_eq!(
            crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
            crate::app::PendingDraftsLoad::Locked
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"do not touch");
        let _ = std::fs::remove_file(&file);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A `pending-drafts.json` load arriving when the worker is not live (e.g. `LoggedIn`
/// and `WorkerCrashed` in the same batch) merges nothing; after an offline edit and
/// respawn `LoggedIn`, both texts are kept and the file is never applied twice.
#[test]
fn pending_drafts_file_never_merges_while_down_or_twice_in_one_run() {
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let make_room = || {
        vec![RoomSummary {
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
        }]
    };
    let on_disk = vec![crate::app::drafts::PendingDraft {
        room_id: "!b:x".to_owned(),
        thread: None,
        text: "old disk draft".to_owned(),
        below_stored: false,
    }];

    let (h1, _c1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    // LoggedIn and WorkerCrashed arrive in one drained batch.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(make_room()));
    app.on_worker_crashed(true);
    // Taking load user while worker is down returns None, and even a direct call to
    // restore_and_flush_pending_drafts must refuse without merging.
    assert!(app.take_pending_drafts_load_user().is_none());
    assert!(!app.restore_and_flush_pending_drafts("@alice:x", on_disk.clone()));

    // User edits room B during the outage.
    app.composer.set_text("newer offline edit");
    app.save_draft();

    // Respawn + LoggedIn flushes the newer edit, then puts the disk file's text above it,
    // and never applies the file a second time.
    let (h2, mut c2) = MatrixHandle::for_test();
    app.attach_worker(h2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(app.restore_and_flush_pending_drafts("@alice:x", on_disk.clone()));
    let both = "old disk draft\n\nnewer offline edit";
    assert_eq!(app.composer.text(), both);
    let mut saves = Vec::new();
    while let Ok(cmd) = c2.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            saves.push((room_id, text));
        }
    }
    assert_eq!(
        saves,
        vec![
            ("!b:x".to_owned(), "newer offline edit".to_owned()),
            ("!b:x".to_owned(), both.to_owned())
        ],
        "neither draft may be lost on the way to the store"
    );
    // A second LoggedIn (e.g. if unlink failed) must not schedule or merge the file again.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    assert!(app.take_pending_drafts_load_user().is_none());
    assert!(!app.restore_and_flush_pending_drafts("@alice:x", on_disk));
    assert_eq!(app.composer.text(), both);
}

/// A drafts file read while the worker is down is not merged yet, but it is kept: a
/// quit before the merge writes its drafts back above this run's offline edits.
#[test]
fn a_drafts_file_read_while_down_is_written_back_with_offline_edits_at_quit() {
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let room = |id: &str, name: &str| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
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
    let on_disk = vec![
        crate::app::drafts::PendingDraft {
            room_id: "!b:x".to_owned(),
            thread: None,
            text: "text for B".to_owned(),
            below_stored: false,
        },
        crate::app::drafts::PendingDraft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "older text for A".to_owned(),
            below_stored: false,
        },
    ];
    let (h1, _c1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
        crate::theme::ColorScheme::Dark,
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        room("!a:x", "Room A"),
        room("!b:x", "Room B"),
    ]));
    app.on_worker_crashed(false);
    assert!(!app.restore_and_flush_pending_drafts("@alice:x", on_disk));
    app.composer.set_text("text for A");
    // Nothing to read again at quit: what was read is held.
    assert!(app.pending_drafts_to_read_before_quit().is_none());
    let payload = app
        .take_unsaved_drafts_for_quit()
        .expect("the quit writes the drafts");
    let mut texts: Vec<(&str, &str)> = payload
        .drafts
        .iter()
        .map(|d| (d.room_id.as_str(), d.text.as_str()))
        .collect();
    texts.sort();
    assert_eq!(
        texts,
        vec![
            ("!a:x", "older text for A\n\ntext for A"),
            ("!b:x", "text for B")
        ],
        "the file's B stays, and its A above this run's edit"
    );
}

/// The drafts file's text for the open room takes the place of a composer that only
/// shows the store's older draft of that room: shown once, not merged, and saved.
#[test]
fn drafts_file_text_replaces_an_untouched_stored_draft_in_the_open_composer() {
    use crate::config::Config;
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let (h1, mut c1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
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
    // The store's draft arrives first and is shown, untouched.
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: "See you".to_owned(),
    });
    assert_eq!(app.composer.text(), "See you");
    while c1.try_recv().is_ok() {}

    let file = vec![crate::app::drafts::PendingDraft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: "See you at 6, bring the keys".to_owned(),
        below_stored: false,
    }];
    assert!(app.restore_and_flush_pending_drafts("@alice:x", file));
    assert_eq!(app.composer.text(), "See you at 6, bring the keys");
    let mut saves = Vec::new();
    while let Ok(cmd) = c1.try_recv() {
        if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
            saves.push((room_id, text));
        }
    }
    assert_eq!(
        saves,
        vec![("!a:x".to_owned(), "See you at 6, bring the keys".to_owned())]
    );
    // Nothing more goes to the store at the next pause: it holds what is shown.
    app.save_draft();
    assert!(c1.try_recv().is_err());
}

/// What the user typed over the store's draft stays, below the file's text.
#[test]
fn drafts_file_text_never_replaces_text_the_user_typed_in_the_open_composer() {
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let (h1, _c1) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h1),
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
    app.on_matrix(MatrixEvent::Draft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: "See you".to_owned(),
    });
    app.composer.set_text("See you soon");
    app.note_draft();
    let file = vec![crate::app::drafts::PendingDraft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: "an older text from the file".to_owned(),
        below_stored: false,
    }];
    app.restore_and_flush_pending_drafts("@alice:x", file);
    assert_eq!(
        app.composer.text(),
        "an older text from the file\n\nSee you soon"
    );
}
