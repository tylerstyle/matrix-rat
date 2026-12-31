//! Where the worker handles a command: each has one home, and an arm for it there.

use super::MatrixCmd;

/// Which part of the worker handles a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Home {
    /// `Worker::wait_for_login`, while there is no session (and what listens during a
    /// login).
    Login,
    /// The loop of a session, `Worker::run_session`.
    Session,
    /// `Timelines::handle_in_session`, which that loop hands it to.
    Timelines,
}

impl MatrixCmd {
    /// Where the command is handled. What has its home in a session is ignored while there
    /// is none, but for what `Worker::wait_for_login` names; what is for a login is ignored
    /// in a session.
    pub(super) fn home(&self) -> Home {
        match self {
            Self::LoginPassword { .. }
            | Self::LoginBrowser { .. }
            | Self::LoginQr { .. }
            | Self::LoginQrDigits { .. }
            | Self::CancelLogin
            | Self::RetryRestore
            | Self::ReauthPassword { .. }
            | Self::ReauthBrowser
            | Self::KeepDrafts { .. } => Home::Login,
            Self::Recover { .. }
            | Self::EnsureEmotePacks { .. }
            | Self::SetImagePackEnabledGlobally { .. }
            | Self::Logout
            | Self::Previews(_)
            | Self::NudgeSync
            | Self::NudgeSyncAfterFocus
            | Self::NetworkGone
            | Self::PauseSync
            | Self::ResumeSync
            | Self::Abandon
            | Self::Shutdown
            | Self::Verification(_)
            | Self::Manage(_)
            | Self::SearchMessages { .. }
            | Self::CancelSearch
            | Self::WaitedTold
            | Self::AskQueued { .. }
            | Self::SearchHistory { .. }
            | Self::IgnoreUser { .. }
            | Self::UnignoreUser { .. }
            | Self::ReportContent { .. }
            | Self::SearchUsers { .. }
            | Self::CancelUserSearch
            | Self::Devices(_)
            | Self::Keywords(_)
            | Self::Push(_)
            | Self::Identity(_)
            | Self::FetchUserProfile { .. }
            | Self::SetOwnDisplayName { .. }
            | Self::SetOwnAvatar { .. }
            | Self::RemoveOwnAvatar
            | Self::SearchDirectory { .. }
            | Self::DirectoryNextPage { .. }
            | Self::CancelDirectorySearch
            | Self::Collect(_)
            | Self::MeasureStores { .. }
            | Self::DeclineCall { .. }
            | Self::OpenCallLink { .. } => Home::Session,
            #[cfg(not(target_family = "wasm"))]
            Self::Agent(_) => Home::Session,
            Self::OpenRoom { .. }
            | Self::CloseRoom
            | Self::OpenEvent { .. }
            | Self::CancelOpenEvent { .. }
            | Self::Paginate { .. }
            | Self::PaginateForwards { .. }
            | Self::Send { .. }
            | Self::Edit { .. }
            | Self::WatchEdits(_)
            | Self::SendPoll { .. }
            | Self::EditPoll { .. }
            | Self::VotePoll { .. }
            | Self::EndPoll { .. }
            | Self::SendSticker { .. }
            | Self::ToggleReaction { .. }
            | Self::Redact { .. }
            | Self::Pin { .. }
            | Self::FetchPinned { .. }
            | Self::Forward { .. }
            | Self::Retry { .. }
            | Self::Discard { .. }
            | Self::Typing { .. }
            | Self::MarkRead { .. }
            | Self::SetUnread { .. }
            | Self::MarkRoomsRead { .. }
            | Self::Join { .. }
            | Self::FetchImage { .. }
            | Self::SaveFile { .. }
            | Self::FetchAudio { .. }
            | Self::CancelAudio
            | Self::FetchVideo { .. }
            | Self::CancelVideo
            | Self::FetchSpeech { .. }
            | Self::CancelSpeech { .. }
            | Self::LinkPreview { .. }
            | Self::FetchAvatar { .. }
            | Self::FetchEmotePicture { .. }
            | Self::FetchAnimation { .. }
            | Self::FetchBrowserAnim { .. }
            | Self::OpenThread { .. }
            | Self::InThread { .. }
            | Self::SendFiles { .. }
            | Self::TakeFileOut { .. }
            | Self::BigUpload(_)
            | Self::FetchMembers { .. }
            | Self::SaveDraft { .. }
            | Self::ForgetDrafts { .. }
            | Self::Saved(_)
            | Self::RetryDecryption { .. }
            | Self::FetchSource { .. }
            | Self::FetchEditHistory { .. }
            | Self::ListThreads { .. }
            | Self::EventByTimestamp { .. } => Home::Timelines,
        }
    }

    /// The command came to its home, and nothing there handles it: a fault of this program,
    /// which the tests below find. A release goes on without the command.
    pub(super) fn has_no_arm(self) {
        let (name, _) = self.name_and_parts(false);
        tracing::error!(command = name, "nothing handles this command");
        debug_assert!(false, "nothing handles the command {name}");
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use matrix_sdk::ruma::events::room::MediaSource;
    use serde_json::json;

    use super::super::between_sessions::NOT_CONNECTED;
    use super::super::spaces::fake;
    use super::super::*;
    use super::*;
    use crate::files::{PickedFile, SaveTo, Source};
    use crate::model::{Attachment, ItemRef, MediaKind, MediaRef};
    use crate::picture_metadata::Metadata;

    const ROOM: &str = "!nowhere:localhost";
    const EVENT: &str = "$nothing:localhost";
    const PICTURE: &str = "mxc://localhost/nothing";

    /// `one_of_each()`: every command there is, once. The compiler asks for a line for each:
    /// its pattern (one command each) and a sample, which does no harm where it is sent. The same
    /// for the commands of some subjects, below.
    macro_rules! one_of_each {
        ($seen:vis $all:ident: $kind:ty; $($command:pat_param => $sample:expr,)*) => {
            $seen fn $all() -> Vec<$kind> {
                let _complete = |command: $kind| match command {
                    $($command => {})*
                };
                vec![$({
                    let sample = $sample;
                    assert!(matches!(sample, $command), "a sample of another command");
                    sample
                }),*]
            }
        };
    }

    one_of_each! {
        pub(in crate::matrix) one_of_each: MatrixCmd;
        MatrixCmd::LoginPassword { .. } => MatrixCmd::LoginPassword {
            homeserver: String::new(),
            username: "alice".into(),
            password: String::from("pw").into(),
        },
        MatrixCmd::LoginBrowser { .. } => MatrixCmd::LoginBrowser { homeserver: String::new() },
        MatrixCmd::LoginQr { .. } => MatrixCmd::LoginQr { request: 1, homeserver: String::new() },
        MatrixCmd::LoginQrDigits { .. } => MatrixCmd::LoginQrDigits { request: 1, digits: 12 },
        MatrixCmd::CancelLogin => MatrixCmd::CancelLogin,
        MatrixCmd::RetryRestore => MatrixCmd::RetryRestore,
        MatrixCmd::ReauthPassword { .. } => MatrixCmd::ReauthPassword {
            password: String::from("pw").into(),
        },
        MatrixCmd::ReauthBrowser => MatrixCmd::ReauthBrowser,
        MatrixCmd::Recover { .. } => MatrixCmd::Recover { key: String::from("no key").into() },
        MatrixCmd::EnsureEmotePacks { .. } => MatrixCmd::EnsureEmotePacks { room_id: None },
        MatrixCmd::SetImagePackEnabledGlobally { .. } => MatrixCmd::SetImagePackEnabledGlobally {
            room_id: ROOM.into(),
            state_key: String::new(),
            enabled: false,
        },
        MatrixCmd::Logout => MatrixCmd::Logout,
        MatrixCmd::Previews(_) => MatrixCmd::Previews(true),
        MatrixCmd::NudgeSync => MatrixCmd::NudgeSync,
        MatrixCmd::NudgeSyncAfterFocus => MatrixCmd::NudgeSyncAfterFocus,
        MatrixCmd::NetworkGone => MatrixCmd::NetworkGone,
        // Until the resume right after it the session keeps what comes, unhandled.
        MatrixCmd::PauseSync => MatrixCmd::PauseSync,
        MatrixCmd::ResumeSync => MatrixCmd::ResumeSync,
        MatrixCmd::Abandon => MatrixCmd::Abandon,
        MatrixCmd::Shutdown => MatrixCmd::Shutdown,
        MatrixCmd::Verification(_) => MatrixCmd::Verification(VerifyCmd::Answer {
            flow: 0,
            answer: Answer::Cancel,
        }),
        MatrixCmd::Manage(_) => MatrixCmd::Manage(ManageCmd::StopInfo),
        MatrixCmd::SearchMessages { .. } => MatrixCmd::SearchMessages {
            generation: 1,
            query: "word".into(),
        },
        MatrixCmd::CancelSearch => MatrixCmd::CancelSearch,
        MatrixCmd::WaitedTold => MatrixCmd::WaitedTold,
        MatrixCmd::AskQueued { .. } => MatrixCmd::AskQueued {
            request: 1,
            room_id: None,
        },
        MatrixCmd::SearchHistory { .. } => MatrixCmd::SearchHistory { enabled: false },
        MatrixCmd::IgnoreUser { .. } => MatrixCmd::IgnoreUser {
            request: 1,
            user_id: "@bob:localhost".into(),
        },
        MatrixCmd::UnignoreUser { .. } => MatrixCmd::UnignoreUser {
            request: 1,
            user_id: "@bob:localhost".into(),
        },
        MatrixCmd::ReportContent { .. } => MatrixCmd::ReportContent {
            room_id: ROOM.into(),
            event_id: EVENT.into(),
            reason: None,
        },
        MatrixCmd::SearchUsers { .. } => MatrixCmd::SearchUsers {
            generation: 1,
            query: "bob".into(),
        },
        MatrixCmd::CancelUserSearch => MatrixCmd::CancelUserSearch,
        MatrixCmd::Devices(_) => MatrixCmd::Devices(DevicesCmd::Watch(None)),
        MatrixCmd::Keywords(_) => MatrixCmd::Keywords(KeywordsCmd::Watch(None)),
        MatrixCmd::Push(_) => MatrixCmd::Push(PushCmd::Unregister { request: 1, pushkey: None }),
        MatrixCmd::Identity(_) => MatrixCmd::Identity(IdentityCmd::Watch(None)),
        MatrixCmd::FetchUserProfile { .. } => MatrixCmd::FetchUserProfile {
            request: 1,
            user_id: "@bob:localhost".into(),
            room_id: None,
        },
        MatrixCmd::SetOwnDisplayName { .. } => MatrixCmd::SetOwnDisplayName { name: None },
        MatrixCmd::SetOwnAvatar { .. } => MatrixCmd::SetOwnAvatar {
            source: Source::Path(no_folder().join("cat.png")),
            metadata: Metadata::Keep,
        },
        MatrixCmd::RemoveOwnAvatar => MatrixCmd::RemoveOwnAvatar,
        MatrixCmd::SearchDirectory { .. } => MatrixCmd::SearchDirectory {
            generation: 1,
            query: "cats".into(),
            server: None,
        },
        MatrixCmd::DirectoryNextPage { .. } => MatrixCmd::DirectoryNextPage { generation: 1 },
        MatrixCmd::CancelDirectorySearch => MatrixCmd::CancelDirectorySearch,
        MatrixCmd::Collect(_) => MatrixCmd::Collect(CollectCmd::Cancel),
        MatrixCmd::MeasureStores { .. } => MatrixCmd::MeasureStores { generation: 1 },
        MatrixCmd::DeclineCall { .. } => MatrixCmd::DeclineCall {
            room_id: ROOM.into(),
            event_id: EVENT.into(),
        },
        MatrixCmd::OpenCallLink { .. } => MatrixCmd::OpenCallLink { room_id: ROOM.into() },
        MatrixCmd::Agent(_) => MatrixCmd::Agent(AgentCmd::GiveUp { request: 1 }),
        MatrixCmd::OpenRoom { .. } => MatrixCmd::OpenRoom { room_id: ROOM.into(), generation: 1 },
        MatrixCmd::CloseRoom => MatrixCmd::CloseRoom,
        MatrixCmd::OpenEvent { .. } => MatrixCmd::OpenEvent {
            room_id: ROOM.into(),
            event_id: EVENT.into(),
            thread_root: None,
            generation: 2,
        },
        MatrixCmd::CancelOpenEvent { .. } => MatrixCmd::CancelOpenEvent { generation: 2 },
        MatrixCmd::Paginate { .. } => MatrixCmd::Paginate { room_id: ROOM.into(), generation: 1 },
        MatrixCmd::PaginateForwards { .. } => MatrixCmd::PaginateForwards {
            room_id: ROOM.into(),
            generation: 1,
        },
        MatrixCmd::Send { .. } => send(1),
        MatrixCmd::Edit { .. } => MatrixCmd::Edit {
            send: 1,
            room_id: ROOM.into(),
            item: item(),
            message: crate::format::parse("hello"),
        },
        MatrixCmd::WatchEdits(_) => MatrixCmd::WatchEdits(vec![NotedEdit {
            send: 1,
            room_id: ROOM.into(),
            message: "1".into(),
            change: "2".into(),
        }]),
        MatrixCmd::SendPoll { .. } => MatrixCmd::SendPoll {
            room_id: ROOM.into(),
            question: "Tea?".into(),
            answers: vec!["Yes".into(), "No".into()],
            disclosed: true,
            max_selections: 1,
        },
        MatrixCmd::EditPoll { .. } => MatrixCmd::EditPoll {
            room_id: ROOM.into(),
            item: item(),
            question: "Tea?".into(),
            answers: vec!["Yes".into(), "No".into()],
            disclosed: true,
            max_selections: 1,
        },
        MatrixCmd::VotePoll { .. } => MatrixCmd::VotePoll {
            room_id: ROOM.into(),
            poll_event_id: EVENT.into(),
            answers: vec!["1".into()],
        },
        MatrixCmd::EndPoll { .. } => MatrixCmd::EndPoll {
            room_id: ROOM.into(),
            poll_event_id: EVENT.into(),
            number: Some("1".into()),
        },
        MatrixCmd::SendSticker { .. } => MatrixCmd::SendSticker {
            room_id: ROOM.into(),
            name: "cat".into(),
            url: PICTURE.into(),
            dimensions: None,
            size: None,
            mime: None,
        },
        MatrixCmd::ToggleReaction { .. } => MatrixCmd::ToggleReaction {
            room_id: ROOM.into(),
            item: item(),
            key: "+".into(),
            shortcode: None,
        },
        MatrixCmd::Redact { .. } => MatrixCmd::Redact {
            room_id: ROOM.into(),
            item: item(),
            reason: None,
        },
        MatrixCmd::Pin { .. } => MatrixCmd::Pin {
            room_id: ROOM.into(),
            event_id: EVENT.into(),
            pinned: true,
        },
        MatrixCmd::FetchPinned { .. } => MatrixCmd::FetchPinned { room_id: ROOM.into() },
        MatrixCmd::Forward { .. } => MatrixCmd::Forward {
            from_room_id: ROOM.into(),
            event_id: EVENT.into(),
            to_room_id: ROOM.into(),
            number: Some("1".into()),
        },
        MatrixCmd::Retry { .. } => MatrixCmd::Retry { room_id: ROOM.into(), item: item() },
        MatrixCmd::Discard { .. } => MatrixCmd::Discard { room_id: ROOM.into(), item: item() },
        MatrixCmd::Typing { .. } => MatrixCmd::Typing { room_id: ROOM.into(), typing: true },
        MatrixCmd::MarkRead { .. } => MatrixCmd::MarkRead { room_id: ROOM.into(), public: false },
        MatrixCmd::SetUnread { .. } => MatrixCmd::SetUnread { room_id: ROOM.into(), unread: true },
        MatrixCmd::MarkRoomsRead { .. } => MatrixCmd::MarkRoomsRead {
            room_ids: vec![ROOM.into()],
            public: false,
        },
        MatrixCmd::Join { .. } => MatrixCmd::Join { room_id: ROOM.into() },
        MatrixCmd::FetchImage { .. } => MatrixCmd::FetchImage {
            key: PICTURE.into(),
            media: media(),
            size: None,
            full: false,
            max_pixels: None,
        },
        MatrixCmd::SaveFile { .. } => MatrixCmd::SaveFile {
            file: file(),
            to: SaveTo::Download,
            open: false,
            max_bytes: None,
        },
        MatrixCmd::FetchAudio { .. } => MatrixCmd::FetchAudio { id: 1, file: file(), dir: None },
        MatrixCmd::CancelAudio => MatrixCmd::CancelAudio,
        MatrixCmd::FetchVideo { .. } => MatrixCmd::FetchVideo {
            id: 1,
            file: file(),
            max_bytes: 1024,
        },
        MatrixCmd::CancelVideo => MatrixCmd::CancelVideo,
        MatrixCmd::FetchSpeech { .. } => MatrixCmd::FetchSpeech {
            id: 1,
            file: file(),
            dir: no_folder(),
        },
        MatrixCmd::CancelSpeech { .. } => MatrixCmd::CancelSpeech { id: 1 },
        MatrixCmd::LinkPreview { .. } => MatrixCmd::LinkPreview {
            url: "https://localhost/".into(),
        },
        MatrixCmd::FetchAvatar { .. } => MatrixCmd::FetchAvatar { url: PICTURE.into() },
        MatrixCmd::FetchEmotePicture { .. } => MatrixCmd::FetchEmotePicture { url: PICTURE.into() },
        MatrixCmd::FetchAnimation { .. } => MatrixCmd::FetchAnimation {
            key: PICTURE.into(),
            media: media(),
            size: None,
            viewer: false,
            job: crate::images::Job {
                id: 1,
                size: (4, 3),
                graphics: crate::images::testing::kitty_that_plays(),
            },
        },
        MatrixCmd::FetchBrowserAnim { .. } => MatrixCmd::FetchBrowserAnim {
            key: PICTURE.into(),
            media: media(),
            size: None,
            max_bytes: 1024,
        },
        MatrixCmd::OpenThread { .. } => MatrixCmd::OpenThread {
            room_id: ROOM.into(),
            root: EVENT.into(),
            generation: 3,
        },
        MatrixCmd::InThread { .. } => MatrixCmd::InThread {
            root: EVENT.into(),
            command: Box::new(send(2)),
        },
        MatrixCmd::SendFiles { .. } => MatrixCmd::SendFiles {
            send: 3,
            room_id: ROOM.into(),
            files: vec![no_folder().join("notes.txt").into()],
            caption: None,
            reply_to: None,
            metadata: Metadata::Keep,
            noted: Vec::new(),
        },
        MatrixCmd::TakeFileOut { .. } => MatrixCmd::TakeFileOut { send: 3, at: 0 },
        MatrixCmd::BigUpload(_) => MatrixCmd::BigUpload(BigUploadCmd::Told),
        MatrixCmd::FetchMembers { .. } => MatrixCmd::FetchMembers { room_id: ROOM.into() },
        MatrixCmd::KeepDrafts { .. } => MatrixCmd::KeepDrafts {
            user_id: "@alice:localhost".into(),
            drafts: Vec::new(),
            unsent: Default::default(),
        },
        MatrixCmd::SaveDraft { .. } => MatrixCmd::SaveDraft {
            room_id: ROOM.into(),
            text: "hello".into(),
            below_stored: false,
            tell: true,
        },
        MatrixCmd::ForgetDrafts { .. } => MatrixCmd::ForgetDrafts {
            room_id: ROOM.into(),
            threads: Vec::new(),
        },
        MatrixCmd::Saved(_) => MatrixCmd::Saved(SavedCmd::Fetch { request: 1, items: Vec::new() }),
        MatrixCmd::RetryDecryption { .. } => MatrixCmd::RetryDecryption {
            room_id: ROOM.into(),
            event_id: EVENT.into(),
        },
        MatrixCmd::FetchSource { .. } => MatrixCmd::FetchSource {
            request: 1,
            room_id: ROOM.into(),
            item: item(),
        },
        MatrixCmd::FetchEditHistory { .. } => MatrixCmd::FetchEditHistory {
            request: 1,
            room_id: ROOM.into(),
            item: item(),
        },
        MatrixCmd::ListThreads { .. } => MatrixCmd::ListThreads {
            room_id: ROOM.into(),
            from: None,
            mine: false,
            generation: 1,
        },
        MatrixCmd::EventByTimestamp { .. } => MatrixCmd::EventByTimestamp {
            request: 1,
            room_id: ROOM.into(),
            ts_ms: 1,
        },
    }

    one_of_each! {
        one_of_each_big_upload: BigUploadCmd;
        BigUploadCmd::Start { .. } => BigUploadCmd::Start {
            upload: 1,
            attempt: 1,
            room_id: ROOM.into(),
            file: PickedFile::from_bytes("film.mp4", "video/mp4", vec![7; 10]),
            caption: None,
            reply_to: None,
            metadata: Metadata::Keep,
        },
        BigUploadCmd::Cancel { .. } => BigUploadCmd::Cancel { upload: 1 },
        BigUploadCmd::Waiting { .. } => BigUploadCmd::Waiting {
            room_id: ROOM.into(),
            files: Vec::new(),
        },
        BigUploadCmd::Forget { .. } => BigUploadCmd::Forget { uploads: Vec::new() },
        BigUploadCmd::Told => BigUploadCmd::Told,
        BigUploadCmd::Keep { .. } => BigUploadCmd::Keep { uploads: Vec::new() },
    }

    one_of_each! {
        one_of_each_collection: CollectCmd;
        CollectCmd::Unread { .. } => CollectCmd::Unread {
            request: 1,
            room_id: ROOM.into(),
            from: None,
            newest: 1,
        },
        CollectCmd::Last { .. } => CollectCmd::Last { request: 1, room_id: ROOM.into(), count: 1 },
        CollectCmd::Archive { .. } => CollectCmd::Archive {
            request: 1,
            room_id: ROOM.into(),
            span: crate::collect::Span::Loaded,
            to: SaveTo::Download,
            room_name: "Lunch".into(),
            file_name: "lunch.md".into(),
        },
        CollectCmd::Gallery { .. } => CollectCmd::Gallery {
            request: 1,
            room_id: ROOM.into(),
            from: None,
            most: 1,
            memory: None,
        },
        CollectCmd::Cancel => CollectCmd::Cancel,
    }

    one_of_each! {
        one_of_each_for_an_agent: AgentCmd;
        AgentCmd::Send { .. } => AgentCmd::Send {
            request: 1,
            room_id: ROOM.into(),
            text: "hello".into(),
            key: None,
        },
        AgentCmd::Read { .. } => AgentCmd::Read { request: 1, room_id: ROOM.into(), limit: 1 },
        AgentCmd::Watch { .. } => AgentCmd::Watch { room_id: ROOM.into() },
        AgentCmd::Unwatch { .. } => AgentCmd::Unwatch { room_id: ROOM.into() },
        AgentCmd::Reply { .. } => AgentCmd::Reply {
            request: 1,
            room_id: ROOM.into(),
            event_id: EVENT.into(),
            text: "hello".into(),
            key: None,
        },
        AgentCmd::Page { .. } => AgentCmd::Page {
            request: 1,
            room_id: ROOM.into(),
            before: EVENT.into(),
            limit: 1,
        },
        AgentCmd::Edit { .. } => AgentCmd::Edit {
            request: 1,
            room_id: ROOM.into(),
            event_id: EVENT.into(),
            signature: "[a] ".into(),
            text: "hello".into(),
            key: None,
        },
        AgentCmd::React { .. } => AgentCmd::React {
            request: 1,
            room_id: ROOM.into(),
            event_id: EVENT.into(),
            key: "+".into(),
        },
        AgentCmd::Find { .. } => AgentCmd::Find {
            request: 1,
            room_id: ROOM.into(),
            event_id: EVENT.into(),
        },
        AgentCmd::Fetch { .. } => AgentCmd::Fetch { request: 1, file: HeldFile::for_test("it") },
        AgentCmd::Upload { .. } => AgentCmd::Upload {
            request: 1,
            room_id: ROOM.into(),
            file: Box::new(FileToSend {
                name: "a.txt".into(),
                bytes: b"abc".to_vec(),
                signature: None,
                caption: None,
                reply_to: None,
                key: None,
                place: std::sync::Arc::new(tokio::sync::Semaphore::new(1))
                    .try_acquire_owned()
                    .unwrap(),
            }),
        },
        AgentCmd::GiveUp { .. } => AgentCmd::GiveUp { request: 1 },
    }

    /// Every command there is, and of the subjects whose commands are refused each in its own way
    /// while the worker begins its session anew (`refuse_command_during_restart`) every one of
    /// theirs. Of the other subjects one is enough: all of theirs are refused in the same way.
    pub(crate) fn every_command() -> Vec<MatrixCmd> {
        let uploads = one_of_each_big_upload()
            .into_iter()
            .map(MatrixCmd::BigUpload);
        let collections = one_of_each_collection().into_iter().map(MatrixCmd::Collect);
        let agents = one_of_each_for_an_agent().into_iter().map(MatrixCmd::Agent);
        let all = one_of_each().into_iter().chain(uploads);
        all.chain(collections).chain(agents).collect()
    }

    fn no_folder() -> PathBuf {
        std::env::temp_dir().join("matrix-rat-never-made")
    }

    fn item() -> ItemRef {
        ItemRef::Event(EVENT.into())
    }

    fn media() -> Box<MediaRef> {
        Box::new(MediaRef {
            full: MediaSource::Plain(PICTURE.into()),
            thumbnail: None,
        })
    }

    fn file() -> Attachment {
        Attachment {
            key: PICTURE.into(),
            name: "sound.ogg".into(),
            size: None,
            kind: MediaKind::Voice,
            source: Box::new(MediaSource::Plain(PICTURE.into())),
            audio: None,
            mime: None,
            gif_loop: false,
        }
    }

    fn send(send: u64) -> MatrixCmd {
        MatrixCmd::Send {
            send,
            room_id: ROOM.into(),
            message: crate::format::parse("hello"),
            reply_to: None,
        }
    }

    /// The real worker, in a profile of its own.
    struct Running {
        root: PathBuf,
        handle: MatrixHandle,
        events: MatrixEventRx,
    }

    impl Running {
        /// Waiting for a login.
        async fn start() -> Self {
            let root = test_folder("home");
            let paths = Paths {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
                log_dir: root.join("log"),
                runtime_dir: root.join("run"),
                profile: "home".into(),
            };
            paths.create_dirs().unwrap();
            let (handle, events) = spawn_with(paths, WorkerOptions::agent(SecretStoreMode::File));
            let mut running = Self {
                root,
                handle,
                events,
            };
            running
                .until("the login screen", |event| {
                    matches!(event, MatrixEvent::NeedLogin { .. })
                })
                .await;
            running
        }

        /// In a session of the server, synced.
        async fn in_session(server: &fake::Server) -> Self {
            let mut running = Self::start().await;
            running.handle.send(MatrixCmd::LoginPassword {
                homeserver: server.url.clone(),
                username: "alice".into(),
                password: String::from("pw").into(),
            });
            running
                .until("the first sync", |event| {
                    matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
                })
                .await;
            running
        }

        /// The next event, `None` once the worker has ended. A command that nothing handles
        /// is a crash in a test.
        async fn next(&mut self) -> Option<MatrixEvent> {
            let next = tokio::time::timeout(Duration::from_secs(30), self.events.recv());
            let event = next.await.expect("the worker says nothing more");
            assert!(
                !matches!(event, Some(MatrixEvent::WorkerCrashed)),
                "nothing handles one of the commands: its name is in the panic above"
            );
            event
        }

        async fn until(&mut self, what: &str, wanted: impl Fn(&MatrixEvent) -> bool) {
            loop {
                let event = self.next().await;
                let event = event.unwrap_or_else(|| panic!("the worker ended before {what}"));
                if wanted(&event) {
                    return;
                }
            }
        }

        /// The worker takes what was sent to it, and ends.
        async fn shut_down(mut self) {
            self.handle.send(MatrixCmd::Shutdown);
            while self.next().await.is_some() {}
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    async fn syncing_server() -> fake::Server {
        let answer = fake::syncing(|answer| (answer == 0).then(|| json!({})));
        fake::Server::answering(json!({}), Box::new(answer)).await
    }

    /// Every command for a session has an arm in its loop or in `Timelines`: none of them
    /// is dropped there without a word.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_handles_every_command_that_is_for_one() {
        let ends = |command: &MatrixCmd| {
            matches!(
                command,
                MatrixCmd::Logout | MatrixCmd::Abandon | MatrixCmd::Shutdown
            )
        };
        let (ending, others): (Vec<_>, Vec<_>) = one_of_each()
            .into_iter()
            .filter(|command| command.home() != Home::Login)
            .partition(ends);
        let server = syncing_server().await;

        let mut session = Running::in_session(&server).await;
        for command in others {
            session.handle.send(command);
        }
        // The session is still there after them all, so it was the one that took them.
        session.handle.send(send(99));
        session
            .until("the answer to the last one", |event| match event {
                MatrixEvent::TextNotSent { send: 99, reason } => {
                    assert_ne!(
                        reason, NOT_CONNECTED,
                        "one of the commands ended the session"
                    );
                    true
                }
                _ => false,
            })
            .await;
        session.shut_down().await;

        for command in ending {
            let session = Running::in_session(&server).await;
            session.handle.send(command);
            session.shut_down().await;
        }
    }

    /// The same for the commands of a login, while the worker waits for one. The server
    /// never answers, so each login is still under way when the worker is told to end.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_wait_for_a_login_handles_every_command_that_is_for_one() {
        let silent = Box::new(|_: &fake::Request| Some(fake::Reply::Never));
        let server = fake::Server::answering(json!({}), silent).await;
        for mut command in one_of_each() {
            if command.home() != Home::Login {
                continue;
            }
            if let MatrixCmd::LoginPassword { homeserver, .. }
            | MatrixCmd::LoginBrowser { homeserver }
            | MatrixCmd::LoginQr { homeserver, .. } = &mut command
            {
                homeserver.clone_from(&server.url);
            }
            let waiting = Running::start().await;
            waiting.handle.send(command);
            waiting.shut_down().await;
        }
    }

    /// What is said of a command that nothing handles is its name: no word of its content.
    #[test]
    fn a_command_that_nothing_handles_is_told_by_its_name_alone() {
        let command = MatrixCmd::InThread {
            root: "$secret:example.org".into(),
            command: Box::new(MatrixCmd::SearchMessages {
                generation: 7,
                query: "secret".into(),
            }),
        };
        let told = std::panic::catch_unwind(|| command.has_no_arm()).unwrap_err();
        let told = told.downcast_ref::<String>().expect("words");
        assert_eq!(told, "nothing handles the command InThread");
    }
}
