use super::super::worker::{MATRIX_BATCH, WorkerLoopState, drain_matrix_events};
use super::PendingDraftsIo;
use crate::app::App;
use crate::matrix::MatrixEvent;

/// What the loop does as `user` logs in: the file is read, and then the app hears of it.
async fn log_in(app: &mut App, io: &mut PendingDraftsIo, user: &str) {
    let login = MatrixEvent::LoggedIn {
        user_id: user.to_owned(),
    };
    io.start_requested(app, Some(&login));
    let loaded = io.loaded.recv().await.expect("the load answers");
    io.on_loaded(app, loaded);
    assert!(app.drafts_file_before(&login).is_none(), "it is read");
    app.on_matrix(login);
    io.start_requested(app, None);
}

/// What the loop does with the file after that, to its end.
async fn change_what_is_to_be_changed(app: &mut App, path: &std::path::Path) {
    let mut io = PendingDraftsIo::new(path.to_path_buf());
    io.start_requested(app, None);
    assert!(!io.in_flight, "nobody logs in");
    while io.changed().await.is_some() {}
}

/// A quit while the worker is down, and `pending-drafts.json` was not read for the login: the
/// quit reads the file first and writes back what it held with this run's edit.
#[tokio::test]
async fn quitting_while_down_keeps_an_unread_drafts_file_with_this_runs_edits() {
    use super::super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-unread-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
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
    let app = |rooms: Vec<RoomSummary>| {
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
        app.on_matrix(MatrixEvent::Rooms(rooms));
        app
    };

    // Run 1 quits while down with a draft for B.
    let mut run1 = app(vec![room("!b:x", "Room B")]);
    run1.on_worker_crashed(false);
    run1.composer.set_text("text for B");
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut run1, &file).await;
    assert!(file.exists());

    // Run 2: an edit in A, then a quit while still down.
    let mut run2 = app(vec![room("!a:x", "Room A"), room("!b:x", "Room B")]);
    run2.on_worker_crashed(false);
    let mut io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
    io.start_requested(&mut run2, None);
    assert!(!io.in_flight, "nobody logs in");
    run2.composer.set_text("text for A");
    io.finish_at_quit(&mut run2).await;
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut run2, &file).await;

    let loaded = crate::app::load_pending_drafts_for_user(&file, "@alice:x");
    let crate::app::PendingDraftsLoad::Ready(mut drafts) = loaded else {
        panic!("the file must still be Alice's and readable");
    };
    drafts.sort_by(|a, b| a.room_id.cmp(&b.room_id));
    let texts: Vec<(&str, &str)> = drafts
        .iter()
        .map(|d| (d.room_id.as_str(), d.text.as_str()))
        .collect();
    assert_eq!(texts, vec![("!a:x", "text for A"), ("!b:x", "text for B")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Quit while `pending-drafts.json` is being read for a login, of which the app has not heard yet:
/// nothing was written in this run, and the file stays as it is, whether it was read by then or not
/// (a slow disk).
#[tokio::test]
async fn a_quit_while_the_drafts_file_is_read_leaves_it_as_it_is() {
    use super::super::Config;
    use crate::matrix::{MatrixHandle, matrix_event_channel};

    let dir = crate::notify::tests::TempDir::new("pending-drafts-quit-while-read");
    let file = dir.0.join("pending-drafts.json");
    let written = r#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"kept"}]}"#;
    for answers in [false, true] {
        std::fs::write(&file, written).unwrap();
        let (matrix, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix.clone()),
            crate::theme::ColorScheme::Dark,
        );
        let (events, received) = matrix_event_channel();
        let login = || MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        };
        let mut worker = crate::shell::terminal::WorkerLoopState {
            matrix: Some(matrix),
            events: Some(received),
            alive: true,
            held: crate::shell::terminal::external_editor::HeldEvents::default(),
            budget: crate::shell::terminal::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        worker.held.push(login());
        let mut io = PendingDraftsIo::new(file.clone());
        if answers {
            io.start_requested(&mut app, worker.held.peek());
        }
        io.in_flight = true;
        drop(events);
        crate::shell::terminal::finish_drafts_and_worker_at_quit(
            &mut app, worker, io, &file, false,
        )
        .await;
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            written,
            "{answers}"
        );
    }
}

#[tokio::test]
async fn pending_drafts_shell_lifecycle_survives_blocked_reauth_early_quit_and_flushes_on_login() {
    use super::super::{App, Config};
    use crate::matrix::{Hold, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-shell-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");

    let make_rooms = || {
        vec![RoomSummary {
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
        }]
    };

    // Run 1: crash, type offline draft, quit -> persisted with @alice:x owner.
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
    app1.on_matrix(MatrixEvent::Rooms(make_rooms()));
    app1.on_worker_crashed(false);
    app1.composer.set_text("unsent draft text");
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut app1, &file).await;
    let saved_bytes = std::fs::read(&file).expect("file written at quit");

    // Run 2a: Blocked { Newer } + quit -> file untouched byte-for-byte.
    let (h2, _c2) = MatrixHandle::for_test();
    let mut app2 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h2),
        crate::theme::ColorScheme::Dark,
    );
    app2.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "newer version".to_owned(),
    });
    change_what_is_to_be_changed(&mut app2, &file).await;
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut app2, &file).await;
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved_bytes,
        "Blocked{{Newer}} must leave pending-drafts.json untouched"
    );

    // Run 2b: Quit before LoggedIn -> file untouched.
    let (h3, _c3) = MatrixHandle::for_test();
    let mut app3 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h3),
        crate::theme::ColorScheme::Dark,
    );
    change_what_is_to_be_changed(&mut app3, &file).await;
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut app3, &file).await;
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved_bytes,
        "quitting before LoggedIn must leave pending-drafts.json untouched"
    );

    // Run 2c: Different account (@bob:x) logs in -> does NOT flush Alice's drafts and
    // does NOT delete Alice's file.
    let (h4, mut c4) = MatrixHandle::for_test();
    let mut app4 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h4),
        crate::theme::ColorScheme::Dark,
    );
    let mut io = PendingDraftsIo::new(file.clone());
    log_in(&mut app4, &mut io, "@bob:x").await;
    while io.changed().await.is_some() {}
    let mut bob_drafts = Vec::new();
    while let Ok(cmd) = c4.try_recv() {
        if let MatrixCmd::SaveDraft { text, .. } = cmd {
            bob_drafts.push(text);
        }
    }
    assert!(
        bob_drafts.is_empty(),
        "different account must never receive Alice's drafts: {bob_drafts:?}"
    );
    assert!(file.exists(), "Alice's file must stay on disk for @alice:x");

    // Run 2d: @alice:x logs in -> flushed to live worker, applied to composer, then deleted
    // once the store has said that it holds the draft.
    let (h5, mut c5) = MatrixHandle::for_test();
    let mut app5 = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h5),
        crate::theme::ColorScheme::Dark,
    );
    let mut io = PendingDraftsIo::new(file.clone());
    log_in(&mut app5, &mut io, "@alice:x").await;
    app5.on_matrix(MatrixEvent::Rooms(make_rooms()));
    while io.changed().await.is_some() {}
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved_bytes,
        "pending-drafts.json must stay until the store holds what is in it"
    );
    let mut alice_drafts = Vec::new();
    while let Ok(cmd) = c5.try_recv() {
        if let MatrixCmd::SaveDraft {
            room_id,
            text,
            save,
            ..
        } = cmd
        {
            app5.on_matrix(MatrixEvent::DraftSaved {
                room_id: room_id.clone(),
                thread: None,
                save,
            });
            alice_drafts.push((room_id, text));
        }
    }
    change_what_is_to_be_changed(&mut app5, &file).await;
    assert!(
        !file.exists(),
        "pending-drafts.json must be removed once stored for @alice:x"
    );
    assert_eq!(
        alice_drafts,
        vec![("!a:x".to_owned(), "unsent draft text".to_owned())]
    );
    assert_eq!(app5.composer.text(), "unsent draft text");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A quit right after the start: the drafts file goes only if the store has said that it
/// holds its drafts, be it as the app closes. Else it stays, with what they are now.
#[tokio::test]
async fn a_quit_leaves_the_drafts_file_until_the_store_holds_its_drafts() {
    use super::super::{App, Config};
    use crate::app::PendingDraftsLoad::{Missing, Ready};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, matrix_event_channel};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-stored-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    for stored in [false, true] {
        std::fs::write(
            &file,
            br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"kept"}]}"#,
        )
        .unwrap();
        let (matrix, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix.clone()),
            crate::theme::ColorScheme::Dark,
        );
        let mut io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
        log_in(&mut app, &mut io, "@alice:x").await;

        let (events, received) = matrix_event_channel();
        let handed = std::iter::from_fn(|| commands.try_recv().ok());
        let handed = handed.filter_map(|command| match command {
            MatrixCmd::SaveDraft { save, .. } => Some(save),
            _ => None,
        });
        let save = handed.last().expect("the draft was handed over");
        if stored {
            let _ = events.send(MatrixEvent::DraftSaved {
                room_id: "!a:x".to_owned(),
                thread: None,
                save,
            });
        }
        drop(events);
        let worker = crate::shell::terminal::WorkerLoopState {
            matrix: Some(matrix),
            events: Some(received),
            alive: true,
            held: crate::shell::terminal::external_editor::HeldEvents::default(),
            budget: crate::shell::terminal::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        crate::shell::terminal::finish_drafts_and_worker_at_quit(
            &mut app, worker, io, &file, false,
        )
        .await;
        match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
            Ready(drafts) => {
                assert!(!stored);
                assert_eq!(drafts.len(), 1);
                assert_eq!(drafts[0].text, "kept");
            }
            Missing => assert!(stored),
            _ => panic!("the file is gone, or readable"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The next start with the account tells of drafts that did not fit into the drafts file, once.
/// A run in between that only reads the file as it closes says nothing, and leaves that to
/// the next. Of a file that cannot be read the user is told as well.
#[tokio::test]
async fn a_start_tells_of_drafts_that_are_not_back() {
    use super::super::{App, Config, PendingDraftsIo};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::modal::Modal;

    let dir = crate::notify::tests::TempDir::new("pending-drafts-not-back");
    let file = dir.0.join("pending-drafts.json");
    let app = || {
        let (matrix, _commands) = MatrixHandle::for_test();
        App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix),
            crate::theme::ColorScheme::Dark,
        )
    };
    let login = |user: &str| MatrixEvent::LoggedIn {
        user_id: user.to_owned(),
    };
    // What a start says once it has read the file.
    let starts = async || {
        let (mut app, mut io) = (app(), PendingDraftsIo::new(file.clone()));
        log_in(&mut app, &mut io, "@alice:x").await;
        match app.modal.take() {
            Some(Modal::Toast(note)) => note.text.clone(),
            _ => String::new(),
        }
    };
    // As 1.9.4 wrote it, which knew no limit.
    let draft = |n| format!(r#"{{"room_id":"!{n}:x","thread":null,"text":"draft {n}"}}"#);
    let drafts: Vec<String> = (0..501).map(draft).collect();
    let drafts = drafts.join(",");
    let written = format!(r#"{{"version":1,"owner":"@alice:x","drafts":[{drafts}]}}"#);
    std::fs::write(&file, written).unwrap();

    // Not read for the login, it is read at the quit.
    let mut down = app();
    down.on_matrix(login("@alice:x"));
    down.on_worker_crashed(false);
    let io = PendingDraftsIo::new(file.clone());
    io.finish_at_quit(&mut down).await;
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut down, &file).await;
    let there = |end: &str| dir.0.join(format!("pending-drafts.json{end}")).exists();
    assert!(there("") && there(".left-out") && !there(".kept"));

    let said = starts().await;
    assert!(said.contains("pending-drafts.json.kept"), "{said}");
    assert!(there(".kept") && !there(".left-out"));
    assert_eq!(starts().await, "", "it was told already");

    std::fs::write(&file, "{").unwrap();
    let said = starts().await;
    assert!(said.contains("pending-drafts.json.damaged"), "{said}");
    assert_eq!(starts().await, "");

    // The session is over as soon as it has begun: neither the login form nor the next account
    // hears of these files.
    std::fs::write(&file, "{").unwrap();
    std::fs::write(dir.0.join("pending-drafts.json.left-out"), "texts").unwrap();
    let (mut app, mut io) = (app(), PendingDraftsIo::new(file.clone()));
    io.start_requested(&mut app, Some(&login("@alice:x")));
    let loaded = io.loaded.recv().await.expect("the load answers");
    io.on_loaded(&mut app, loaded);
    io.start_requested(&mut app, None);
    assert!(app.modal.is_none(), "nobody is logged in yet");
    app.on_matrix(login("@alice:x"));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    io.start_requested(&mut app, None);
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    log_in(&mut app, &mut io, "@bob:x").await;
    app.on_tick();
    assert!(app.modal.is_none());
}

/// The session of one account ends, another one logs in, and both quit with a draft that could
/// not be stored. Each has their own back, as often as they come, and only that.
#[tokio::test]
async fn the_drafts_of_two_accounts_come_back_to_each() {
    use super::super::{App, Config};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = crate::notify::tests::TempDir::new("pending-drafts-two-accounts");
    let file = dir.0.join("pending-drafts.json");
    let room = RoomSummary {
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
    };
    // What is put back for `user`, who then quits without a worker.
    let runs = async |user: &str, writes: Option<&str>| {
        let (matrix, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix),
            crate::theme::ColorScheme::Dark,
        );
        let mut io = PendingDraftsIo::new(file.clone());
        log_in(&mut app, &mut io, user).await;
        app.on_matrix(MatrixEvent::Rooms(vec![room.clone()]));
        while io.changed().await.is_some() {}
        let mut back = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::SaveDraft { text, .. } = command {
                back.push(text);
            }
        }
        app.on_worker_crashed(false);
        if let Some(text) = writes {
            app.composer.set_text(text);
        }
        crate::shell::terminal::persist_pending_drafts_on_quit(&mut app, &file).await;
        back
    };
    let nothing: [&str; 0] = [];
    assert_eq!(runs("@alice:x", Some("of alice")).await, nothing);
    assert_eq!(runs("@bob:x", Some("of bob")).await, nothing);
    for _ in 0..2 {
        assert_eq!(runs("@alice:x", None).await, ["of alice"]);
        assert_eq!(runs("@bob:x", None).await, ["of bob"]);
    }
}

/// The store has the drafts of one account, and by then the file of another has taken the
/// place of theirs: theirs goes, and that one is still there. So it is if they have none.
#[tokio::test]
async fn only_the_file_of_the_account_itself_goes_once_its_drafts_are_stored() {
    let of = |owner: &str| {
        format!(
            r#"{{"version":1,"owner":"{owner}","drafts":[{{"room_id":"!a:x","thread":null,"text":"text"}}]}}"#
        )
    };
    for has_one in [true, false] {
        let dir = crate::notify::tests::TempDir::new("pending-drafts-whose");
        let file = dir.0.join("pending-drafts.json");
        std::fs::write(&file, of("@bob:x")).unwrap();
        if has_one {
            let beside = dir.0.join("pending-drafts.json.other-account");
            std::fs::write(beside, of("@alice:x")).unwrap();
        }
        let mut left: crate::app::PendingDraftsFile =
            serde_json::from_str(&of("@alice:x")).unwrap();
        left.drafts.clear();
        crate::shell::terminal::leave_pending_drafts_bounded(file, left).await;
        let there = std::fs::read_dir(&dir.0).unwrap();
        let there = there.map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap());
        assert_eq!(there.collect::<Vec<_>>(), [of("@bob:x")]);
    }
}

/// A read may put another file in the place of `pending-drafts.json`, and a change is made
/// for the one that was there: never both at once.
#[tokio::test]
async fn the_drafts_file_is_never_read_and_changed_at_once() {
    use super::super::{App, Config, PendingDraftsIo};
    use crate::matrix::{MatrixEvent, MatrixHandle};

    let dir = crate::notify::tests::TempDir::new("pending-drafts-in-turn");
    let (matrix, _commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(matrix),
        crate::theme::ColorScheme::Dark,
    );
    let login = MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    };
    let mut io = PendingDraftsIo::new(dir.0.join("pending-drafts.json"));
    let (ends, ended) = tokio::sync::oneshot::channel::<()>();
    io.change.spawn(async move {
        let _ = ended.await;
    });
    io.start_requested(&mut app, Some(&login));
    assert!(!io.in_flight, "the change comes first");
    drop(ends);
    io.changed().await;
    io.start_requested(&mut app, Some(&login));
    assert!(io.in_flight);

    // The file is to go as the read is under way.
    app.on_matrix(MatrixEvent::LoggedOut);
    io.start_requested(&mut app, None);
    assert!(io.change.is_empty(), "the read comes first");
    let loaded = io.loaded.recv().await.expect("the load answers");
    io.on_loaded(&mut app, loaded);
    io.start_requested(&mut app, None);
    assert!(!io.change.is_empty());
}

/// The session has ended, and the app is closed at the login screen before the worker has
/// said what the store has. It says so as the app closes: then no text is left in a file that
/// anybody can read. If it does not, the file has it.
#[tokio::test]
async fn a_quit_at_the_login_screen_leaves_only_drafts_the_store_does_not_have() {
    use super::super::{App, Config};
    use crate::app::PendingDraftsLoad::{Missing, Ready};
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, matrix_event_channel,
    };

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-login-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    for kept in [false, true] {
        let (matrix, mut commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(matrix.clone()),
            crate::theme::ColorScheme::Dark,
        );
        let me = "@alice:x".to_owned();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: me.clone(),
        });
        app.no_pending_drafts_file(&me);
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Ann".to_owned(),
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
        app.perform(crate::action::Action::OpenRoom(0));
        app.perform(crate::action::Action::Focus(crate::action::Pane::Composer));
        app.on_event(crate::input::InputEvent::Paste("begun".to_owned()));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let (events, received) = matrix_event_channel();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::KeepDrafts {
                user_id, drafts, ..
            } = command
            {
                assert_eq!(drafts.len(), 1);
                let places = drafts.into_iter().map(|it| (it.room_id, it.thread));
                let places = places.collect();
                if kept {
                    let noted = false;
                    let kept = MatrixEvent::DraftsKept {
                        user_id,
                        places,
                        noted,
                    };
                    let _ = events.send(kept);
                }
            }
        }
        drop(events);
        let worker = crate::shell::terminal::WorkerLoopState {
            matrix: Some(matrix),
            events: Some(received),
            alive: true,
            held: crate::shell::terminal::external_editor::HeldEvents::default(),
            budget: crate::shell::terminal::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        let io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
        crate::shell::terminal::finish_drafts_and_worker_at_quit(
            &mut app, worker, io, &file, false,
        )
        .await;
        match crate::app::load_pending_drafts_for_user(&file, &me) {
            Ready(drafts) => {
                assert!(!kept);
                assert_eq!((drafts.len(), &*drafts[0].text), (1, "begun"));
            }
            Missing => assert!(kept),
            _ => panic!("the file can be read"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The app is quit while the worker is down. The store holds this run's newer draft, so
/// there is nothing to write: the older drafts file, which was read for that, goes, or the
/// next start would put its text over the newer one. A file of another account, or of a
/// newer version, stays as it is.
#[tokio::test]
async fn a_quit_with_nothing_to_write_removes_the_drafts_file_it_has_read_and_no_other() {
    use super::super::{App, Config};
    use crate::action::Action;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-read-quit-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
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
    let one_of = |version: u32, owner: &str| {
        format!(
            r#"{{"version":{version},"owner":"{owner}","drafts":[{{"room_id":"!a:x","thread":null,"text":""}}]}}"#
        )
    };
    for (written, goes) in [
        (one_of(1, "@alice:x"), true),
        (one_of(1, "@bob:x"), false),
        (one_of(999, "@alice:x"), false),
    ] {
        std::fs::write(&file, &written).unwrap();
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
        app.on_matrix(MatrixEvent::Draft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "old".to_owned(),
        });
        app.composer.set_text("a newer one");
        app.perform(Action::OpenRoom(1));
        let save = app.hand_over_for_test("!a:x", None);
        app.on_matrix(MatrixEvent::DraftSaved {
            room_id: "!a:x".to_owned(),
            thread: None,
            save,
        });
        app.age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        app.on_worker_crashed(false);

        let io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
        let worker = crate::shell::terminal::WorkerLoopState {
            matrix: None,
            events: None,
            alive: false,
            held: crate::shell::terminal::external_editor::HeldEvents::default(),
            budget: crate::shell::terminal::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        crate::shell::terminal::finish_drafts_and_worker_at_quit(
            &mut app, worker, io, &file, false,
        )
        .await;
        let left = std::fs::read_to_string(&file).ok();
        assert_eq!(left, (!goes).then_some(written));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The folder did not answer in time as the app started, and it does as the app is quit: the file
/// is read then, and has what was written since as well. One of a newer version stays as it is.
#[tokio::test]
async fn a_quit_reads_the_drafts_file_that_was_late() {
    use super::super::{App, Config};
    use crate::action::{Action, Pane};
    use crate::input::InputEvent;
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-late-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    for (version, text) in [(1, "from before\n\nmine"), (999, "from before")] {
        let written = format!(
            r#"{{"version":{version},"owner":"@alice:x","drafts":[{{"room_id":"!a:x","thread":null,"text":"from before"}}]}}"#
        );
        std::fs::write(&file, &written).unwrap();
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.drafts_file_was_read("@alice:x", None);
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
        app.on_worker_crashed(false);
        app.perform(Action::Focus(Pane::Composer));
        app.on_event(InputEvent::Paste("mine".to_owned()));

        let io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
        let worker = crate::shell::terminal::WorkerLoopState {
            matrix: None,
            events: None,
            alive: false,
            held: crate::shell::terminal::external_editor::HeldEvents::default(),
            budget: crate::shell::terminal::WorkerRestartBudget::default(),
            restart_at: None,
            dying_client: None,
            fence_deadline: None,
        };
        crate::shell::terminal::finish_drafts_and_worker_at_quit(
            &mut app, worker, io, &file, false,
        )
        .await;
        let left = std::fs::read_to_string(&file).unwrap();
        let left: serde_json::Value = serde_json::from_str(&left).unwrap();
        assert_eq!(left["drafts"][0]["text"], text);
        assert_eq!(left["drafts"].as_array().map(Vec::len), Some(1));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The folder does not answer before the app hears of a login. That waits for two things from there,
/// but not twice as long; and what was read by then counts.
#[tokio::test(start_paused = true)]
async fn a_slow_folder_has_one_limit_for_all_that_a_login_waits_for() {
    use std::time::Duration;

    use super::{PENDING_DRAFTS_IO_TIMEOUT, within_one_limit};

    let after = async |wait: Option<Duration>| match wait {
        Some(wait) => tokio::time::sleep(wait).await,
        None => std::future::pending().await,
    };
    let (soon, late) = (Duration::from_millis(100), Duration::from_millis(1900));
    for (first, second, read, others, in_all) in [
        (Some(soon), Some(soon), true, true, soon * 2),
        (Some(late), None, true, false, PENDING_DRAFTS_IO_TIMEOUT),
        (None, Some(soon), false, false, PENDING_DRAFTS_IO_TIMEOUT),
    ] {
        let begun = tokio::time::Instant::now();
        let reads = async {
            after(first).await;
            Some(())
        };
        let then = async |_: Option<&()>| {
            after(second).await;
            vec!["left out".to_owned()]
        };
        let (loaded, left_out) = within_one_limit(reads, then).await;
        assert_eq!((loaded.is_some(), !left_out.is_empty()), (read, others));
        assert_eq!(begun.elapsed(), in_all);
    }
}

/// The app is quit while the folder is being asked. If it has drafts that nobody else has, it waits
/// for the answer, which comes by the limit of the question, or that bit later which a timer may
/// be; and the folder is asked no second time, which would find the file here. Without an answer the
/// file stays as it is. Without anything to save the quit does not wait for one.
#[tokio::test(start_paused = true)]
async fn a_quit_hears_the_answer_of_the_folder_and_asks_it_nothing_twice() {
    use std::time::Duration;

    use super::super::{App, Config};
    use crate::app::PendingDraftsLoad;
    use crate::matrix::{MatrixHandle, RoomCategory, RoomSummary};

    let room = || RoomSummary {
        id: "!a:x".to_owned(),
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
    };
    let dir = crate::notify::tests::TempDir::new("pending-drafts-asked-once");
    let file = dir.0.join("pending-drafts.json");
    let written = r#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"from before"}]}"#;
    std::fs::write(&file, written).unwrap();
    let from_before = || crate::app::load_pending_drafts_for_user(&file, "@alice:x");
    let limit = super::PENDING_DRAFTS_IO_TIMEOUT;
    let (soon, a_bit) = (Duration::from_millis(100), Duration::from_millis(1));
    for (has_drafts, after, answer, left) in [
        (true, limit + a_bit, None, None),
        (
            true,
            limit + a_bit,
            Some(from_before()),
            Some("from before\n\nmine"),
        ),
        (true, soon, Some(PendingDraftsLoad::Missing), Some("mine")),
        (
            true,
            soon,
            Some(PendingDraftsLoad::OtherOwner),
            Some("mine"),
        ),
        (false, limit + a_bit, None, None),
    ] {
        let (handle, _commands) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.drafts_file_was_read("@alice:x", None);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![room()]));
        app.on_worker_crashed(false);
        if has_drafts {
            app.composer.set_text("mine");
        }
        let mut io = crate::shell::terminal::PendingDraftsIo::new(file.clone());
        io.in_flight = true;
        let back = io.back.clone();
        io.tasks.spawn(async move {
            tokio::time::sleep(after).await;
            let _ = back.send(("@alice:x".to_owned(), answer, Vec::new()));
        });
        let begun = tokio::time::Instant::now();
        io.finish_at_quit(&mut app).await;
        let waited = match has_drafts {
            true => after,
            // (And what every read gets that is under way.)
            false => Duration::from_millis(250 + 500),
        };
        assert_eq!(begun.elapsed(), waited);
        let to_write = app.take_unsaved_drafts_for_quit();
        let to_write = to_write.map(|file| file.drafts[0].text.clone());
        assert_eq!(to_write.as_deref(), left);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), written);
    }
}

/// The drafts file is being changed as the app is quit, on a slow disk: that ends before
/// the quit writes the file, or it could go over that. If nothing is under way the quit
/// does not wait.
#[tokio::test(start_paused = true)]
async fn a_quit_waits_for_a_slow_change_of_the_drafts_file() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::Duration;

    use super::super::{App, Config};

    for slow in [Some(Duration::from_millis(1500)), None] {
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            None,
            crate::theme::ColorScheme::Dark,
        );
        let mut io =
            crate::shell::terminal::PendingDraftsIo::new("nowhere/pending-drafts.json".into());
        let changed = Arc::new(AtomicBool::new(false));
        if let Some(slow) = slow {
            let changed = changed.clone();
            io.change.spawn(async move {
                tokio::time::sleep(slow).await;
                changed.store(true, Relaxed);
            });
        }
        let begun = tokio::time::Instant::now();
        io.finish_at_quit(&mut app).await;
        assert_eq!(changed.load(Relaxed), slow.is_some());
        assert_eq!(begun.elapsed(), slow.unwrap_or_default());
    }
}

/// The quit write sweeps cut-off write halves itself, once it has written (and also
/// when it has nothing to write): a sweep after a timed-out write could take the half
/// of a write still running.
#[tokio::test]
async fn the_quit_write_sweeps_cut_off_halves_after_writing() {
    use super::super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-quit-halves-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let half = dir.join("pending-drafts.json.99999-0.new");

    // Nothing to write: the half still goes.
    std::fs::write(&half, b"half-written-secret").unwrap();
    let mut idle = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        None,
        crate::theme::ColorScheme::Dark,
    );
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut idle, &file).await;
    assert!(!half.exists());
    assert!(!file.exists());

    // A draft to write: written, and the half gone.
    std::fs::write(&half, b"half-written-secret").unwrap();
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
    app.on_worker_crashed(false);
    app.composer.set_text("offline text");
    crate::shell::terminal::persist_pending_drafts_on_quit(&mut app, &file).await;
    assert!(!half.exists());
    assert!(matches!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::Ready(drafts) if drafts.len() == 1
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An applied drafts file in a folder that takes no new names (so it can be neither
/// removed nor set aside) is emptied where it is: the next run applies nothing again.
#[test]
fn an_applied_drafts_file_that_cannot_be_removed_or_set_aside_is_emptied_in_place() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-pending-drafts-read-only-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    std::fs::write(
        &file,
        br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"already in the store"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
        crate::app::PendingDraftsLoad::Ready(drafts) if drafts.len() == 1
    ));
    let mode = |mode: u32| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o500);
    // A user the folder's mode does not stop (root) can remove the file: nothing to
    // test then.
    if std::fs::write(dir.join("probe"), b"").is_ok() {
        mode(0o700);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    crate::shell::terminal::remove_or_set_aside_pending_drafts_sync(&file, "@alice:x");
    mode(0o700);
    match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
        crate::app::PendingDraftsLoad::Ready(drafts) => assert!(drafts.is_empty()),
        _ => panic!("the file must stay Alice's, holding no draft"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_drafts_timeout_locks_file_and_startup_sweeps_written_halves() {
    use super::super::{App, Config};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-drafts-timeout-halves-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pending-drafts.json");
    let half = dir.join("pending-drafts.json.99999-0.new");
    std::fs::write(&file, b"existing-unread").unwrap();
    std::fs::write(&half, b"half-written-secret").unwrap();

    // Startup sweep removes cut-off `.new` halves while leaving `pending-drafts.json` alone.
    crate::storage::remove_written_halves(&file);
    assert!(
        !half.exists(),
        "cut-off write half must be swept at startup"
    );
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"existing-unread",
        "startup sweep must leave pending-drafts.json untouched"
    );

    // Timed-out load marks the file locked so quit will NOT overwrite unread drafts.
    let (h, _c) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(h),
        crate::theme::ColorScheme::Dark,
    );
    app.drafts_file_was_read("@alice:x", None);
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
    app.on_worker_crashed(false);
    app.composer.set_text("new offline text");
    assert!(
        app.take_unsaved_drafts_for_quit().is_none(),
        "timed-out read must lock file so quit never overwrites unread drafts"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A turn of the loop, as far as the worker's news and the file go.
fn turn(app: &mut App, worker: &mut WorkerLoopState, io: &mut PendingDraftsIo) {
    io.start_requested(app, worker.held.peek());
    if !worker.may_hear(app) {
        return;
    }
    let ready = worker.events.as_mut().and_then(|it| it.try_recv().ok());
    if let Some(next) = worker.held.pop().or(ready) {
        let events = worker.events.as_mut();
        let stop = drain_matrix_events(next, &mut worker.held, events, app, MATRIX_BATCH);
        assert_eq!(stop, None);
    }
}

/// A login that is to wait for the drafts file goes back to where it was, also in front of what is
/// held behind it: the app hears of neither.
#[test]
fn a_login_that_waits_for_the_drafts_file_stays_in_front() {
    use super::super::Config;
    use crate::matrix::{MatrixHandle, SyncStatus};

    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    for behind in [false, true] {
        let mut held = crate::shell::terminal::external_editor::HeldEvents::default();
        if behind {
            held.push(MatrixEvent::Sync(SyncStatus::Synced));
        }
        let login = MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        };
        let stop = drain_matrix_events(login, &mut held, None, &mut app, MATRIX_BATCH);
        assert_eq!(stop, None);
        assert!(!app.is_account("@alice:x"));
        assert_eq!(held.len(), 1 + usize::from(behind));
        assert!(matches!(held.pop(), Some(MatrixEvent::LoggedIn { .. })));
    }
}

/// The folder is slow as the app starts. Until it has read what an earlier run left, the app does
/// not hear that somebody is logged in, nor anything that the worker says after that. So nothing
/// can be written into the store that the file knows nothing of: if this run were killed now, the
/// next start would put the file's text in its place. What the worker said comes in its order.
#[tokio::test]
async fn nothing_is_stored_before_the_drafts_file_is_read() {
    use super::super::Config;
    use crate::input::InputEvent;
    use crate::matrix::{
        MatrixCmd, MatrixHandle, RoomCategory, RoomSummary, SyncStatus, matrix_event_channel,
    };

    let dir = crate::notify::tests::TempDir::new("pending-drafts-read-first");
    let file = dir.0.join("pending-drafts.json");
    std::fs::write(
        &file,
        br#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"from before"}]}"#,
    )
    .unwrap();
    let (matrix, mut commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(matrix.clone()),
        crate::theme::ColorScheme::Dark,
    );
    let (events, received) = matrix_event_channel();
    let room = RoomSummary {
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
    };
    for event in [
        MatrixEvent::Sync(SyncStatus::Connecting),
        MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        },
        MatrixEvent::Rooms(vec![room]),
        MatrixEvent::Sync(SyncStatus::Synced),
    ] {
        events.send(event).unwrap();
    }
    let mut worker = WorkerLoopState {
        matrix: Some(matrix),
        events: Some(received),
        alive: true,
        held: crate::shell::terminal::external_editor::HeldEvents::default(),
        budget: crate::shell::terminal::WorkerRestartBudget::default(),
        restart_at: None,
        dying_client: None,
        fence_deadline: None,
    };
    let mut io = PendingDraftsIo::new(file);
    let (answers, answered) = tokio::sync::oneshot::channel::<()>();
    io.change.spawn(async move {
        let _ = answered.await;
    });
    // Who sees a room writes.
    let writes = |app: &mut App, text: &str| {
        if app.open_room_id().is_some() {
            app.on_event(InputEvent::Paste(text.to_owned()));
            app.flush_draft();
        }
    };
    let mut stored = || -> Vec<String> {
        let all = std::iter::from_fn(|| commands.try_recv().ok());
        let drafts = all.filter_map(|command| match command {
            MatrixCmd::SaveDraft { text, .. } => Some(text),
            _ => None,
        });
        drafts.collect()
    };
    for _ in 0..5 {
        turn(&mut app, &mut worker, &mut io);
        writes(&mut app, "mine");
    }
    assert_eq!(stored(), [""; 0], "the file is not read");
    assert!(!app.is_account("@alice:x"));
    assert_eq!(app.sync, Some(SyncStatus::Connecting), "that came before");

    drop(answers);
    io.changed().await;
    turn(&mut app, &mut worker, &mut io);
    let loaded = io.loaded.recv().await.expect("the load answers");
    io.on_loaded(&mut app, loaded);
    for _ in 0..3 {
        turn(&mut app, &mut worker, &mut io);
    }
    assert_eq!(app.sync, Some(SyncStatus::Synced));
    assert_eq!(app.composer.text(), "from before");
    assert_eq!(stored(), ["from before"]);
    writes(&mut app, ", and mine");
    assert_eq!(stored(), ["from before, and mine"]);
}
