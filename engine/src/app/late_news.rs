//! What still comes of a session that has ended, and what a login needs to hear: the two
//! sides of [`App::heard_while_logged_out`].

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
use crate::matrix::{
    Archived, BigUploadState, BigUploadUpdate, CollectEvent, DateJumpError, DetachedTimeline,
    DevicesEvent, DirectoryPage, EditHistory, EmoteCatalog, EventSource, HistoryRun, Hold,
    IdentityEvent, Interrupted, KeywordsEvent, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle,
    Notice, OwnProfile, OwnProfileAction, PushEvent, QrLoginStep, ReauthKind, ReauthTarget,
    Recovered, RecoveryStatus, Retried, RingingCall, RoomCategory, RoomSummary, SavedEvent,
    Security, SetUpOutcome, SourceKind, SpaceSummary, SyncStatus, SyncTrouble, ThreadPage,
    UserProfile, VerifyStage, VerifyUpdate,
};
use crate::modal::{Modal, Setting};
use crate::model::Message;
use crate::platform::Platform;

type Started = (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>);

fn room(id: &str, name: &str) -> RoomSummary {
    RoomSummary {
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
        encrypted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// A session with two rooms, the first one open.
fn session() -> Started {
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::new(
        &crate::config::Config::default(),
        std::path::PathBuf::new(),
        Some(handle),
    );
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    app.on_matrix(MatrixEvent::Rooms(vec![
        room("!a", "Alpha"),
        room("!b", "Beta"),
    ]));
    let terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    (app, terminal, commands)
}

fn need_login(app: &mut App) {
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
}

fn need_reauth(app: &mut App) {
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "the session has expired".into(),
    });
}

/// The user logs out, and the worker is still at it.
fn log_out(app: &mut App) {
    app.perform(crate::action::Action::OpenSettings);
    if let Some(Modal::Settings(menu)) = &mut app.modal {
        menu.confirm_logout = true;
    }
    app.change_setting(Setting::Logout, 0);
}

/// What the app is like: what is on the screen, and what it keeps.
fn state(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!(
        "{}\n{:?}\n{:?}\n{:?}\n{app:?}",
        terminal.backend(),
        app.toast.as_ref().map(|(text, _)| text),
        (
            app.recovery_prompted,
            app.recovery_due,
            app.caught_up,
            app.rooms_received,
            app.detailed_notices.len(),
            app.count_notices.len(),
        ),
        (
            &app.history_run,
            &app.sync_trouble,
            app.attach.limit,
            &app.tell_later,
        ),
    )
}

/// Everything the worker may still say of a session that has ended. (One that is not
/// here is held back all the same, unless `heard_while_logged_out` names it.)
fn late(generation: u64) -> Vec<MatrixEvent> {
    let notice = || Notice {
        room_id: "!a".into(),
        room: "Alpha".into(),
        sender: "Ann".into(),
        thread: None,
        body: "hello".into(),
        highlight: false,
    };
    let refused = || Err::<(), String>("the server said no".into());
    let a = || "!a".to_owned();
    let event = || "$event".to_owned();
    vec![
        MatrixEvent::Sync(SyncStatus::Offline),
        MatrixEvent::SyncTrouble(SyncTrouble {
            why: "HTTP 502".into(),
            at: "07:20".into(),
            in_a_row: 3,
            reload: true,
        }),
        MatrixEvent::CaughtUp,
        MatrixEvent::Rooms(vec![room("!a", "Alpha")]),
        MatrixEvent::Spaces(vec![SpaceSummary {
            id: "!space".into(),
            name: "Work".into(),
            ..SpaceSummary::default()
        }]),
        MatrixEvent::Recovery(RecoveryStatus::NeedsKey),
        MatrixEvent::RecoverResult(Ok(Recovered::All)),
        MatrixEvent::RecoverResult(Err("bad key".into())),
        MatrixEvent::Timeline {
            room_id: a(),
            generation,
            messages: vec![Message {
                sender: "Ann".into(),
                body: "hello".into(),
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        },
        MatrixEvent::Timeline {
            room_id: a(),
            generation,
            messages: Vec::new(),
            reached_start: true,
            detached: Some(DetachedTimeline {
                target_event: event(),
                thread_root: None,
                reached_end: false,
            }),
        },
        MatrixEvent::TimelineReset {
            room_id: a(),
            generation,
        },
        MatrixEvent::Paginated {
            generation,
            reached_start: true,
        },
        MatrixEvent::PaginateFailed {
            generation,
            newer: false,
        },
        MatrixEvent::PaginateFailed {
            generation,
            newer: true,
        },
        MatrixEvent::PaginatedForwards {
            generation,
            reached_end: true,
        },
        MatrixEvent::DetachedNew {
            generation,
            count: 3,
        },
        MatrixEvent::JumpFailed {
            generation,
            reason: "not found".into(),
        },
        MatrixEvent::Typing {
            generation,
            names: vec!["Ann".into()],
        },
        MatrixEvent::ActionFailed("Could not leave: the server said no".into()),
        MatrixEvent::Image {
            key: "picture".into(),
            full: false,
            result: Err("gone".into()),
        },
        MatrixEvent::ImageBytes {
            key: "picture".into(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (1, 1),
            target: (1, 1),
            moves: false,
            from_full: false,
        },
        MatrixEvent::BrowserAnim {
            key: "picture".into(),
            result: Ok(crate::images::BrowserAnim {
                bytes: vec![1, 2, 3],
                mime: "image/gif",
                moves: true,
            }),
        },
        MatrixEvent::Avatar {
            url: "mxc://example.org/a".into(),
            result: Err("gone".into()),
        },
        MatrixEvent::AvatarBytes {
            url: "mxc://example.org/a".into(),
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (1, 1),
        },
        MatrixEvent::EmotePicture {
            url: "mxc://example.org/a".into(),
            result: Err("gone".into()),
        },
        MatrixEvent::EmoteBytes {
            url: "mxc://example.org/a".into(),
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (1, 1),
        },
        MatrixEvent::Animation {
            key: "picture".into(),
            viewer: true,
            job: crate::images::Job {
                id: 1,
                size: (1, 1),
                graphics: crate::images::Graphics::off(),
            },
            result: Err(crate::images::Refused::Failed),
        },
        MatrixEvent::Security(Security::default()),
        MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "@ann:example.org".into(),
            own: false,
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage: VerifyStage::Requested,
        }),
        MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done),
        MatrixEvent::Notice(notice()),
        MatrixEvent::LateNotice(notice()),
        MatrixEvent::SuppressedNotice { room_id: a() },
        MatrixEvent::NoticeClicked {
            room_id: a(),
            event: None,
        },
        MatrixEvent::FileSaved {
            key: "file".into(),
            open: false,
            result: Err("gone".into()),
        },
        MatrixEvent::AudioFetched {
            id: 1,
            result: Err("gone".into()),
        },
        MatrixEvent::VideoFetched {
            id: 1,
            result: Err(crate::video::FetchError::Failed),
        },
        MatrixEvent::SpeechFetched {
            id: 1,
            result: Err("gone".into()),
        },
        MatrixEvent::LinkPreview {
            url: "https://example.org".into(),
            result: None,
        },
        MatrixEvent::UploadLimit(5),
        MatrixEvent::FilesNotSent {
            send: 1,
            reason: "the session ended".into(),
        },
        MatrixEvent::FileOfSend {
            send: 1,
            at: 0,
            result: refused(),
        },
        MatrixEvent::FilesSent(1),
        MatrixEvent::FilesPartlySent {
            send: 1,
            from: 0,
            reason: "the session ended".into(),
        },
        MatrixEvent::TextQueued(1),
        MatrixEvent::TextNotSent {
            send: 1,
            reason: "the session ended".into(),
        },
        MatrixEvent::BigUpload(BigUploadUpdate {
            upload: 1,
            attempt: 1,
            state: BigUploadState::Failed("the session ended".into()),
        }),
        MatrixEvent::BigUploadsInterrupted {
            uploads: vec![Interrupted {
                room_id: a(),
                name: "plans.mp4".into(),
                size: 5,
                waiting: false,
            }],
            more: 0,
        },
        MatrixEvent::RoomMembers {
            room_id: a(),
            members: vec![crate::complete::Member {
                user_id: "@ann:example.org".into(),
                display_name: "Ann".into(),
            }],
            can_mention_room: true,
        },
        MatrixEvent::Manage(ManageEvent::Opened {
            request: 1,
            result: Ok(a()),
        }),
        MatrixEvent::Manage(ManageEvent::Left {
            room_id: a(),
            result: refused(),
        }),
        MatrixEvent::SearchHistory(HistoryRun::Waiting),
        MatrixEvent::SearchResults {
            generation,
            hits: Vec::new(),
            done: true,
            note: Some("nothing found".into()),
        },
        MatrixEvent::Draft {
            room_id: a(),
            thread: None,
            text: "half written".into(),
        },
        MatrixEvent::DraftNotSaved {
            room_id: a(),
            thread: None,
        },
        MatrixEvent::IgnoredUsers(vec!["@spam:example.org".into()]),
        MatrixEvent::IgnoreResult {
            user_id: "@spam:example.org".into(),
            ignored: true,
            result: Ok(()),
        },
        MatrixEvent::ReportResult(Ok(())),
        MatrixEvent::ReportResult(refused()),
        MatrixEvent::UserSearchResults {
            generation,
            results: Vec::new(),
            more: false,
        },
        MatrixEvent::RoomPower {
            room_id: a(),
            power: Default::default(),
        },
        MatrixEvent::RoomBridges {
            room_id: a(),
            networks: vec!["Signal".into()],
        },
        MatrixEvent::PinnedEvents {
            room_id: a(),
            ids: vec![event()],
        },
        MatrixEvent::PinnedList {
            room_id: a(),
            items: Vec::new(),
            error: Some("gone".into()),
        },
        MatrixEvent::ForwardResult {
            to_room_id: "!b".into(),
            to_room_name: "Beta".into(),
            result: Ok(()),
        },
        MatrixEvent::Devices(DevicesEvent::Renamed {
            request: 1,
            result: Ok(()),
        }),
        MatrixEvent::Devices(DevicesEvent::RecoveryHint),
        MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed),
        MatrixEvent::Keywords(KeywordsEvent::Done {
            request: 1,
            result: refused(),
        }),
        MatrixEvent::Push(PushEvent::Unregistered {
            request: 1,
            result: Ok(()),
        }),
        MatrixEvent::Identity(IdentityEvent::Resolved {
            request: 1,
            result: refused(),
        }),
        MatrixEvent::Identity(IdentityEvent::WatchEnded {
            watch: 1,
            reason: "the session ended".into(),
        }),
        MatrixEvent::Saved(SavedEvent::Details {
            request: 1,
            items: Vec::new(),
        }),
        MatrixEvent::DecryptionRetried {
            room_id: a(),
            event_id: event(),
            result: Ok(Retried::Decrypted),
        },
        MatrixEvent::OwnProfile(OwnProfile {
            display_name: Some("Me Myself".into()),
            ..OwnProfile::default()
        }),
        MatrixEvent::OwnProfileResult {
            what: OwnProfileAction::DisplayName,
            result: Ok(()),
        },
        MatrixEvent::OwnProfileResult {
            what: OwnProfileAction::Avatar,
            result: refused(),
        },
        MatrixEvent::Source {
            request: 1,
            result: Ok(Box::new(EventSource {
                kind: SourceKind::Plain,
                json: "{}".into(),
                edit_json: None,
                edited_at: None,
                cut: false,
                reactions: Vec::new(),
            })),
        },
        MatrixEvent::EditHistory {
            request: 1,
            result: Ok(EditHistory {
                versions: Vec::new(),
                stopped: None,
            }),
        },
        MatrixEvent::UserProfile {
            request: 1,
            result: Ok(Box::new(UserProfile::default())),
        },
        MatrixEvent::DirectoryResults(DirectoryPage {
            generation,
            append: false,
            rooms: Vec::new(),
            has_more: false,
        }),
        MatrixEvent::DirectoryError {
            generation,
            message: "the server said no".into(),
        },
        MatrixEvent::EmotePacks {
            room_id: None,
            catalog: EmoteCatalog::default(),
        },
        MatrixEvent::ImagePackGlobalResult {
            room_id: a(),
            state_key: String::new(),
            enabled: true,
            result: refused(),
        },
        MatrixEvent::Threads(ThreadPage {
            room_id: a(),
            generation,
            threads: Vec::new(),
            next: None,
        }),
        MatrixEvent::ThreadsFailed {
            room_id: a(),
            generation,
        },
        MatrixEvent::Collect(CollectEvent::Unread {
            request: 1,
            result: Err("the session ended".into()),
        }),
        // (Heard, as below, and of one that was not written there is nothing to say.)
        MatrixEvent::Collect(CollectEvent::Archived {
            request: 1,
            result: Err("the session ended".into()),
        }),
        MatrixEvent::DoctorStoreSizes {
            generation: 1,
            sizes: None,
        },
        MatrixEvent::DoctorMediaMetrics {
            generation: 1,
            metrics: None,
        },
        MatrixEvent::CallRinging(RingingCall {
            room_id: a(),
            room_name: "Alpha".into(),
            caller: "Ann".into(),
            event_id: event(),
        }),
        MatrixEvent::CallStoppedRinging {
            room_id: a(),
            event_id: event(),
        },
        MatrixEvent::CallDeclineResult {
            room_id: a(),
            event_id: event(),
            result: Ok(()),
        },
        MatrixEvent::CallLink {
            room_id: a(),
            result: Ok("https://matrix.to/#/!a:example.org".into()),
        },
        MatrixEvent::DateEvent {
            request: 1,
            room_id: a(),
            result: Err(DateJumpError::Failed),
        },
    ]
}

/// The worker's tasks end with the session, but what they had sent by then, or send while
/// the logout is under way, still comes: none of it may be kept for the next account, or
/// shown over the login form.
#[test]
fn what_comes_late_from_an_ended_session_is_neither_kept_nor_shown() {
    type End = (&'static str, fn(&mut App));
    let ends: [End; 3] = [
        ("a login is needed", need_login),
        ("a login again is needed", need_reauth),
        ("the user logs out", log_out),
    ];
    let mut left = Vec::new();
    for (end, end_it) in ends {
        let (mut app, mut terminal, mut commands) = session();
        end_it(&mut app);
        state(&mut app, &mut terminal);
        app.take_os_requests();
        while commands.try_recv().is_ok() {}
        for event in late(app.generation) {
            let what = format!("{event:?}");
            let before = state(&mut app, &mut terminal);
            app.on_matrix(event);
            let asked = commands.try_recv().is_ok() || !app.take_os_requests().is_empty();
            if asked || state(&mut app, &mut terminal) != before {
                left.push(format!("{end}: {what}"));
            }
            while commands.try_recv().is_ok() {}
        }
        // Nor is any of it told once the next account is there.
        need_login(&mut app);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@other:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![room("!c", "Gamma")]));
        if let Some((toast, _)) = &app.toast {
            left.push(format!("{end}: the next account is told {toast:?}"));
        }
    }
    assert!(left.is_empty(), "something is left of: {left:#?}");
}

/// What the login screen, the login that comes and the worker's own state are told by is
/// heard also after a session has ended, and what the user has on the disk.
#[test]
fn what_a_login_needs_is_heard_after_a_session_has_ended() {
    fn form(app: &App) -> Option<&crate::modal::LoginForm> {
        match &app.modal {
            Some(Modal::Login(form)) => Some(form),
            _ => None,
        }
    }
    type Heard = fn(&App) -> bool;
    let after_the_end: Vec<(MatrixEvent, Heard)> = vec![
        (
            MatrixEvent::Blocked {
                hold: Hold::Keyring,
                reason: "the keyring is locked".into(),
            },
            |app| form(app).is_some_and(|form| form.can_try_again()),
        ),
        (
            MatrixEvent::NeedReauth {
                target: ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: "@me:example.org".into(),
                    device_id: "DEV1".into(),
                    kind: ReauthKind::Password,
                    client_id: None,
                },
                reason: "expired".into(),
            },
            |app| form(app).is_some_and(|form| form.is_reauth()),
        ),
        (MatrixEvent::LoginFailed("wrong password".into()), |app| {
            form(app).is_some_and(|form| form.error.is_some())
        }),
        (MatrixEvent::LoginTooLateToStop, |app| {
            form(app).is_some_and(|form| form.too_late_to_stop())
        }),
        (
            MatrixEvent::LoginQr {
                request: 1,
                step: QrLoginStep::Scanned,
            },
            |app| {
                form(app)
                    .and_then(|form| form.code.as_ref())
                    .is_some_and(|code| matches!(code.step, crate::qr_login::Step::Digits(_)))
            },
        ),
        (
            MatrixEvent::BrowserLoginUrl("https://example.org/login".into()),
            |app| form(app).is_some_and(|form| form.browser_url.is_some()),
        ),
        (
            MatrixEvent::BrowserLoginBack {
                homeserver: Some("chat.example.org".into()),
                again: false,
            },
            |app| form(app).is_some_and(|form| form.homeserver.as_str() == "chat.example.org"),
        ),
        (MatrixEvent::NewLogin, |app| {
            matches!(app.first_room, super::first_room::FirstRoom::AfterLogin)
        }),
        (
            MatrixEvent::LoggedIn {
                user_id: "@other:example.org".into(),
            },
            |app| app.user_id.is_some() && form(app).is_none(),
        ),
        (MatrixEvent::EarlierStores(2), |app| app.earlier_stores == 2),
        (MatrixEvent::SessionSaved(false), |app| app.session_unsaved),
        (MatrixEvent::LoggedOut, |app| app.explicit_logout),
        (MatrixEvent::WorkerCrashing, |app| app.worker_crashing),
        (MatrixEvent::WorkerCrashed, |app| app.matrix.is_none()),
        (MatrixEvent::WorkerNeedsRestart, |app| app.matrix.is_none()),
        (MatrixEvent::SessionRestarting, |app| app.session_restarting),
        (MatrixEvent::Error("could not set up sync".into()), |app| {
            app.toast.is_some()
        }),
        (
            MatrixEvent::DraftSaved {
                room_id: "!a".into(),
                thread: None,
            },
            |app| format!("{:?}", app.offline_drafts).contains("file_waits: 0"),
        ),
        (
            MatrixEvent::Collect(CollectEvent::Archived {
                request: 1,
                result: Ok(Archived {
                    saved: crate::files::Saved::Path("alpha.txt".into()),
                    messages: 5,
                    cut: None,
                }),
            }),
            |app| {
                let toast = app.toast.as_ref().map(|(text, _)| text.as_str());
                toast.is_some_and(|text| text.contains("alpha.txt"))
            },
        ),
    ];
    let mut unheard = Vec::new();
    for (event, heard) in after_the_end {
        let what = format!("{event:?}");
        let (mut app, _terminal, _commands) = session();
        app.set_platform(Platform::Terminal);
        app.restore_and_flush_pending_drafts(
            "@me:example.org",
            vec![super::drafts::PendingDraft {
                room_id: "!a".into(),
                thread: None,
                text: "half written".into(),
                below_stored: false,
            }],
        );
        need_login(&mut app);
        if let (MatrixEvent::LoginQr { request, .. }, Some(Modal::Login(form))) =
            (&event, &mut app.modal)
        {
            form.show_code(crate::qr_login::QrLogin::new(*request));
        }
        assert!(!heard(&app), "{what} had nothing to change");
        app.on_matrix(event);
        if !heard(&app) {
            unheard.push(what);
        }
    }
    // The user logged out: the login screen comes with the worker's word.
    let (mut app, _terminal, _commands) = session();
    log_out(&mut app);
    assert!(form(&app).is_none());
    need_login(&mut app);
    if form(&app).is_none() {
        unheard.push("NeedLogin".to_owned());
    }
    assert!(unheard.is_empty(), "not heard: {unheard:#?}");
}
