//! What the app does not begin while no worker runs: nobody would answer. It says so instead.

use crate::app::App;

/// While the live worker is down, polls (vote/end/edit),
/// stickers, read markers, invites, and modal submits (Sessions sign-out, Keys export/
/// import, Recovery, Verify SetUp) are all refused cleanly without local mutation or
/// consuming typed passwords/passphrases/recovery keys.
#[test]
fn worker_down_guards_polls_stickers_read_markers_and_preserves_modal_secrets() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::devices::{Click, ExportForm, ImportForm, KeysStage, SessionStage, SignOut};
    use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
    use crate::modal::{Modal, PollFormPopup, PollVotePopup, RecoveryForm, StickerPicker};
    use crate::model::{ItemRef, Message, PollAnswer, PollInfo, SendState};
    use crate::verify::{Button, VerifyPopup};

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
        notifications: 3,
        preview: None,
        server_notifications: 3,
        mention: false,
        mentions: 0,
        unread: true,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: Default::default(),
    }]));
    app.rooms[0].unread = 3;
    app.rooms[0].messages.push(Message {
        id: "$poll1".to_owned(),
        item: Some(ItemRef::Event("$poll1".to_owned())),
        sender: "Alice".to_owned(),
        own: true,
        state: SendState::Sent,
        body: "📊 Lunch?".to_owned(),
        poll: Some(PollInfo {
            question: "Lunch?".to_owned(),
            disclosed: true,
            max_selections: 1,
            answers: vec![
                PollAnswer {
                    id: "a1".to_owned(),
                    text: "Pizza".to_owned(),
                    votes: 0,
                    own: false,
                },
                PollAnswer {
                    id: "a2".to_owned(),
                    text: "Sushi".to_owned(),
                    votes: 0,
                    own: false,
                },
            ],
            total_voters: 0,
            ended: false,
            editable: true,
        }),
        ..Message::default()
    });

    // Crash worker.
    app.on_worker_crashed(true);
    assert!(!app.worker_live());

    // C: Poll vote (direct click and modal), end poll, and edit poll are all refused with
    // zero local mutation.
    app.click_timeline_poll_answer(0, 0);
    let poll = app.rooms[0].messages[0].poll.as_ref().unwrap();
    assert_eq!(poll.total_voters, 0, "vote count must stay unchanged");
    assert!(!poll.answers[0].own);

    app.open_modal(Modal::PollVote(PollVotePopup::from_poll(
        "!a:x".to_owned(),
        "$poll1".to_owned(),
        poll,
    )));
    app.submit_poll_vote();
    assert!(
        matches!(app.modal, Some(Modal::PollVote(_))),
        "PollVote modal must stay open when refused"
    );

    app.end_poll(0);
    assert!(
        !app.rooms[0].messages[0].poll.as_ref().unwrap().ended,
        "end_poll must not mark poll ended locally while down"
    );

    let mut edit_form = PollFormPopup::edit(
        "!a:x".to_owned(),
        ItemRef::Event("$poll1".to_owned()),
        app.rooms[0].messages[0].poll.as_ref().unwrap(),
    );
    edit_form.question.set("Dinner?");
    app.open_modal(Modal::PollForm(edit_form));
    app.submit_poll_form();
    assert!(
        matches!(app.modal, Some(Modal::PollForm(ref f)) if f.error.is_some()),
        "EditPoll form must stay open with error when worker is down"
    );
    assert_eq!(
        app.rooms[0].messages[0].poll.as_ref().unwrap().question,
        "Lunch?"
    );

    // L1: Sticker send keeps picker open with toast.
    let catalog = crate::matrix::EmoteCatalog {
        packs: vec![crate::matrix::EmotePack {
            id: "p1".to_owned(),
            name: "Pack".to_owned(),
            room_id: Some("!a:x".to_owned()),
            state_key: Some(String::new()),
            is_enabled_globally: false,
            emojis: Vec::new(),
            stickers: vec![crate::matrix::StickerItem {
                shortcode: "wave".to_owned(),
                name: "wave".to_owned(),
                url: "mxc://x/wave".to_owned(),
                pack_name: "Pack".to_owned(),
                dimensions: None,
                size: None,
                mime: None,
            }],
        }],
    };
    let picker = StickerPicker::new("!a:x".to_owned(), "", &catalog, false);
    app.open_modal(Modal::Stickers(picker));
    app.send_sticker_at(0);
    assert!(
        matches!(app.modal, Some(Modal::Stickers(_))),
        "sticker picker must stay open when worker is down"
    );

    // L2: Read markers refuse without clearing local unread counts.
    assert!(!app.mark_room_read(0));
    assert_eq!(app.rooms[0].unread, 3);
    assert!(!app.mark_room_unread(0));
    assert!(!app.rooms[0].marked_unread);
    app.mark_all_read();
    assert_eq!(app.rooms[0].unread, 3);

    // L3: Modal submits preserve typed passwords, passphrases, and recovery keys!
    // 1. Sessions SignOut
    let mut sessions = crate::devices::SessionsPopup::default();
    let mut so = SignOut {
        device_id: "DEV2".to_owned(),
        label: "Phone".to_owned(),
        password: Some(crate::lineedit::LineEdit::secret()),
        web: None,
        on_confirm: true,
        request: None,
        error: None,
    };
    so.password.as_mut().unwrap().insert("hunter2-secret");
    sessions.stage = SessionStage::SignOut(so);
    app.open_modal(Modal::Sessions(Box::new(sessions)));
    app.devices_click(Click::Confirm);
    if let Some(Modal::Sessions(p)) = &app.modal
        && let SessionStage::SignOut(so) = &p.stage
    {
        assert!(so.request.is_none());
        assert!(so.error.is_some());
        assert_eq!(
            so.password.as_ref().unwrap().as_str(),
            "hunter2-secret",
            "SignOut password must NOT be consumed when worker is down"
        );
    } else {
        panic!("expected Sessions SignOut modal");
    }

    // 2. Keys Export & Import
    let mut keys = crate::devices::KeysPopup::default();
    let mut exp = ExportForm::new(std::path::Path::new("/tmp/keys.txt"));
    exp.passphrase.insert("export-pass");
    exp.again.insert("export-pass");
    keys.stage = KeysStage::Export(exp);
    app.open_modal(Modal::Keys(Box::new(keys)));
    app.keys_click(Click::Confirm);
    if let Some(Modal::Keys(p)) = &app.modal
        && let KeysStage::Export(form) = &p.stage
    {
        assert!(form.request.is_none());
        assert!(form.error.is_some());
        assert_eq!(form.passphrase.as_str(), "export-pass");
    } else {
        panic!("expected Keys Export modal");
    }

    let mut keys = crate::devices::KeysPopup::default();
    let mut imp = ImportForm::new();
    imp.path.set("/tmp/keys.txt");
    imp.passphrase.insert("import-pass");
    keys.stage = KeysStage::Import(imp);
    app.open_modal(Modal::Keys(Box::new(keys)));
    app.keys_click(Click::Confirm);
    if let Some(Modal::Keys(p)) = &app.modal
        && let KeysStage::Import(form) = &p.stage
    {
        assert!(form.request.is_none());
        assert!(form.error.is_some());
        assert_eq!(form.passphrase.as_str(), "import-pass");
    } else {
        panic!("expected Keys Import modal");
    }

    // 3. RecoveryForm
    let mut rec = RecoveryForm::default();
    rec.key.insert("EsTc-recovery-key");
    // Arm the form immediately.
    rec.armed_at = None;
    app.open_modal(Modal::Recovery(rec));
    app.perform(Action::RecoverySubmit);
    if let Some(Modal::Recovery(form)) = &app.modal {
        assert!(!form.busy);
        assert!(form.error.is_some());
        assert_eq!(
            form.key.as_str(),
            "EsTc-recovery-key",
            "Recovery key must NOT be consumed when worker is down"
        );
    } else {
        panic!("expected Recovery modal");
    }

    // 4. Verify SetUp password preserved
    let mut vpop = VerifyPopup::flow();
    let mut pw = crate::lineedit::LineEdit::secret();
    pw.insert("verify-setup-pw");
    vpop.password = Some(pw);
    app.open_modal(Modal::Verify(vpop));
    app.verify_button_for_test(Button::SetUp);
    if let Some(Modal::Verify(popup)) = &app.modal {
        assert!(!app.verify.setting_up);
        assert!(popup.password_error.is_some());
        assert_eq!(
            popup.password.as_ref().unwrap().as_str(),
            "verify-setup-pw",
            "Verify SetUp password must NOT be consumed when worker is down"
        );
    } else {
        panic!("expected Verify modal");
    }
}

#[test]
fn offline_guards_prevent_stuck_archive_threads_transcript_members_and_recovery_confirm() {
    use crate::action::{Action, Pane};
    use crate::config::Config;
    use crate::devices::{Click, KeysPopup, KeysStage};
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::{
        DevicesCmd, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
    };
    use crate::modal::{Modal, ThreadsLoad, ThreadsPopup};
    use crate::model::{Attachment, AudioMeta, ItemRef, MediaKind, Message};

    let make_room = || {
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
    app.on_matrix(MatrixEvent::Rooms(make_room()));
    app.complete.clear_asked_members();

    // Crash worker into Restarting (offline).
    app.on_worker_crashed(true);
    assert!(!app.worker_live());

    // 1. Archive start while disconnected stays Asking and does not set collect.archive.
    app.open_modal(Modal::Collect(crate::app::collect::Popup::Archive(
        crate::app::collect::ArchivePopup {
            room_id: "!a:x".to_owned(),
            room_name: "Room A".to_owned(),
            held: Some(5),
            selected: 0,
            dir: std::path::PathBuf::from("/tmp"),
            file_name: "room-a.md".to_owned(),
            stage: crate::app::collect::ArchiveStage::Asking,
        },
    )));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(
        matches!(
            &app.modal,
            Some(Modal::Collect(crate::app::collect::Popup::Archive(p)))
                if matches!(p.stage, crate::app::collect::ArchiveStage::Asking)
        ),
        "offline archive submit must stay in Asking stage"
    );
    assert!(!app.collect.has_archive());

    // 2. Thread list load_more while disconnected stays More (not stuck Loading).
    let mut threads_popup = ThreadsPopup::new(
        "!a:x".to_owned(),
        "Room A".to_owned(),
        1,
        Vec::new(),
        ThreadsLoad::Done,
    );
    threads_popup.add_page(Vec::new(), Some("tok2".to_owned()));
    assert_eq!(threads_popup.load, ThreadsLoad::More);
    app.open_modal(Modal::Threads(threads_popup));
    app.load_more_threads();
    assert!(
        matches!(
            &app.modal,
            Some(Modal::Threads(p)) if p.load == ThreadsLoad::More
        ),
        "offline load_more_threads must stay More"
    );

    // 3. Member fetch while disconnected must not mark opened_for_room as fetched.
    app.modal = None;
    app.request_members_for_open_room();
    assert!(
        !app.complete.has_asked_members(),
        "offline FetchMembers must not lock opened_for_room"
    );

    // 4. Transcript start while disconnected must not push a stuck Fetching run.
    let address = "mxc://example.org/v1".to_owned();
    let voice_msg = Message {
        id: "v1".to_owned(),
        item: Some(ItemRef::Event("$v1".to_owned())),
        sender: "Bob".to_owned(),
        time: "10:00".to_owned(),
        day: "Today".to_owned(),
        body: "voice.ogg".to_owned(),
        file: Some(Attachment {
            key: address.clone(),
            name: "voice.ogg".to_owned(),
            size: Some(1234),
            kind: MediaKind::Voice,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                address.as_str().into(),
            )),
            audio: Some(std::sync::Arc::new(AudioMeta {
                duration: Some(std::time::Duration::from_secs(3)),
                waveform: Vec::new(),
                mime: Some("audio/ogg".to_owned()),
            })),
            mime: None,
            gif_loop: false,
        }),
        ..Message::default()
    };
    app.rooms[0].messages.push(voice_msg);
    app.set_test_notes(std::env::temp_dir(), true);
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(Action::Transcribe);
    assert!(
        app.notes()
            .get("$v1", crate::notes::NoteKind::Transcript)
            .is_none(),
        "offline transcript must not wedge a Fetching run"
    );

    // 5. Recovery hint Esc queues pending_dismiss_hint; KeySaved refuses while offline.
    let mut shown = crate::recovery::ShownKey::new(
        crate::matrix::RecoveryKey::new("EsTh test key".to_owned()),
        false,
        false,
    );
    if let Some(earlier) = shown
        .shown_at
        .checked_sub(std::time::Duration::from_secs(60))
    {
        shown.shown_at = earlier;
    }
    let shown_popup = KeysPopup {
        stage: KeysStage::Key(shown),
        ..KeysPopup::default()
    };
    app.open_modal(Modal::Keys(Box::new(shown_popup)));
    app.recovery_click(Click::KeySaved);
    assert!(
        matches!(&app.modal, Some(Modal::Keys(p)) if matches!(p.stage, KeysStage::Key(_))),
        "offline KeySaved must keep the recovery key shown instead of dropping KeyConfirmed"
    );

    app.modal = None;
    let hint_popup = KeysPopup {
        stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(false, true)),
        ..KeysPopup::default()
    };
    app.open_modal(Modal::Keys(Box::new(hint_popup)));
    app.recovery_click(Click::Cancel);
    assert!(app.modal.is_none(), "Esc on recovery hint closes popup");
    assert!(
        app.devices.pending_dismiss_hint,
        "dismissing hint offline must queue DismissRecoveryHint for reconnect"
    );

    // Respawn + LoggedIn -> FetchMembers and DismissRecoveryHint both flush cleanly!
    let (handle2, mut cmds2) = MatrixHandle::for_test();
    app.attach_worker(handle2);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:x".to_owned(),
    });
    let mut saw_fetch_members = false;
    let mut saw_dismiss_hint = false;
    while let Ok(cmd) = cmds2.try_recv() {
        match cmd {
            MatrixCmd::FetchMembers { ref room_id } if room_id == "!a:x" => {
                saw_fetch_members = true;
            }
            MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint) => {
                saw_dismiss_hint = true;
            }
            _ => {}
        }
    }
    assert!(saw_fetch_members, "reconnect must re-request room members");
    assert!(saw_dismiss_hint, "reconnect must flush DismissRecoveryHint");
}

/// While the worker is down, the Login modal refuses submit/logout/retry without
/// consuming the password, and `clear_in_flight_for_restart` clears busy + browser_url.
#[test]
fn login_form_refuses_while_worker_down_and_clears_busy_on_restart() {
    use crate::action::Action;
    use crate::config::Config;
    use crate::matrix::{MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget};
    use crate::modal::{LoginForm, Modal};

    let (handle, _cmds) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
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
    if let Some(Modal::Login(form)) = &mut app.modal {
        form.busy = Some("Waiting for your browser…".to_owned());
        form.browser_url = Some("https://auth.example.org/login".to_owned());
        form.password.insert("keep-this-pw");
    }
    // Crash clears busy + browser_url on Modal::Login.
    app.on_worker_crashed(false);
    if let Some(Modal::Login(form)) = &app.modal {
        assert!(form.busy.is_none(), "crash must clear Login form busy");
        assert!(
            form.browser_url.is_none(),
            "crash must clear Login form browser_url"
        );
    } else {
        panic!("expected Login modal");
    }
    // Submit password while worker is down -> refused, password kept, error shown.
    app.perform(Action::LoginSubmit);
    if let Some(Modal::Login(form)) = &app.modal {
        assert!(form.busy.is_none());
        assert_eq!(form.password.as_str(), "keep-this-pw");
        assert!(
            form.error
                .as_deref()
                .is_some_and(|e| e.contains("Not connected")),
            "expected offline error, got {:?}",
            form.error
        );
    } else {
        panic!("expected Login modal");
    }
    // Logout from Login while worker is down -> refused without clearing account data.
    app.perform(Action::LoginLogout);
    assert!(!app.explicit_logout);
    if let Some(Modal::Login(form)) = &app.modal {
        assert!(form.busy.is_none());
        assert!(
            form.error
                .as_deref()
                .is_some_and(|e| e.contains("Not connected"))
        );
    } else {
        panic!("expected Login modal");
    }
    // RetryRestore on Blocked login form while down -> refused.
    app.open_modal(Modal::Login(LoginForm::blocked(
        crate::matrix::Hold::Keyring,
        "busy".into(),
    )));
    app.perform(Action::LoginRetry);
    if let Some(Modal::Login(form)) = &app.modal {
        assert!(form.busy.is_none());
        assert!(
            form.error
                .as_deref()
                .is_some_and(|e| e.contains("Not connected"))
        );
    } else {
        panic!("expected Login modal");
    }
}

/// While disconnected with older history still unloaded, viewer `←` and find-bar
/// `Enter` dig show the offline reason instead of claiming there are no older items.
#[test]
fn viewer_and_search_dig_show_offline_reason_when_worker_down() {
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
    app.on_worker_crashed(false);

    // 1. Find-bar Enter dig while disconnected -> offline reason (not "no older matches").
    app.perform(Action::Search);
    if let Some(Modal::Search(bar)) = &mut app.modal {
        bar.query.insert("needle");
    }
    app.on_event(key(KeyCode::Enter));
    if let Some(Modal::Search(bar)) = &app.modal {
        assert!(
            bar.note.is_some_and(|n| n.contains("Not connected")),
            "find-bar dig while down must show offline reason, got {:?}",
            bar.note
        );
    } else {
        panic!("expected Search modal");
    }
    app.modal = None;

    // 2. Viewer older-picture step while disconnected -> offline reason.
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.on_event(key(KeyCode::Char('o')));
    assert!(app.images.viewer_open(), "picture viewer should open");
    app.on_event(key(KeyCode::Left));
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Not connected")),
        "viewer dig while down must show offline reason, got {:?}",
        app.toast
    );
}

/// A window has a sentence for it, and a notice the same words without the full stop.
#[test]
fn every_notice_says_that_there_is_no_connection_in_the_same_words() {
    use crate::action::Action;
    use crate::app::tests::connected;
    use crate::app::{NOT_CONNECTED, NOT_CONNECTED_NOTICE};
    use crate::matrix::MatrixEvent;

    assert_eq!(NOT_CONNECTED.strip_suffix('.'), Some(NOT_CONNECTED_NOTICE));
    type Wants = (&'static str, fn(&mut App));
    let wants: [Wants; 6] = [
        ("sessions", App::open_sessions),
        ("verify", |app| app.perform(Action::StartVerification)),
        ("archive", |app| app.perform(Action::ArchiveRoom)),
        ("add a device", App::add_device),
        ("a new name", |app| {
            app.composer.set_text("/nick Rat");
            app.perform(Action::Send);
        }),
        ("a day", |app| {
            app.composer.set_text("/goto 2026-12-01");
            app.perform(Action::Send);
        }),
    ];
    for (what, wants) in wants {
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".to_owned(),
        });
        app.on_matrix(MatrixEvent::SessionRestarting);
        app.toast = None;
        wants(&mut app);
        let told = app.toast.as_ref().map(|(words, _)| words.as_str());
        assert_eq!(told, Some(NOT_CONNECTED_NOTICE), "{what}");
    }
}
