//! One or more of every [`MatrixEvent`], for tests that let the app hear whatever a worker
//! can say.
//!
//! The lists below name every kind of event: a new one does not compile until it has a line.
//! A sample answers what the app asked ([`Asked`]), with the number the app gave it, so that
//! it is heard and not dropped as late. All of it is made up.

use super::App;
use crate::images::{BrowserAnim, Decoded};
use crate::matrix::{
    AgentEvent, Archived, Attempt, BackupUpload, BigUploadCmd, BigUploadState, BigUploadUpdate,
    CatchOutcome, Catching, Change, CodeData, CollectCmd, CollectEvent, CustomEmoji, DevicesCmd,
    DevicesEvent, DirectSend, DirectoryPage, EditHistory, EditVersion, EmoteCatalog, EmotePack,
    EventSource, Fetching, GalleryEnd, GrantStep, GrantSupport, HistoryRun, Hold, IdentityCmd,
    IdentityEvent, Interrupted, InviteFailed, KeywordsCmd, KeywordsEvent, ManageCmd, ManageEvent,
    MatrixCmd, MatrixEvent, Notice, OwnProfile, OwnProfileAction, PastMessages, PreviewJoinRule,
    PreviewMembership, PublicRoom, PushCmd, PushEvent, QrLoginStep, ReactionSenders, ReauthKind,
    ReauthTarget, RecoveryKey, RecoveryOutcome, RecoveryStatus, Retried, RingingCall, RoomCategory,
    RoomDetails, RoomGuestAccess, RoomMember, RoomPreview, RoomSummary, SavedCmd, SavedEvent,
    SearchHit, Security, ServerBackup, Session, SessionList, SessionTrust, SetUpOutcome,
    SourceKind, SpaceEdit, SpaceSummary, StickerItem, SyncStatus, SyncTrouble, ThreadPage,
    UnreadText, UserMatch, UserProfile, UserSharedRoom, VerifyStage, VerifyUpdate, Waited,
};
use crate::model::{Message, PinnedMessage, Reaction, RoomPower, ThreadInfo};
use crate::way_out::WayOut;

/// Whose account the samples speak of.
pub(super) const ME: &str = "@alice:example.org";
/// Somebody else in its rooms.
const BOB: &str = "@bob:example.org";
/// The room that is open, unless the app has another.
pub(super) const ROOM: &str = "!room:example.org";
const OTHER_ROOM: &str = "!other:example.org";
const MXC: &str = "mxc://example.org/abcdef";
const LINK: &str = "https://example.org/page";
/// A message with a picture, with a file, and one that starts a thread.
const PICTURE: &str = "$picture:example.org";
const ROOT: &str = "$root:example.org";

/// What the worker knows when it answers: where the app is, and what it asked.
pub(super) struct Asked<'a> {
    pub(super) app: &'a App,
    /// The commands so far, oldest first.
    pub(super) commands: &'a [MatrixCmd],
}

impl Asked<'_> {
    /// What `of` finds in the last command it knows, also in one of a thread's.
    fn last<T>(&self, of: impl Fn(&MatrixCmd) -> Option<T>) -> Option<T> {
        self.commands.iter().rev().find_map(|command| {
            let mut command = command;
            while let MatrixCmd::InThread { command: inner, .. } = command {
                command = inner;
            }
            of(command)
        })
    }

    /// The number in the last command `of` knows; one that was never given without any.
    fn number(&self, of: impl Fn(&MatrixCmd) -> Option<u64>) -> u64 {
        self.last(of).unwrap_or(1)
    }

    fn generation(&self) -> u64 {
        self.app.generation
    }

    fn room(&self) -> String {
        self.app
            .open_room_id()
            .map_or_else(|| ROOM.to_owned(), ToOwned::to_owned)
    }
}

/// By the name of its kind, how to make some of an event.
pub(super) type Samples<T> = &'static [(&'static str, fn(&Asked) -> Vec<T>)];

/// One line for each kind of an event: how to make some of it.
macro_rules! samples {
    (
        $(#[$doc:meta])*
        $list:ident, $kind:ident, $event:ident:
        $($(#[$cfg:meta])* $name:ident => $make:expr;)+
    ) => {
        $(#[$doc])*
        pub(super) const $list: Samples<$event> =
            &[$($(#[$cfg])* (stringify!($name), $make)),+];

        /// The line `event` belongs to.
        #[cfg_attr(not(test), expect(dead_code, reason = "read by the test of the list"))]
        pub(super) fn $kind(event: &$event) -> &'static str {
            match event {
                $($(#[$cfg])* $event::$name { .. } => stringify!($name)),+
            }
        }
    };
}

fn text(what: &str) -> String {
    what.to_owned()
}

/// Every sample of a list inside an event.
fn all<T>(list: Samples<T>, asked: &Asked) -> Vec<T> {
    list.iter().flat_map(|(_, make)| make(asked)).collect()
}

fn message(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: text(id),
        item: Some(crate::model::ItemRef::Event(text(id))),
        sender: text(sender),
        sender_id: Some(format!("@{}:example.org", sender.to_lowercase())),
        own: sender == "Alice",
        time: text("12:00"),
        sent_at: Some(1_797_422_400_000),
        body: text(body),
        ..Message::default()
    }
}

/// The messages of the open room, or of the thread that is open in it.
pub(super) fn messages() -> Vec<Message> {
    let mut long = message(
        "$long:example.org",
        "Bob",
        "Lunch at one? https://example.org/page",
    );
    long.reactions = vec![Reaction {
        key: text("👍"),
        count: 2,
        own: true,
        failed: false,
    }];
    long.reply_to = Some((text("Alice"), text("Hello")));
    let mut root = message(ROOT, "Alice", "Hello, this starts a thread");
    root.thread = Some(crate::model::ThreadSummary {
        replies: 2,
        ..crate::model::ThreadSummary::default()
    });
    let mut picture = message(PICTURE, "Bob", "cat.png");
    picture.image = Some(image());
    let mut file = message("$file:example.org", "Bob", "notes.txt");
    file.file = Some(attachment("notes.txt", crate::model::MediaKind::File));
    let mut sound = message("$sound:example.org", "Bob", "voice.ogg");
    sound.file = Some(attachment("voice.ogg", crate::model::MediaKind::Audio));
    let mut film = message("$film:example.org", "Bob", "cat.mp4");
    film.file = Some(attachment("cat.mp4", crate::model::MediaKind::Video));
    let mut lost = message("$lost:example.org", "Bob", "");
    lost.kind = crate::model::MsgKind::Undecryptable;
    lost.encrypted = true;
    let own = message("$own:example.org", "Alice", "Yes, at one");
    vec![root, long, picture, file, sound, film, lost, own]
}

fn plain(key: &str) -> matrix_sdk::ruma::events::room::MediaSource {
    matrix_sdk::ruma::events::room::MediaSource::Plain(key.into())
}

fn image() -> crate::model::ImageInfo {
    crate::model::ImageInfo {
        key: text(MXC),
        source: crate::model::ImageSource::Matrix(Box::new(crate::model::MediaRef {
            full: plain(MXC),
            thumbnail: None,
        })),
        name: text("cat.png"),
        caption: None,
        dimensions: Some((4, 3)),
        size: Some(2_048),
        mime: Some(text("image/png")),
        sticker: false,
        blurhash: None,
        animated: None,
    }
}

fn attachment(name: &str, kind: crate::model::MediaKind) -> crate::model::Attachment {
    let key = format!("mxc://example.org/{name}");
    crate::model::Attachment {
        source: Box::new(plain(&key)),
        key,
        name: text(name),
        size: Some(2_048),
        kind,
        audio: None,
        mime: None,
        gif_loop: false,
    }
}

fn decoded() -> Decoded {
    Decoded {
        pixels: std::sync::Arc::new(image::DynamicImage::new_rgba8(4, 3)),
        original: (4, 3),
        moves: false,
    }
}

/// A PNG of one pixel.
pub(super) const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\
    \x3a\x7e\x9b\x55\0\0\0\x0aIDAT\x78\x9c\x63\x68\0\0\0\x82\0\x81\x77\xcd\x72\xb6\
    \0\0\0\0IEND\xae\x42\x60\x82";

/// A GIF of one pixel.
pub(super) const GIF: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\
    \x21\xf9\x04\0\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";

/// The room `id` in the list, as the server tells of it.
pub(super) fn room(id: &str, name: &str, category: RoomCategory) -> RoomSummary {
    RoomSummary {
        id: text(id),
        name: text(name),
        category,
        notifications: 2,
        preview: Some(text("Bob: Lunch at one?")),
        server_notifications: 2,
        mention: true,
        mentions: 1,
        unread: true,
        marked_unread: false,
        avatar: Some(text(MXC)),
        alias: Some(text("#room:example.org")),
        direct: category == RoomCategory::Person,
        muted: false,
        encrypted: true,
        call_participants: 1,
        lineage: crate::replaced::Lineage::default(),
    }
}

fn notice(room_id: String) -> Notice {
    Notice {
        room_id,
        room: text("Lunch"),
        sender: text("Bob"),
        body: text("Lunch at one?"),
        highlight: true,
        thread: None,
    }
}

fn target() -> ReauthTarget {
    ReauthTarget {
        homeserver: text("https://example.org"),
        user_id: text(ME),
        device_id: text("DEVICE"),
        kind: ReauthKind::Password,
        client_id: None,
    }
}

fn details() -> RoomDetails {
    RoomDetails {
        name: text("Lunch"),
        topic: text("Where we eat"),
        alias: Some(text("#room:example.org")),
        joined: 2,
        encrypted: Some(true),
        can_invite: true,
        can_rename: true,
        own_power_level: 100,
        members: vec![RoomMember {
            user_id: text(BOB),
            name: text("Bob"),
            ..RoomMember::default()
        }],
        ..RoomDetails::default()
    }
}

fn verification(stage: VerifyStage) -> MatrixEvent {
    MatrixEvent::Verification(VerifyUpdate {
        flow: 1,
        peer: text("phone"),
        own: true,
        one_device: true,
        this_device: false,
        peer_verified: false,
        stage,
    })
}

fn draft_scope(asked: &Asked) -> (String, Option<String>) {
    let thread = asked.app.threads.open_root().map(ToOwned::to_owned);
    (asked.room(), thread)
}

/// The draft that was handed over last, as it is answered: its room, its thread and its number.
fn last_draft(asked: &Asked) -> (String, Option<String>, u64) {
    let of_a_draft = |command: &MatrixCmd| match command {
        MatrixCmd::SaveDraft { room_id, save, .. } => Some((room_id.clone(), *save)),
        _ => None,
    };
    let last = asked
        .commands
        .iter()
        .rev()
        .find_map(|command| match command {
            MatrixCmd::InThread { root, command } => {
                of_a_draft(command).map(|(room, save)| (room, Some(root.clone()), save))
            }
            command => of_a_draft(command).map(|(room, save)| (room, None, save)),
        });
    last.unwrap_or_else(|| (asked.room(), None, 1))
}

samples! {
    /// What the worker says.
    EVENTS, kind_of, MatrixEvent:
    NeedLogin => |_| vec![MatrixEvent::NeedLogin {
        reason: Some(text("The session has ended")),
    }];
    Blocked => |_| vec![MatrixEvent::Blocked {
        hold: Hold::Keyring,
        reason: text("The keyring is locked"),
    }];
    LoginFailed => |_| vec![MatrixEvent::LoginFailed(text("Wrong password"))];
    LoginTooLateToStop => |_| vec![MatrixEvent::LoginTooLateToStop];
    SessionSaved => |_| vec![MatrixEvent::SessionSaved(false)];
    BrowserLoginUrl => |_| vec![MatrixEvent::BrowserLoginUrl(text(LINK))];
    LoginQr => |asked| {
        let request = asked.number(|command| match command {
            MatrixCmd::LoginQr { request, .. } => Some(*request),
            _ => None,
        });
        [
            QrLoginStep::Code(CodeData(vec![1; 32])),
            QrLoginStep::Scanned,
        ]
        .map(|step| MatrixEvent::LoginQr { request, step })
        .into()
    };
    BrowserLoginBack => |_| vec![MatrixEvent::BrowserLoginBack {
        homeserver: Some(text("example.org")),
        again: true,
    }];
    NewLogin => |_| vec![MatrixEvent::NewLogin];
    LoggedIn => |_| vec![MatrixEvent::LoggedIn { user_id: text(ME) }];
    EarlierStores => |_| vec![MatrixEvent::EarlierStores(2)];
    DraftsCameBack => |_| vec![MatrixEvent::DraftsCameBack { places: Some(vec![(text("!waited:example.org"), None)]), note: Some(1) }];
    DraftsKept => |_| vec![MatrixEvent::DraftsKept {
        user_id: text(ME),
        places: vec![(text("!waited:example.org"), None)],
        noted: true,
    }];
    Queued => |asked| {
        let request = asked.last(|command| match command {
            MatrixCmd::AskQueued { request, .. } => Some(*request),
            _ => None,
        });
        vec![MatrixEvent::Queued {
            request,
            queued: crate::matrix::Queued::Something(3),
            drafts: vec![(text(OTHER_ROOM), None)],
        }]
    };
    LoggedOut => |_| vec![MatrixEvent::LoggedOut];
    Sync => |_| vec![MatrixEvent::Sync(SyncStatus::Synced)];
    SyncTrouble => |_| vec![MatrixEvent::SyncTrouble(SyncTrouble {
        why: text("no answer"),
        at: text("12:00"),
        in_a_row: 3,
        reload: true,
        answered: true,
    })];
    CaughtUp => |_| vec![MatrixEvent::CaughtUp];
    // Of a room that is not listed yet: until it is, nothing is said of it.
    Waited => |_| vec![MatrixEvent::Waited(Waited {
        rooms: vec![(text("!waited:example.org"), 2)],
        ..Waited::default()
    })];
    NothingWaited => |_| vec![MatrixEvent::NothingWaited];
    Rooms => |_| vec![MatrixEvent::Rooms(vec![
        room(ROOM, "Lunch", RoomCategory::Room),
        room(OTHER_ROOM, "Other", RoomCategory::Favourite),
        room("!person:example.org", "Bob", RoomCategory::Person),
        room("!invite:example.org", "Invite", RoomCategory::Invite),
    ])];
    Recovery => |_| vec![MatrixEvent::Recovery(RecoveryStatus::NeedsKey)];
    RecoverResult => |_| vec![
        MatrixEvent::RecoverResult(Err(text("That key is not the right one"))),
        MatrixEvent::RecoverResult(Ok(crate::matrix::Recovered::All)),
    ];
    Timeline => |asked| vec![MatrixEvent::Timeline {
        room_id: asked.room(),
        generation: asked.generation(),
        messages: messages(),
        reached_start: false,
        detached: None,
    }];
    TimelineReset => |asked| vec![MatrixEvent::TimelineReset {
        room_id: asked.room(),
        generation: asked.generation(),
    }];
    Paginated => |asked| vec![MatrixEvent::Paginated {
        generation: asked.generation(),
        reached_start: true,
    }];
    PaginateFailed => |asked| [false, true]
        .map(|newer| MatrixEvent::PaginateFailed {
            generation: asked.generation(),
            newer,
        })
        .into();
    PaginatedForwards => |asked| vec![MatrixEvent::PaginatedForwards {
        generation: asked.generation(),
        reached_end: true,
    }];
    DetachedNew => |asked| vec![MatrixEvent::DetachedNew {
        generation: asked.generation(),
        count: 2,
    }];
    JumpFailed => |asked| vec![MatrixEvent::JumpFailed {
        generation: asked.generation(),
        reason: text("That message is gone"),
    }];
    Typing => |asked| vec![MatrixEvent::Typing {
        generation: asked.generation(),
        names: vec![text("Bob")],
    }];
    ActionFailed => |_| vec![MatrixEvent::ActionFailed(text("Could not do that"))];
    Error => |_| vec![MatrixEvent::Error(text("The server did not answer"))];
    Image => |asked| {
        let (key, full) = asked
            .last(|command| match command {
                MatrixCmd::FetchImage { key, full, .. } => Some((key.clone(), *full)),
                _ => None,
            })
            .unwrap_or_else(|| (text(MXC), false));
        vec![MatrixEvent::Image {
            key,
            full,
            result: Ok(decoded()),
        }]
    };
    ImageBytes => |_| vec![MatrixEvent::ImageBytes {
        key: text(MXC),
        full: false,
        bytes: PNG.to_vec(),
        mime: "image/png",
        original: (4, 3),
        target: (4, 3),
        moves: false,
        from_full: true,
    }];
    BrowserAnim => |asked| {
        let key = asked
            .last(|command| match command {
                MatrixCmd::FetchBrowserAnim { key, .. } => Some(key.clone()),
                _ => None,
            })
            .unwrap_or_else(|| text(MXC));
        vec![MatrixEvent::BrowserAnim {
            key,
            result: Ok(BrowserAnim {
                bytes: GIF.to_vec(),
                mime: "image/gif",
                moves: true,
            }),
        }]
    };
    Security => |_| vec![MatrixEvent::Security(Security {
        other_devices: true,
        signing_keys: true,
        devices: 2,
        recovery: RecoveryStatus::NeedsKey,
        ..Security::default()
    })];
    Verification => |_| vec![
        verification(VerifyStage::Requested),
        verification(VerifyStage::Compare {
            emoji: Vec::new(),
            decimals: (1_234, 5_678, 9_012),
        }),
    ];
    CrossSigningSetUp => |_| vec![MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: true },
    )];
    Spaces => |asked| vec![MatrixEvent::Spaces(vec![SpaceSummary {
        id: text("!space:example.org"),
        name: text("A space"),
        level: 0,
        rooms: vec![asked.room()],
        children: Vec::new(),
        can_edit: true,
    }])];
    Notice => |_| vec![MatrixEvent::Notice(notice(text(OTHER_ROOM)))];
    LateNotice => |_| vec![MatrixEvent::LateNotice(notice(text(OTHER_ROOM)))];
    SuppressedNotice => |_| vec![MatrixEvent::SuppressedNotice {
        room_id: text(OTHER_ROOM),
    }];
    NoticeClicked => |_| vec![MatrixEvent::NoticeClicked {
        room_id: text(OTHER_ROOM),
        event: Some((text(ROOT), None)),
    }];
    FileSaved => |asked| {
        let (key, open) = asked
            .last(|command| match command {
                MatrixCmd::SaveFile { file, open, .. } => Some((file.key.clone(), *open)),
                _ => None,
            })
            .unwrap_or_else(|| (text(MXC), false));
        vec![MatrixEvent::FileSaved {
            key,
            open,
            result: Ok(crate::files::Saved::Path("/downloads/notes.txt".into())),
        }]
    };
    AudioFetched => |asked| vec![MatrixEvent::AudioFetched {
        id: asked.number(|command| match command {
            MatrixCmd::FetchAudio { id, .. } => Some(*id),
            _ => None,
        }),
        result: Ok(crate::audio::Fetched::Bytes(vec![0; 16])),
    }];
    VideoFetched => |asked| vec![MatrixEvent::VideoFetched {
        id: asked.number(|command| match command {
            MatrixCmd::FetchVideo { id, .. } => Some(*id),
            _ => None,
        }),
        result: Ok(vec![0; 16].into()),
    }];
    SpeechFetched => |asked| vec![MatrixEvent::SpeechFetched {
        id: asked.number(|command| match command {
            MatrixCmd::FetchSpeech { id, .. } => Some(*id),
            _ => None,
        }),
        result: Err(text("Could not load it")),
    }];
    LinkPreview => |asked| {
        let url = asked
            .last(|command| match command {
                MatrixCmd::LinkPreview { url } => Some(url.clone()),
                _ => None,
            })
            .unwrap_or_else(|| text(LINK));
        vec![MatrixEvent::LinkPreview {
            url,
            result: Some(crate::previews::Raw {
                title: Some(text("A page")),
                site: Some(text("example.org")),
                description: Some(text("What it says")),
            }),
        }]
    };
    Avatar => |asked| vec![MatrixEvent::Avatar {
        url: avatar(asked),
        result: Ok(decoded()),
    }];
    AvatarBytes => |asked| vec![MatrixEvent::AvatarBytes {
        url: avatar(asked),
        bytes: PNG.to_vec(),
        mime: "image/png",
        original: (4, 3),
    }];
    EmotePicture => |asked| vec![MatrixEvent::EmotePicture {
        url: emote(asked),
        result: Ok(decoded()),
    }];
    Animation => |asked| {
        let (key, viewer, job) = asked
            .last(|command| match command {
                MatrixCmd::FetchAnimation {
                    key, viewer, job, ..
                } => Some((key.clone(), *viewer, *job)),
                _ => None,
            })
            .unwrap_or_else(|| {
                let job = crate::images::Job {
                    id: 1,
                    size: (4, 3),
                    graphics: crate::images::Graphics::halfblocks(),
                };
                (text(MXC), false, job)
            });
        vec![MatrixEvent::Animation {
            key,
            viewer,
            job,
            result: Err(crate::images::Refused::Still),
        }]
    };
    EmoteBytes => |asked| vec![MatrixEvent::EmoteBytes {
        url: emote(asked),
        bytes: PNG.to_vec(),
        mime: "image/png",
        original: (4, 3),
    }];
    UploadLimit => |_| vec![MatrixEvent::UploadLimit(50_000_000)];
    FilesNotSent => |asked| vec![MatrixEvent::FilesNotSent {
        send: files(asked),
        reason: text("The file is gone"),
    }];
    FileOfSend => |asked| vec![MatrixEvent::FileOfSend {
        send: files(asked),
        at: 0,
        result: Err(text("The file is gone")),
    }];
    FileTakenOut => |asked| vec![MatrixEvent::FileTakenOut { send: files(asked), at: 0, taken: true }];
    FilesSent => |asked| vec![MatrixEvent::FilesSent(files(asked))];
    FilesPartlySent => |asked| vec![MatrixEvent::FilesPartlySent {
        send: files(asked),
        from: 1,
        reason: text("The session has ended"),
    }];
    TextQueued => |asked| vec![MatrixEvent::TextQueued(sent(asked))];
    TextNotSent => |asked| vec![MatrixEvent::TextNotSent {
        send: sent(asked),
        reason: text("Could not send"),
    }];
    TextUnsure => |asked| vec![MatrixEvent::TextUnsure(sent(asked))];
    EditQueued => |asked| vec![MatrixEvent::EditQueued(edited(asked))];
    EditNoted => |asked| vec![MatrixEvent::EditNoted(crate::matrix::NotedEdit {
        send: edited(asked),
        room_id: draft_scope(asked).0,
        message: text("message"),
        change: text("change"),
    })];
    EditNotSent => |asked| vec![MatrixEvent::EditNotSent {
        send: edited(asked),
        reason: text("Could not edit"),
    }];
    EditUnsure => |asked| vec![MatrixEvent::EditUnsure(edited(asked))];
    NotDeleted => |asked| vec![MatrixEvent::NotDeleted(deleted(asked))];
    MessageWent => |_| vec![MatrixEvent::MessageWent {
        number: text("number"),
        event_id: text("$went:localhost"),
    }];
    MessagesFound => |_| vec![MatrixEvent::MessagesFound(vec![
        (text("number"), text("$went:localhost")),
    ])];
    FilesUnsure => |asked| vec![MatrixEvent::FilesUnsure { send: files(asked), from: 0 }];
    NotSent => |_| vec![MatrixEvent::NotSent(text("Could not vote"))];
    AloneUnsure => |_| vec![MatrixEvent::AloneUnsure("your vote")];
    SendsWait => |asked| vec![MatrixEvent::SendsWait {
        room_id: draft_scope(asked).0,
        waiting: Some(crate::matrix::Waiting {
            messages: vec![(None, 2)],
            first: None,
            step: crate::matrix::LaneStep::Reading(text("holiday.jpg")),
        }),
    }];
    QueueWaits => |asked| vec![MatrixEvent::QueueWaits {
        room_id: draft_scope(asked).0,
        held_up: Some(crate::matrix::HeldUp::NotSent(Some(crate::matrix::NotSent {
            thread: Some(text("$thread:localhost")),
            item: crate::model::ItemRef::Transaction(text("number")),
        }))),
    }];
    BigUpload => |asked| {
        let (upload, attempt) = asked
            .last(|command| match command {
                MatrixCmd::BigUpload(BigUploadCmd::Start {
                    upload, attempt, ..
                }) => Some((*upload, *attempt)),
                _ => None,
            })
            .unwrap_or((1, 1));
        [
            BigUploadState::Encrypting,
            BigUploadState::Uploading { sent: 1, total: 2 },
            BigUploadState::Failed(text("The server did not take it")),
        ]
        .map(|state| {
            MatrixEvent::BigUpload(BigUploadUpdate {
                upload,
                attempt,
                state,
            })
        })
        .into()
    };
    BigUploadsInterrupted => |_| vec![MatrixEvent::BigUploadsInterrupted {
        uploads: vec![Interrupted {
            room_id: text(ROOM),
            name: text("holiday.mp4"),
            size: 200_000_000,
            waiting: true,
            maybe_sent: false,
        }],
        more: 1,
    }];
    RoomMembers => |asked| vec![MatrixEvent::RoomMembers {
        room_id: asked.room(),
        members: vec![crate::complete::Member {
            user_id: text(BOB),
            display_name: text("Bob"),
        }],
        can_mention_room: true,
    }];
    Manage => |asked| all(MANAGE, asked)
        .into_iter()
        .map(MatrixEvent::Manage)
        .collect();
    NeedReauth => |_| vec![MatrixEvent::NeedReauth {
        target: target(),
        reason: text("Log in again"),
    }];
    SearchHistory => |_| vec![MatrixEvent::SearchHistory(HistoryRun::Running {
        back_to: text("1 December"),
    })];
    SearchResults => |asked| vec![MatrixEvent::SearchResults {
        generation: asked.number(|command| match command {
            MatrixCmd::SearchMessages { generation, .. } => Some(*generation),
            _ => None,
        }),
        hits: vec![SearchHit {
            room_id: text(ROOM),
            event_id: text(ROOT),
            thread_root: None,
            room_name: text("Lunch"),
            sender: text("Bob"),
            date: text("16 December"),
            snippet: text("Lunch at one?"),
        }],
        done: true,
        note: Some(text("Older messages are not searched yet")),
    }];
    Draft => |asked| {
        let (room_id, thread) = draft_scope(asked);
        vec![MatrixEvent::Draft {
            room_id,
            thread,
            text: text("Half a sentence"),
        }]
    };
    DraftNotSaved => |asked| {
        let (room_id, thread, save) = last_draft(asked);
        vec![MatrixEvent::DraftNotSaved { room_id, thread, save }]
    };
    DraftSaved => |asked| {
        let (room_id, thread, save) = last_draft(asked);
        vec![MatrixEvent::DraftSaved { room_id, thread, save }]
    };
    IgnoredUsers => |_| vec![MatrixEvent::IgnoredUsers(vec![text("@mallory:example.org")])];
    IgnoreResult => |_| vec![MatrixEvent::IgnoreResult {
        request: 1,
        user_id: text("@mallory:example.org"),
        ignored: true,
        result: Ok(()),
    }];
    ReportResult => |_| vec![MatrixEvent::ReportResult(Err(text("Could not report it")))];
    UserSearchResults => |asked| vec![MatrixEvent::UserSearchResults {
        generation: asked.number(|command| match command {
            MatrixCmd::SearchUsers { generation, .. } => Some(*generation),
            _ => None,
        }),
        results: vec![UserMatch {
            user_id: text(BOB),
            display_name: Some(text("Bob")),
            avatar: Some(text(MXC)),
        }],
        more: true,
    }];
    RoomPower => |asked| vec![MatrixEvent::RoomPower {
        room_id: asked.room(),
        power: RoomPower {
            own_level: 100,
            can_redact_other: true,
            can_pin: true,
            can_kick: true,
            ..RoomPower::default()
        },
    }];
    RoomBridges => |asked| vec![MatrixEvent::RoomBridges {
        room_id: asked.room(),
        networks: vec![text("Signal")],
    }];
    PinnedEvents => |asked| vec![MatrixEvent::PinnedEvents {
        room_id: asked.room(),
        ids: vec![text(ROOT)],
    }];
    PinnedList => |asked| vec![MatrixEvent::PinnedList {
        room_id: asked.room(),
        items: vec![PinnedMessage {
            event_id: text(ROOT),
            sender: text("Alice"),
            sender_id: Some(text(ME)),
            day: text("16 December"),
            date: None,
            time: text("12:00"),
            snippet: text("Hello"),
            redacted: false,
            undecryptable: false,
            ignored: false,
        }],
        error: None,
    }];
    ForwardResult => |_| vec![MatrixEvent::ForwardResult {
        to_room_id: text(OTHER_ROOM),
        to_room_name: text("Other"),
        result: Ok(()),
    }];
    TryEnded => |_| vec![MatrixEvent::TryEnded {
        attempt: Attempt {
            send: DirectSend::Forward {
                from_room_id: text(ROOM),
                event_id: text("$went:localhost"),
                to_room_id: text(OTHER_ROOM),
            },
            number: text("1"),
        },
        open: true,
    }];
    Devices => |asked| all(DEVICES, asked)
        .into_iter()
        .map(MatrixEvent::Devices)
        .collect();
    Keywords => |asked| all(KEYWORDS, asked)
        .into_iter()
        .map(MatrixEvent::Keywords)
        .collect();
    Push => |asked| all(PUSH, asked)
        .into_iter()
        .map(MatrixEvent::Push)
        .collect();
    Identity => |asked| all(IDENTITY, asked)
        .into_iter()
        .map(MatrixEvent::Identity)
        .collect();
    Saved => |asked| all(SAVED, asked)
        .into_iter()
        .map(MatrixEvent::Saved)
        .collect();
    DecryptionRetried => |asked| vec![MatrixEvent::DecryptionRetried {
        room_id: asked.room(),
        event_id: text("$lost:example.org"),
        result: Ok(Retried::StillLocked),
    }];
    OwnProfile => |_| vec![MatrixEvent::OwnProfile(OwnProfile {
        display_name: Some(text("Alice")),
        avatar: Some(text(MXC)),
        ..OwnProfile::default()
    })];
    OwnProfileResult => |_| vec![MatrixEvent::OwnProfileResult {
        what: OwnProfileAction::DisplayName,
        result: Err(text("The server did not take it")),
    }];
    Source => |asked| vec![MatrixEvent::Source {
        request: asked.number(|command| match command {
            MatrixCmd::FetchSource { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(Box::new(EventSource {
            kind: SourceKind::Decrypted,
            json: text("{}"),
            edit_json: None,
            edited_at: None,
            cut: false,
            reactions: vec![ReactionSenders {
                key: text("👍"),
                senders: vec![text("Bob")],
                more: 0,
            }],
        })),
    }];
    EditHistory => |asked| vec![MatrixEvent::EditHistory {
        request: asked.number(|command| match command {
            MatrixCmd::FetchEditHistory { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(EditHistory {
            versions: vec![EditVersion {
                body: text("Lunch at two?"),
                timestamp: Some(1_797_422_400_000),
                original: true,
                undecryptable: false,
                shield: None,
            }],
            stopped: None,
        }),
    }];
    UserProfile => |asked| {
        let (request, user_id) = asked
            .last(|command| match command {
                MatrixCmd::FetchUserProfile {
                    request, user_id, ..
                } => Some((*request, user_id.clone())),
                _ => None,
            })
            .unwrap_or_else(|| (1, text(BOB)));
        vec![MatrixEvent::UserProfile {
            request,
            result: Ok(Box::new(UserProfile {
                user_id,
                display_name: Some(text("Bob")),
                avatar: Some(text(MXC)),
                shared_rooms: vec![UserSharedRoom {
                    room_id: text(ROOM),
                    name: text("Lunch"),
                    direct: false,
                    invited: false,
                }],
                ..UserProfile::default()
            })),
        }]
    };
    DirectoryResults => |asked| vec![MatrixEvent::DirectoryResults(DirectoryPage {
        generation: directory(asked),
        append: false,
        rooms: vec![PublicRoom {
            room_id: text("!public:example.org"),
            name: Some(text("Public")),
            alias: Some(text("#public:example.org")),
            topic: None,
            avatar: Some(text(MXC)),
            joined_members: 12,
            world_readable: true,
            knock: false,
            joined: false,
        }],
        has_more: true,
    })];
    DirectoryError => |asked| vec![MatrixEvent::DirectoryError {
        generation: directory(asked),
        message: text("The server did not answer"),
    }];
    EmotePacks => |asked| vec![MatrixEvent::EmotePacks {
        room_id: Some(asked.room()),
        catalog: EmoteCatalog {
            packs: vec![EmotePack {
                id: text("pack"),
                name: text("Cats"),
                room_id: Some(asked.room()),
                state_key: Some(text("cats")),
                is_enabled_globally: true,
                emojis: vec![CustomEmoji {
                    shortcode: text("cat"),
                    url: text(MXC),
                    body: None,
                    pack_name: text("Cats"),
                }],
                stickers: vec![StickerItem {
                    shortcode: text("cat"),
                    name: text("cat"),
                    url: text(MXC),
                    pack_name: text("Cats"),
                    dimensions: Some((4, 3)),
                    size: None,
                    mime: None,
                }],
            }],
        },
    }];
    ImagePackGlobalResult => |asked| vec![MatrixEvent::ImagePackGlobalResult {
        room_id: asked.room(),
        state_key: text("cats"),
        enabled: true,
        result: Ok(()),
    }];
    Threads => |asked| {
        let (room_id, generation) = threads(asked);
        vec![MatrixEvent::Threads(ThreadPage {
            room_id,
            generation,
            threads: vec![ThreadInfo {
                root: text(ROOT),
                sender: text("Alice"),
                text: text("Hello, this starts a thread"),
                replies: 2,
                latest_sender: Some(text("Bob")),
                latest_when: Some(text("12:00")),
                unread: true,
                mine: true,
            }],
            next: Some(text("next")),
        })]
    };
    ThreadsFailed => |asked| {
        let (room_id, generation) = threads(asked);
        vec![MatrixEvent::ThreadsFailed {
            room_id,
            generation,
            why: text("the server could not be reached"),
        }]
    };
    #[cfg(not(target_family = "wasm"))]
    Agent => |asked| all(AGENT, asked)
        .into_iter()
        .map(MatrixEvent::Agent)
        .collect();
    Collect => |asked| all(COLLECT, asked)
        .into_iter()
        .map(MatrixEvent::Collect)
        .collect();
    DoctorStoreSizes => |asked| vec![MatrixEvent::DoctorStoreSizes {
        generation: asked.app.doctor_generation,
        sizes: Some(crate::doctor::StoreSizes {
            state: Some(1_000),
            ..crate::doctor::StoreSizes::default()
        }),
    }];
    DoctorMediaMetrics => |asked| vec![MatrixEvent::DoctorMediaMetrics {
        generation: asked.app.doctor_generation,
        metrics: Some(crate::doctor::MediaCacheMetrics {
            total_count: 3,
            ..crate::doctor::MediaCacheMetrics::default()
        }),
    }];
    CallRinging => |_| vec![MatrixEvent::CallRinging(RingingCall {
        room_id: text(OTHER_ROOM),
        room_name: text("Other"),
        caller: text("Bob"),
        event_id: text("$call:example.org"),
    })];
    CallStoppedRinging => |_| vec![MatrixEvent::CallStoppedRinging {
        room_id: text(OTHER_ROOM),
        event_id: text("$call:example.org"),
    }];
    CallDeclineResult => |_| vec![MatrixEvent::CallDeclineResult {
        room_id: text(OTHER_ROOM),
        event_id: text("$call:example.org"),
        result: Err(text("Could not decline it")),
    }];
    CallLink => |asked| vec![MatrixEvent::CallLink {
        room_id: asked.room(),
        result: Ok(text("https://matrix.to/#/!room:example.org")),
    }];
    DateEvent => |asked| {
        let (request, room_id) = asked
            .last(|command| match command {
                MatrixCmd::EventByTimestamp {
                    request, room_id, ..
                } => Some((*request, room_id.clone())),
                _ => None,
            })
            .unwrap_or_else(|| (1, asked.room()));
        vec![MatrixEvent::DateEvent {
            request,
            room_id,
            result: Ok(text(ROOT)),
        }]
    };
    WorkerCrashed => |_| vec![MatrixEvent::WorkerCrashed];
    WorkerCrashing => |_| vec![MatrixEvent::WorkerCrashing];
    WorkerNeedsRestart => |_| vec![MatrixEvent::WorkerNeedsRestart];
    SessionRestarting => |_| vec![MatrixEvent::SessionRestarting];
}

/// The picture of a person or room the app asked for last.
fn avatar(asked: &Asked) -> String {
    asked
        .last(|command| match command {
            MatrixCmd::FetchAvatar { url } => Some(url.clone()),
            _ => None,
        })
        .unwrap_or_else(|| text(MXC))
}

fn emote(asked: &Asked) -> String {
    asked
        .last(|command| match command {
            MatrixCmd::FetchEmotePicture { url } => Some(url.clone()),
            _ => None,
        })
        .unwrap_or_else(|| text(MXC))
}

/// The last files that were sent.
fn files(asked: &Asked) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::SendFiles { send, .. } => Some(*send),
        _ => None,
    })
}

/// The last message that was sent.
fn sent(asked: &Asked) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Send { send, .. } => Some(*send),
        _ => None,
    })
}

/// The last change of a message that was sent.
fn edited(asked: &Asked) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Edit { send, .. } => Some(*send),
        _ => None,
    })
}

/// The last message that was to be deleted.
fn deleted(asked: &Asked) -> crate::model::ItemRef {
    let last = asked.last(|command| match command {
        MatrixCmd::Redact { item, .. } => Some(item.clone()),
        _ => None,
    });
    last.unwrap_or_else(|| crate::model::ItemRef::Event(text("$event")))
}

fn directory(asked: &Asked) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::SearchDirectory { generation, .. }
        | MatrixCmd::DirectoryNextPage { generation } => Some(*generation),
        _ => None,
    })
}

fn threads(asked: &Asked) -> (String, u64) {
    asked
        .last(|command| match command {
            MatrixCmd::ListThreads {
                room_id,
                generation,
                ..
            } => Some((room_id.clone(), *generation)),
            _ => None,
        })
        .unwrap_or_else(|| (asked.room(), 1))
}

/// The number in the last command about rooms that `of` knows.
fn manage(asked: &Asked, of: impl Fn(&ManageCmd) -> Option<u64>) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Manage(command) => of(command),
        _ => None,
    })
}

samples! {
    /// About rooms, their members and new chats.
    MANAGE, kind_of_manage, ManageEvent:
    Opened => |asked| vec![ManageEvent::Opened {
        request: manage(asked, |command| match command {
            ManageCmd::Join { request, .. }
            | ManageCmd::DirectChat { request, .. }
            | ManageCmd::Create { request, .. }
            | ManageCmd::FollowTombstone { request, .. }
            | ManageCmd::Upgrade { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(text("!opened:example.org")),
    }];
    NoDirectChat => |asked| vec![ManageEvent::NoDirectChat {
        request: manage(asked, |command| match command {
            ManageCmd::DirectChat { request, .. } => Some(*request),
            _ => None,
        }),
        user_id: text(BOB),
    }];
    Left => |_| vec![ManageEvent::Left {
        room_id: text(OTHER_ROOM),
        way: WayOut::Leave,
        result: Err(text("The server did not answer")),
    }];
    Done => |asked| vec![ManageEvent::Done {
        room_id: asked.room(),
        change: Change::Topic,
        result: Ok(()),
    }];
    StepDone => |asked| {
        let (request, change) = asked
            .last(|command| match command {
                MatrixCmd::Manage(command) => match command {
                    ManageCmd::Kick { request, .. } => Some((*request, Change::Kick)),
                    ManageCmd::Ban { request, .. } => Some((*request, Change::Ban)),
                    ManageCmd::Unban { request, .. } => Some((*request, Change::Unban)),
                    ManageCmd::DeclineKnock { request, .. } => {
                        Some((*request, Change::DeclineKnock))
                    }
                    ManageCmd::BanKnock { request, .. } => Some((*request, Change::BanKnock)),
                    ManageCmd::SetRole { request, .. } => Some((*request, Change::SetRole)),
                    _ => None,
                },
                _ => None,
            })
            .unwrap_or((1, Change::Kick));
        vec![ManageEvent::StepDone {
            request,
            room_id: asked.room(),
            change,
            result: Ok(()),
        }]
    };
    PastMessages => |asked| vec![ManageEvent::PastMessages {
        request: manage(asked, |command| match command {
            ManageCmd::PastMessages { request, .. } => Some(*request),
            _ => None,
        }),
        past: PastMessages::Shareable,
    }];
    PersonChecked => |asked| vec![ManageEvent::PersonChecked {
        request: manage(asked, |command| match command {
            ManageCmd::CheckPerson { request, .. } => Some(*request),
            _ => None,
        }),
        doubt: None,
    }];
    Invited => |asked| vec![ManageEvent::Invited {
        request: manage(asked, |command| match command {
            ManageCmd::Invite { request, .. } | ManageCmd::AcceptKnock { request, .. } => {
                Some(*request)
            }
            _ => None,
        }),
        room_id: asked.room(),
        user_id: text(BOB),
        change: Change::Invite,
        result: Err(InviteFailed {
            text: text("Not allowed"),
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }),
    }];
    Info => |asked| vec![ManageEvent::Info {
        room_id: asked.room(),
        result: Ok(Box::new(details())),
    }];
    Gone => |_| vec![ManageEvent::Gone {
        room_id: text(OTHER_ROOM),
    }];
    Access => |asked| vec![ManageEvent::Access {
        request: manage(asked, |command| match command {
            ManageCmd::Access { request, .. } => Some(*request),
            _ => None,
        }),
        room_id: asked.room(),
        listed: Ok(true),
        guests: Ok(RoomGuestAccess::default()),
    }];
    Preview => |asked| vec![ManageEvent::Preview {
        request: manage(asked, |command| match command {
            ManageCmd::Preview { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(Box::new(RoomPreview {
            room_id: text("!public:example.org"),
            canonical_alias: Some(text("#public:example.org")),
            name: Some(text("Public")),
            topic: None,
            avatar: Some(text(MXC)),
            joined_members: 12,
            join_rule: PreviewJoinRule::Public,
            encrypted: Some(false),
            world_readable: true,
            membership: PreviewMembership::default(),
            via: vec![text("example.org")],
            space: false,
        })),
    }];
    Knocked => |asked| vec![ManageEvent::Knocked {
        request: manage(asked, |command| match command {
            ManageCmd::Knock { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(text("!public:example.org")),
    }];
    SpaceCreated => |asked| vec![ManageEvent::SpaceCreated {
        request: manage(asked, |command| match command {
            ManageCmd::CreateSpace { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(text("!space:example.org")),
    }];
    SpaceEdited => |asked| vec![ManageEvent::SpaceEdited {
        request: manage(asked, |command| match command {
            ManageCmd::EditSpace { request, .. } => Some(*request),
            _ => None,
        }),
        space_id: text("!space:example.org"),
        child_id: asked.room(),
        edit: SpaceEdit::Add,
        result: Ok(()),
    }];
}

/// The number in the last command about sessions and keys that `of` knows.
fn devices(asked: &Asked, of: impl Fn(&DevicesCmd) -> Option<u64>) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Devices(command) => of(command),
        _ => None,
    })
}

fn devices_watch(asked: &Asked) -> u64 {
    devices(asked, |command| match command {
        DevicesCmd::Watch(watch) => *watch,
        _ => None,
    })
}

samples! {
    /// For `serve` and the commands beside the app, which ask all of it with numbers of their own.
    AGENT, kind_of_agent, AgentEvent:
    Sent => |_| vec![AgentEvent::Sent {
        request: 1,
        result: Ok(text("$sent:example.org")),
    }];
    Read => |_| vec![AgentEvent::Read {
        request: 1,
        result: Err(text("The room was left")),
    }];
    Watched => |asked| vec![AgentEvent::Watched {
        room_id: asked.room(),
        messages: Vec::new(),
    }];
    WatchEnded => |asked| vec![AgentEvent::WatchEnded {
        room_id: asked.room(),
        reason: text("The room was left"),
    }];
    Reacted => |_| vec![AgentEvent::Reacted {
        request: 1,
        result: Ok(true),
    }];
    Found => |_| vec![AgentEvent::Found {
        request: 1,
        result: Err(text("The room was left")),
    }];
    Fetched => |_| vec![AgentEvent::Fetched {
        request: 1,
        result: Ok(PNG.to_vec()),
    }];
}

samples! {
    /// About sessions, keys and the recovery key.
    DEVICES, kind_of_devices, DevicesEvent:
    List => |asked| vec![DevicesEvent::List {
        watch: devices_watch(asked),
        list: Ok(SessionList {
            sessions: vec![Session {
                device_id: text("DEVICE"),
                name: Some(text("matrix-rat")),
                last_seen: Some(1_797_422_400_000),
                last_ip: Some(text("192.0.2.1")),
                current: true,
                trust: SessionTrust::Verified,
            }],
            vouched: true,
        }),
    }];
    Backup => |asked| vec![DevicesEvent::Backup {
        watch: devices_watch(asked),
        server: ServerBackup::Present {
            keys: 12,
            version: text("1"),
        },
        upload: BackupUpload::Uploading { done: 1, total: 2 },
    }];
    Catching => |asked| vec![DevicesEvent::Catching {
        watch: devices_watch(asked),
        state: Catching::On {
            stored: true,
            key: true,
            current: true,
            unfinished: false,
        },
    }];
    Catch => |asked| vec![DevicesEvent::Catch {
        request: devices(asked, |command| match command {
            DevicesCmd::Catch { request, .. } => Some(*request),
            _ => None,
        }),
        outcome: CatchOutcome::On,
    }];
    CatchesAfterLogout => |asked| vec![DevicesEvent::CatchesAfterLogout {
        request: devices(asked, |command| match command {
            DevicesCmd::CatchesAfterLogout { request } => Some(*request),
            _ => None,
        }),
        caught: true,
    }];
    Fetching => |_| vec![DevicesEvent::Fetching(Fetching::Running {
        events: 4,
        keys: 2,
    })];
    Renamed => |asked| vec![DevicesEvent::Renamed {
        request: devices(asked, |command| match command {
            DevicesCmd::Rename { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(()),
    }];
    SignedOut => |asked| vec![DevicesEvent::SignedOut {
        request: devices(asked, |command| match command {
            DevicesCmd::SignOut { request, .. } => Some(*request),
            _ => None,
        }),
        outcome: crate::matrix::SignOutOutcome::NeedsPassword,
    }];
    Exported => |asked| vec![DevicesEvent::Exported {
        request: devices(asked, |command| match command {
            DevicesCmd::ExportKeys { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok((3, "/downloads/keys.txt".into())),
    }];
    Imported => |asked| vec![DevicesEvent::Imported {
        request: devices(asked, |command| match command {
            DevicesCmd::ImportKeys { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok((2, 3)),
    }];
    Recovery => |asked| vec![DevicesEvent::Recovery {
        request: devices(asked, |command| match command {
            DevicesCmd::SetUpRecovery { request, .. }
            | DevicesCmd::ResetRecoveryKey { request, .. } => Some(*request),
            _ => None,
        }),
        outcome: RecoveryOutcome::Done {
            key: RecoveryKey::new(text("EsTx Test Key1 2345 6789")),
            old_key_left: false,
        },
    }];
    RecoveryKeySaved => |asked| vec![DevicesEvent::RecoveryKeySaved {
        request: devices(asked, |command| match command {
            DevicesCmd::SaveRecoveryKey { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok("/downloads/key.txt".into()),
    }];
    GrantSupport => |asked| vec![DevicesEvent::GrantSupport {
        request: devices(asked, |command| match command {
            DevicesCmd::GrantSupport { request } => Some(*request),
            _ => None,
        }),
        support: GrantSupport::Offered,
    }];
    Grant => |asked| vec![DevicesEvent::Grant {
        request: devices(asked, |command| match command {
            DevicesCmd::Grant { request } => Some(*request),
            _ => None,
        }),
        step: GrantStep::Code(CodeData(vec![1; 32])),
    }];
    RecoveryHint => |_| vec![DevicesEvent::RecoveryHint];
    KeyUnconfirmed => |_| vec![DevicesEvent::KeyUnconfirmed];
}

samples! {
    /// About the words that notify.
    KEYWORDS, kind_of_keywords, KeywordsEvent:
    List => |asked| vec![KeywordsEvent::List {
        watch: keywords_watch(asked),
        keywords: vec![text("lunch")],
        total: 1,
    }];
    Done => |asked| vec![KeywordsEvent::Done {
        request: asked.number(|command| match command {
            MatrixCmd::Keywords(
                KeywordsCmd::Add { request, .. } | KeywordsCmd::Remove { request, .. },
            ) => Some(*request),
            _ => None,
        }),
        result: Err(text("The server did not take it")),
    }];
    WatchEnded => |asked| vec![KeywordsEvent::WatchEnded {
        watch: keywords_watch(asked),
        reason: text("The list cannot be read"),
    }];
}

fn keywords_watch(asked: &Asked) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Keywords(KeywordsCmd::Watch(watch)) => *watch,
        _ => None,
    })
}

samples! {
    /// About notifications while the page is closed.
    PUSH, kind_of_push, PushEvent:
    Offer => |asked| vec![PushEvent::Offer {
        request: asked.number(|command| match command {
            MatrixCmd::Push(PushCmd::Discover { request }) => Some(*request),
            _ => None,
        }),
        offer: crate::push::Offer::Unreachable,
    }];
    Registered => |asked| vec![PushEvent::Registered {
        request: asked.number(|command| match command {
            MatrixCmd::Push(PushCmd::Register { request, .. }) => Some(*request),
            _ => None,
        }),
        result: Err(text("The server did not take it")),
    }];
    Unregistered => |asked| vec![PushEvent::Unregistered {
        request: asked.number(|command| match command {
            MatrixCmd::Push(PushCmd::Unregister { request, .. }) => Some(*request),
            _ => None,
        }),
        result: Err(text("The server did not take it")),
    }];
}

samples! {
    /// About people whose keys have changed.
    IDENTITY, kind_of_identity, IdentityEvent:
    Changed => |asked| vec![IdentityEvent::Changed {
        watch: identity_watch(asked),
        people: vec![crate::identity::ChangedPerson {
            user_id: text(BOB),
            name: text("Bob"),
            warning: crate::identity::Warning::Changed,
            key: Some(crate::identity::IdentityKey([7; 32])),
            number: 0,
        }],
        total: 1,
    }];
    Resolved => |asked| vec![IdentityEvent::Resolved {
        request: asked.number(|command| match command {
            MatrixCmd::Identity(IdentityCmd::Resolve { request, .. }) => Some(*request),
            _ => None,
        }),
        result: Err(text("The server did not answer")),
    }];
    WatchEnded => |asked| vec![IdentityEvent::WatchEnded {
        watch: identity_watch(asked),
        reason: text("The room was left"),
    }];
}

fn identity_watch(asked: &Asked) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Identity(IdentityCmd::Watch(watch)) => watch.as_ref().map(|watch| watch.id),
        _ => None,
    })
}

samples! {
    /// About the messages that were saved.
    SAVED, kind_of_saved, SavedEvent:
    Details => |asked| {
        let (request, items) = asked
            .last(|command| match command {
                MatrixCmd::Saved(SavedCmd::Fetch { request, items }) => {
                    Some((*request, items.clone()))
                }
                _ => None,
            })
            .unwrap_or_else(|| (1, vec![(text(ROOM), text(ROOT))]));
        vec![SavedEvent::Details {
            request,
            items: items
                .into_iter()
                .map(|(room_id, event_id)| crate::saved::SavedDetails {
                    room_id,
                    event_id,
                    sender: text("Alice"),
                    sender_id: Some(text(ME)),
                    snippet: text("Hello"),
                    text: crate::saved::SavedText::Text,
                })
                .collect(),
        }]
    };
}

/// The number in the last command that collects messages and that `of` knows.
fn collect(asked: &Asked, of: impl Fn(&CollectCmd) -> Option<u64>) -> u64 {
    asked.number(|command| match command {
        MatrixCmd::Collect(command) => of(command),
        _ => None,
    })
}

fn gallery(asked: &Asked) -> u64 {
    collect(asked, |command| match command {
        CollectCmd::Gallery { request, .. } => Some(*request),
        _ => None,
    })
}

samples! {
    /// About a room's messages, collected for a summary, an archive or the gallery.
    COLLECT, kind_of_collect, CollectEvent:
    Progress => |asked| vec![CollectEvent::Progress {
        request: collect(asked, |command| match command {
            CollectCmd::Unread { request, .. }
            | CollectCmd::Last { request, .. }
            | CollectCmd::Archive { request, .. } => Some(*request),
            _ => None,
        }),
        loaded: 40,
    }];
    Unread => |asked| vec![CollectEvent::Unread {
        request: collect(asked, |command| match command {
            CollectCmd::Unread { request, .. } | CollectCmd::Last { request, .. } => {
                Some(*request)
            }
            _ => None,
        }),
        result: Ok(UnreadText {
            text: text("Bob: Lunch at one?"),
            messages: 1,
            cut: false,
            known: true,
            stopped: None,
        }),
    }];
    Archived => |asked| vec![CollectEvent::Archived {
        request: collect(asked, |command| match command {
            CollectCmd::Archive { request, .. } => Some(*request),
            _ => None,
        }),
        result: Ok(Archived {
            saved: crate::files::Saved::Path("/downloads/lunch.md".into()),
            messages: 12,
            cut: None,
        }),
    }];
    Gallery => |asked| vec![CollectEvent::Gallery {
        request: gallery(asked),
        found: vec![crate::gallery::Item {
            id: text(PICTURE),
            kind: crate::gallery::Kind::Picture,
            name: text("cat.png"),
            size: Some(2_048),
            sender: text("Bob"),
            sent_at: Some(1_797_422_400_000),
            time: text("12:00"),
            date: None,
            day: text("16 December"),
            image: Some(image()),
            file: None,
        }],
        gone: Vec::new(),
        looked: 50,
    }];
    GalleryDone => |asked| vec![CollectEvent::GalleryDone {
        request: gallery(asked),
        end: GalleryEnd {
            cut: None,
            from: Some(text("older")),
        },
        memory: None,
    }];
}

/// As [`kind_of`], and of news that carries other news also which: `Manage(Left)`. A test that
/// asks about every kind of news asks by this.
#[cfg(test)]
pub(super) fn whole_kind_of(event: &MatrixEvent) -> String {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "a test below asks for whatever carries other news"
    )]
    let inside = match event {
        MatrixEvent::Manage(event) => kind_of_manage(event),
        MatrixEvent::Agent(event) => kind_of_agent(event),
        MatrixEvent::Devices(event) => kind_of_devices(event),
        MatrixEvent::Keywords(event) => kind_of_keywords(event),
        MatrixEvent::Push(event) => kind_of_push(event),
        MatrixEvent::Identity(event) => kind_of_identity(event),
        MatrixEvent::Saved(event) => kind_of_saved(event),
        MatrixEvent::Collect(event) => kind_of_collect(event),
        // The form for a login is told of its own accord. This one answers a question of the
        // session.
        MatrixEvent::Queued {
            request: Some(_), ..
        } => "asked",
        _ => return kind_of(event).to_owned(),
    };
    format!("{}({inside})", kind_of(event))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_that_carries_other_news_is_told_apart_by_what_it_carries() {
        let app = App::demo();
        let asked = Asked {
            app: &app,
            commands: &[],
        };
        let mut carry = 0;
        for line in include_str!("../matrix/protocol/events.rs").lines() {
            let carries = line.trim().strip_suffix("Event),");
            let Some((kind, _)) = carries.and_then(|line| line.split_once('(')) else {
                continue;
            };
            carry += 1;
            let (_, make) = EVENTS.iter().find(|(name, _)| *name == kind).unwrap();
            let apart = |event: &MatrixEvent| whole_kind_of(event) != kind;
            assert!(
                make(&asked).iter().all(apart),
                "`{kind}` carries news of several kinds: give it an arm in `whole_kind_of` in \
                 engine/src/app/samples.rs, or the tests are content with one of them"
            );
        }
        assert!(carry >= 8, "{carry}");
    }

    #[test]
    fn every_sample_stands_in_the_line_of_its_kind() {
        fn check<T>(list: Samples<T>, kind: fn(&T) -> &'static str, asked: &Asked) {
            for (name, make) in list {
                let made = make(asked);
                assert!(!made.is_empty(), "{name} has a sample");
                for event in &made {
                    assert_eq!(kind(event), *name);
                }
            }
        }
        let app = App::demo();
        let asked = Asked {
            app: &app,
            commands: &[MatrixCmd::Devices(DevicesCmd::Catch {
                request: 3,
                command: crate::matrix::CatchCmd::Again,
            })],
        };
        check(EVENTS, kind_of, &asked);
        check(MANAGE, kind_of_manage, &asked);
        check(AGENT, kind_of_agent, &asked);
        check(DEVICES, kind_of_devices, &asked);
        check(KEYWORDS, kind_of_keywords, &asked);
        check(PUSH, kind_of_push, &asked);
        check(IDENTITY, kind_of_identity, &asked);
        check(SAVED, kind_of_saved, &asked);
        check(COLLECT, kind_of_collect, &asked);
        // An answer has the number that was asked with.
        let answers = all(DEVICES, &asked);
        assert!(
            answers
                .iter()
                .any(|event| matches!(event, DevicesEvent::Catch { request: 3, .. }))
        );
    }
}
