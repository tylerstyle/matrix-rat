//! What still comes of a session that has ended, and what a login needs to hear: the two
//! sides of [`App::heard_while_logged_out`].

use std::collections::BTreeSet;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::question::About;
use super::{App, ComposeMode, samples};
use crate::matrix::{
    AgentEvent, Archived, Attempt, BigUploadState, BigUploadUpdate, CollectEvent, DateJumpError,
    DetachedTimeline, DevicesEvent, DirectSend, DirectoryPage, EditHistory, EmoteCatalog,
    EmotePack, EventSource, HistoryRun, Hold, IdentityEvent, Interrupted, KeywordsEvent,
    ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, Notice, OwnKeys, OwnProfile,
    OwnProfileAction, PushEvent, QrLoginStep, ReauthKind, ReauthTarget, Recovered, RecoveryStatus,
    Retried, RingingCall, RoomCategory, RoomSummary, SavedEvent, Security, SetUpOutcome,
    SourceKind, SpaceSummary, SyncStatus, SyncTrouble, ThreadPage, UserProfile, VerifyStage,
    VerifyUpdate,
};
use crate::modal::{Modal, Setting};
use crate::model::Message;
use crate::platform::Platform;
use crate::ui::rows_in_view::none;
use crate::way_out::WayOut;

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
    app.set_window_asks(Some(About::Logout));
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

/// News inside of other news that is of the session too: none of it is heard once that has ended.
/// The names are those of `whole_kind_of` in `samples.rs`, which makes one of each.
const OF_THE_SESSION: &str = "\
    Queued(asked) \
    Manage(Opened) Manage(NoDirectChat) Manage(Left) Manage(Done) Manage(StepDone) \
    Manage(PastMessages) Manage(PersonChecked) Manage(Invited) Manage(Info) Manage(Gone) \
    Manage(Access) Manage(Preview) Manage(Knocked) Manage(SpaceCreated) Manage(SpaceEdited) \
    Devices(List) Devices(Backup) Devices(Catching) Devices(Catch) Devices(CatchesAfterLogout) \
    Devices(Fetching) Devices(Renamed) Devices(SignedOut) Devices(Exported) Devices(Imported) \
    Devices(Recovery) Devices(RecoveryKeySaved) Devices(GrantSupport) Devices(Grant) \
    Devices(RecoveryHint) Devices(KeyUnconfirmed) \
    Keywords(List) Keywords(Done) Keywords(WatchEnded) \
    Push(Offer) Push(Registered) Push(Unregistered) \
    Identity(Changed) Identity(Resolved) Identity(WatchEnded) \
    Saved(Details) \
    Collect(Progress) Collect(Unread) Collect(Gallery) Collect(GalleryDone) \
    Agent(Sent) Agent(Read) Agent(Watched) Agent(WatchEnded) Agent(Reacted) Agent(Found) \
    Agent(Fetched)";

/// One or more of every event, with a question on its way that has an answer of a kind that also
/// comes unasked.
fn samples_of_all(app: &App) -> impl Iterator<Item = MatrixEvent> {
    let one = |commands: &[MatrixCmd]| {
        let asked = samples::Asked { app, commands };
        let made = samples::EVENTS.iter().flat_map(|(_, make)| make(&asked));
        made.collect::<Vec<_>>()
    };
    let asked = one(&[MatrixCmd::AskQueued {
        request: 1,
        room_id: None,
    }]);
    one(&[]).into_iter().chain(asked)
}

/// Everything the worker may still say of a session that has ended. (One that is not
/// here is held back all the same, unless `heard_while_logged_out` names it.)
fn late(app: &App) -> Vec<MatrixEvent> {
    let named = |event: &MatrixEvent| {
        let kind = samples::whole_kind_of(event);
        OF_THE_SESSION.split_whitespace().any(|name| name == kind)
    };
    let inside = samples_of_all(app).filter(named);
    inside.chain(by_hand(app.generation)).collect()
}

/// What is not inside of other news, and what is as well where it matters what it says.
fn by_hand(generation: u64) -> Vec<MatrixEvent> {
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
            answered: true,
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
        MatrixEvent::Security(Security {
            own_keys: OwnKeys::Lost,
            ..Security::default()
        }),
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
            result: Err("the server said no".into()),
        },
        MatrixEvent::FileTakenOut {
            send: 1,
            at: 0,
            taken: true,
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
        MatrixEvent::TextUnsure(1),
        MatrixEvent::EditQueued(1),
        MatrixEvent::EditNoted(crate::matrix::NotedEdit {
            send: 1,
            room_id: "!a".into(),
            message: "1".into(),
            change: "2".into(),
        }),
        MatrixEvent::EditNotSent {
            send: 1,
            reason: "the session ended".into(),
        },
        MatrixEvent::EditUnsure(1),
        MatrixEvent::NotDeleted(crate::model::ItemRef::Event("$1".into())),
        MatrixEvent::MessageWent {
            number: "1".into(),
            event_id: "$1".into(),
        },
        MatrixEvent::MessagesFound(vec![("1".into(), "$1".into())]),
        MatrixEvent::FilesUnsure { send: 1, from: 0 },
        MatrixEvent::NotSent("Could not vote: the connection stopped before it was sent".into()),
        MatrixEvent::AloneUnsure("your vote"),
        MatrixEvent::SendsWait {
            room_id: a(),
            waiting: Some(crate::matrix::Waiting {
                messages: vec![(None, 2)],
                first: None,
                step: crate::matrix::LaneStep::Earlier,
            }),
        },
        MatrixEvent::QueueWaits {
            room_id: a(),
            held_up: Some(crate::matrix::HeldUp::NoConnection),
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
                maybe_sent: false,
            }],
            more: 0,
        },
        MatrixEvent::Waited(crate::matrix::Waited {
            rooms: vec![(a(), 1)],
            ..Default::default()
        }),
        MatrixEvent::NothingWaited,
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
            way: WayOut::Leave,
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
            save: 1,
        },
        MatrixEvent::IgnoredUsers(vec!["@spam:example.org".into()]),
        MatrixEvent::IgnoreResult {
            request: 1,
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
        MatrixEvent::TryEnded {
            attempt: Attempt {
                send: DirectSend::PollEnd {
                    room_id: a(),
                    poll_event_id: event(),
                },
                number: "1".into(),
            },
            open: true,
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
            why: "the session ended".into(),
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
        MatrixEvent::Agent(AgentEvent::WatchEnded {
            room_id: a(),
            reason: "left".into(),
        }),
    ]
}

/// The app hears an event without a session, or it drops it: one of the two holds for each kind,
/// also for each that comes inside of another.
#[test]
fn every_event_is_heard_without_a_session_or_seen_to_be_dropped() {
    let (app, _, _) = session();
    let kinds = |events: Vec<MatrixEvent>| -> BTreeSet<String> {
        events.iter().map(samples::whole_kind_of).collect()
    };
    let dropped = kinds(late(&app));
    let unheard = samples_of_all(&app).filter(|event| !App::heard_while_logged_out(event));
    let mut wrong = Vec::new();
    for kind in kinds(unheard.collect()).difference(&dropped) {
        wrong.push(format!(
            "nobody has decided whether the app hears `{kind}` while no session is there. If it \
             has to, name it in `heard_while_logged_out` in engine/src/app/matrix_events.rs. If \
             not, add one to `by_hand` in engine/src/app/late_news.rs, or its name to \
             `OF_THE_SESSION` there if it comes inside of another: then the tests see that \
             nothing comes of it"
        ));
    }
    let made = kinds(samples_of_all(&app).collect());
    for name in OF_THE_SESSION.split_whitespace() {
        if !made.contains(name) {
            wrong.push(format!(
                "there is no `{name}` any more: take it out of `OF_THE_SESSION` in \
                 engine/src/app/late_news.rs"
            ));
        }
    }
    none(&wrong);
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
        for event in late(&app) {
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

/// What a session was told goes with it: once it has ended, the app is as if it had never
/// heard any of it.
#[test]
fn nothing_a_session_was_told_is_left_when_it_has_ended() {
    type End = (&'static str, fn(&mut App));
    // What was written and not sent is kept for its account, until the user logs out.
    let ends: [End; 3] = [
        ("a login is needed", |app| {
            need_login(app);
            app.offline_drafts = Default::default();
        }),
        ("a login again is needed", |app| {
            need_reauth(app);
            app.offline_drafts = Default::default();
        }),
        ("the user logs out", |app| {
            app.modal = None;
            log_out(app);
        }),
    ];
    let mut left = Vec::new();
    for (end, end_it) in ends {
        let after = |told: Option<MatrixEvent>| {
            let (mut app, mut terminal, _commands) = session();
            if let Some(event) = told {
                app.on_matrix(event);
            }
            state(&mut app, &mut terminal);
            end_it(&mut app);
            app.take_os_requests();
            // They count on.
            app.timeline_rev = 0;
            app.ids_of = 0;
            state(&mut app, &mut terminal)
        };
        let (one, _, _) = session();
        let told_nothing = after(None);
        let events = || late(&one).into_iter();
        for (event, again) in events().zip(events()) {
            let told = after(Some(event));
            if told != told_nothing {
                left.push(format!(
                    "{end}: {again:?}\n{}",
                    differs(&told, &told_nothing)
                ));
            }
        }
    }
    assert!(left.is_empty(), "something is left of {}", left.join("\n"));
}

/// The words in which `told` is not as `told_nothing`.
fn differs(told: &str, told_nothing: &str) -> String {
    let words = told.split_whitespace().zip(told_nothing.split_whitespace());
    let differ = words.filter(|(told, nothing)| told != nothing);
    let some: Vec<String> = differ
        .take(5)
        .map(|(told, nothing)| format!("  {told} for {nothing}"))
        .collect();
    some.join("\n")
}

/// What the user had begun or opened goes, too: a question to the disk, the list that a
/// popup watches, the custom emoji of the room.
#[test]
fn nothing_the_user_had_begun_is_left_when_the_session_has_ended() {
    let (mut app, _terminal, _commands) = session();
    app.set_async_fs_queries(true);
    app.composer.set_text("/upload /mnt/nas/plans.txt");
    assert!(app.upload_command());
    assert!(app.fs_queries.upload_command.is_some());
    assert!(format!("{:?}", app.fs_queries).contains("outbox: 1"));
    app.want_emotes();
    app.on_matrix(MatrixEvent::EmotePacks {
        room_id: Some("!a".into()),
        catalog: EmoteCatalog {
            packs: vec![EmotePack::default()],
        },
    });
    assert_eq!(app.emotes.catalog.packs.len(), 1);
    app.open_keywords();
    assert!(app.keywords.watch.is_some());

    need_login(&mut app);
    let left = [
        ("the upload", app.fs_queries.upload_command.is_some()),
        ("its question", !app.take_fs_queries().is_empty()),
        ("the custom emoji", !app.emotes.catalog.packs.is_empty()),
        ("the watched list", app.keywords.watch.is_some()),
    ];
    let left: Vec<&str> = left.iter().filter(|it| it.1).map(|it| it.0).collect();
    assert!(left.is_empty(), "left: {left:?}");
}

/// Sets by hand what the app itself keeps of a chat, in one that has two rooms.
pub(super) fn keep_of_a_chat(app: &mut App) {
    let now = crate::time::Instant::now();
    let a = || "!a".to_owned();
    app.active = 1;
    app.active_from = Some(a());
    app.mention_from = Some(a());
    app.compose_mode = ComposeMode::Reply(0);
    app.edit_stash = Some("half written".into());
    app.typing_sent = Some(now);
    let thread = (a(), "$event".to_owned());
    app.threads.drafts.insert(thread, "half written".into());
    app.space = Some("!space".into());
    app.space_at = Some(0);
    app.space_rooms.insert(a());
    app.tell_later.push_back("Could not leave Alpha".into());
    app.counted_notices.insert(a(), now);
    app.shown_notices.push((now, Some(a())));
    app.saving.insert("file".into());
    app.saved.insert("file".into(), "/tmp/plans.txt".into());
    app.confirm_large = Some("file".into());
    app.previews.request("https://example.org/plans");
    let target = app.current_paste_target().unwrap();
    app.pending_pastes.push_back((1, target));
    app.pending_date_jump = Some((1, a()));
    app.toast_room = Some((a(), now));
    app.manage.pending_space = Some(("!space".into(), now));
    app.session_unsaved = true;
}

/// What the app itself keeps of a chat goes, too. Set by hand here, as nothing in [`late`]
/// leaves it.
#[test]
fn nothing_the_app_kept_of_a_chat_is_left_when_the_session_has_ended() {
    fn kept(app: &App) -> Vec<(&'static str, bool)> {
        vec![
            ("the open room", app.active != 0),
            ("where that was opened from", app.active_from.is_some()),
            (
                "where a mention was opened from",
                app.mention_from.is_some(),
            ),
            ("the reply", app.compose_mode != ComposeMode::Normal),
            ("what an edit put aside", app.edit_stash.is_some()),
            ("that we type", app.typing_sent.is_some()),
            ("a thread's draft", !app.threads.drafts.is_empty()),
            ("the space", app.space.is_some()),
            ("its place", app.space_at.is_some()),
            ("its rooms", !app.space_rooms.is_empty()),
            ("what is told later", !app.tell_later.is_empty()),
            ("a counted notice", !app.counted_notices.is_empty()),
            ("a shown notice", !app.shown_notices.is_empty()),
            ("a file on its way", !app.saving.is_empty()),
            ("a saved file", !app.saved.is_empty()),
            (
                "the question before a large file",
                app.confirm_large.is_some(),
            ),
            (
                "a link's preview",
                format!("{:?}", app.previews).contains("loading: 1"),
            ),
            ("a paste", !app.pending_pastes.is_empty()),
            ("a jump to a date", app.pending_date_jump.is_some()),
            ("the room a toast is of", app.toast_room.is_some()),
            ("the space to open", app.manage.pending_space.is_some()),
            ("that the rooms came", app.rooms_received),
            ("since when it runs", app.session_started.is_some()),
            ("that it could not be stored", app.session_unsaved),
        ]
    }
    let (mut app, _terminal, _commands) = session();
    keep_of_a_chat(&mut app);
    let names = |app: &App, is: bool| -> Vec<&'static str> {
        let some = kept(app).into_iter().filter(|(_, left)| *left == is);
        some.map(|(name, _)| name).collect()
    };
    assert_eq!(names(&app, false), [""; 0], "not set");

    need_login(&mut app);
    assert_eq!(names(&app, true), [""; 0], "left");
}

/// What the server has of a device's own keys goes with the session, whether the window about it
/// is open or still waits: nothing of it is said to the next account.
#[test]
fn what_became_of_a_devices_own_keys_is_not_told_to_the_next_account() {
    type End = (&'static str, fn(&mut App));
    let ends: [End; 3] = [
        ("a login is needed", need_login),
        ("a login again is needed", need_reauth),
        ("the user logs out", log_out),
    ];
    for (end, end_it) in ends {
        for own_keys in [OwnKeys::Gone, OwnKeys::Lost, OwnKeys::SentAgain] {
            for typing in [false, true] {
                let what = format!("{end}, {own_keys:?}, typing: {typing}");
                let (mut app, mut terminal, _commands) = session();
                app.verify.last_key = typing.then(crate::time::Instant::now);
                app.on_matrix(MatrixEvent::Security(Security {
                    own_keys,
                    ..Security::default()
                }));
                let told = own_keys != OwnKeys::Gone;
                let open = matches!(app.modal, Some(Modal::Toast(_)));
                assert_eq!(open, told && !typing, "{what}");
                assert_eq!(!app.tell_later.is_empty(), told && typing, "{what}");
                if end == "the user logs out" {
                    // (Who does that has closed the window first.)
                    app.modal = None;
                }

                end_it(&mut app);
                need_login(&mut app);
                app.on_matrix(MatrixEvent::LoggedIn {
                    user_id: "@other:example.org".into(),
                });
                app.on_matrix(MatrixEvent::Rooms(vec![room("!c", "Gamma")]));
                app.verify.last_key = None;
                app.tell_later_tick();
                let screen = state(&mut app, &mut terminal);
                assert!(app.verify.security.is_none(), "{what}");
                assert!(app.modal.is_none(), "{what}\n{screen}");
                assert!(app.toast.is_none(), "{what}\n{screen}");
            }
        }
    }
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
    let reauth = || MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "expired".into(),
    };
    type Heard = fn(&App) -> bool;
    let after_the_end: Vec<(MatrixEvent, Heard)> = vec![
        (
            MatrixEvent::Blocked {
                hold: Hold::Keyring,
                reason: "the keyring is locked".into(),
            },
            |app| form(app).is_some_and(|form| form.can_try_again()),
        ),
        (reauth(), |app| {
            form(app).is_some_and(|form| form.is_reauth())
        }),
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
                save: 1,
            },
            |app| format!("{:?}", app.offline_drafts).contains("file_waits: 0"),
        ),
        (
            MatrixEvent::DraftsKept {
                user_id: "@me:example.org".into(),
                places: vec![("!a".into(), None)],
                noted: true,
            },
            |app| app.drafts_here(Some("@me:example.org")).is_empty(),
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
        // (That a draft is stored counts only while there is that store: the same session is to go
        // on.)
        match event {
            MatrixEvent::DraftSaved { .. } => app.on_matrix(reauth()),
            _ => need_login(&mut app),
        }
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
