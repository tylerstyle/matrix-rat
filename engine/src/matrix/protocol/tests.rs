use std::time::Duration;

use super::{DateJumpError, MatrixCmd, MatrixEvent, RoomCategory, RoomSummary, SyncStatus};
use crate::matrix::access::RoomGuestAccess;
#[cfg(not(target_family = "wasm"))]
use crate::matrix::agent::{AgentCmd, AgentEvent, FileToSend, Found, HeldFile};
use crate::matrix::auth::Hold;
use crate::matrix::big_upload::{
    BigUploadCmd, BigUploadState, BigUploadUpdate, Interrupted, WaitingFile,
};
use crate::matrix::collect::{
    Archived, CollectCmd, CollectEvent, GalleryEnd, UnreadText, WalkMemory,
};
use crate::matrix::dehydrated::{CatchCmd, CatchOutcome};
use crate::matrix::devices::{DevicesCmd, DevicesEvent};
use crate::matrix::direct::{Attempt, DirectSend};
use crate::matrix::drafts::last::LastDraft;
use crate::matrix::emotes::EmoteCatalog;
#[cfg(any(test, feature = "fuzzing"))]
use crate::matrix::grant::CodeData;
use crate::matrix::grant::{GrantEnd, GrantStep, GrantSupport};
use crate::matrix::held_up::{HeldUp, NotSent};
use crate::matrix::identity::{IdentityCmd, IdentityEvent, Watch as IdentityWatch};
use crate::matrix::lanes::{Step as LaneStep, Waiting};
use crate::matrix::manage::{Change, ManageCmd, ManageEvent, RoomJoinRule};
use crate::matrix::media::Checked;
use crate::matrix::notify::Notice;
use crate::matrix::push::{PushCmd, PushEvent};
use crate::matrix::qr_login::{Left, QrLoginEnd, QrLoginStep};
use crate::matrix::recovery::{RecoveryKey, RecoveryOutcome};
use crate::matrix::rooms::noted::NotedEdit;
use crate::matrix::saved::{SavedCmd, SavedEvent};
use crate::matrix::upload::VoiceMeta;
use crate::matrix::verify::SetUpOutcome;
use crate::matrix::waited::{Queued, Waited};
use crate::picture_metadata::Metadata;

fn noted() -> NotedEdit {
    NotedEdit {
        send: 3,
        room_id: "!room:example.org".into(),
        message: "a number".into(),
        change: "another number".into(),
    }
}

#[test]
fn event_by_timestamp_and_date_event_redact_debug() {
    let cmd = MatrixCmd::EventByTimestamp {
        request: 42,
        room_id: "!secret-room:example.org".into(),
        ts_ms: 1_735_689_600_000,
    };
    let cmd_dbg = format!("{cmd:?}");
    assert_eq!(cmd_dbg, "EventByTimestamp(request 42)");
    assert!(!cmd_dbg.contains("secret-room"), "{cmd_dbg}");
    assert!(!cmd_dbg.contains("1735689600000"), "{cmd_dbg}");
    let cmd_desc = cmd.describe();
    assert!(cmd_desc.contains("!secret-room:example.org"), "{cmd_desc}");
    assert!(!cmd_desc.contains("1735689600000"), "{cmd_desc}");

    let ok_ev = MatrixEvent::DateEvent {
        request: 42,
        room_id: "!secret-room:example.org".into(),
        result: Ok("$secret-event:example.org".into()),
    };
    let ok_dbg = format!("{ok_ev:?}");
    assert_eq!(ok_dbg, "DateEvent(request 42, ok: true)");
    assert!(!ok_dbg.contains("secret-room"), "{ok_dbg}");
    assert!(!ok_dbg.contains("secret-event"), "{ok_dbg}");
    let ok_desc = ok_ev.describe();
    assert!(ok_desc.contains("!secret-room:example.org"), "{ok_desc}");
    assert!(!ok_desc.contains("secret-event"), "{ok_desc}");

    let err_ev = MatrixEvent::DateEvent {
        request: 43,
        room_id: "!secret-room:example.org".into(),
        result: Err(DateJumpError::NotFound),
    };
    assert_eq!(format!("{err_ev:?}"), "DateEvent(request 43, ok: false)");
}

#[test]
fn commands_and_events_print_no_ids_and_no_error_text() {
    let command = MatrixCmd::InThread {
        root: "$root:example.org".into(),
        command: Box::new(MatrixCmd::Typing {
            room_id: "!room:example.org".into(),
            typing: true,
        }),
    };
    assert_eq!(format!("{command:?}"), "InThread(Typing(true))");
    assert_eq!(
        command.describe(),
        "InThread($root:example.org, Typing(!room:example.org, true))"
    );
    // A message on its way, and its answers: the number only, never its text, the
    // room or what the server said.
    let command = MatrixCmd::Send {
        send: 3,
        room_id: "!room:example.org".into(),
        message: crate::format::Outgoing::Text {
            plain: "secret words".into(),
            html: None,
            mentions: None,
        },
        reply_to: Some("$event:example.org".into()),
    };
    assert_eq!(format!("{command:?}"), "Send");
    let event = MatrixEvent::TextQueued(3);
    assert_eq!(format!("{event:?}"), "TextQueued(send 3)");
    let event = MatrixEvent::TextNotSent {
        send: 3,
        reason: "Could not send: refused by example.org".into(),
    };
    assert_eq!(format!("{event:?}"), "TextNotSent(send 3)");
    assert_eq!(
        event.describe(),
        "TextNotSent(send 3, Could not send: refused by example.org)"
    );
    let command = MatrixCmd::WatchEdits(vec![noted(), noted()]);
    assert_eq!(format!("{command:?}"), "WatchEdits(2)");
    assert_eq!(format!("{:?}", noted()), "NotedEdit { send: 3, .. }");
    let command = MatrixCmd::Edit {
        send: 4,
        room_id: "!room:example.org".into(),
        item: crate::model::ItemRef::Event("$event:example.org".into()),
        message: crate::format::parse("secret words"),
    };
    assert_eq!(format!("{command:?}"), "Edit");
    let event = MatrixEvent::EditNotSent {
        send: 4,
        reason: "Could not edit: refused by example.org".into(),
    };
    assert_eq!(format!("{event:?}"), "EditNotSent(send 4)");
    let event = MatrixEvent::MessageWent {
        number: "a number".into(),
        event_id: "$event:example.org".into(),
    };
    assert_eq!(format!("{event:?}"), "MessageWent");
    let forward = DirectSend::Forward {
        from_room_id: "!room:example.org".into(),
        event_id: "$event:example.org".into(),
        to_room_id: "!other:example.org".into(),
    };
    let event = MatrixEvent::TryEnded {
        attempt: Attempt {
            send: forward,
            number: "a number".into(),
        },
        open: true,
    };
    assert_eq!(format!("{event:?}"), "TryEnded(Attempt(Forward), open)");
    let event = MatrixEvent::MessagesFound(vec![("a number".into(), "$event:example.org".into())]);
    assert_eq!(format!("{event:?}"), "MessagesFound(1 messages)");
    let event = MatrixEvent::DraftNotSaved {
        room_id: "!room:example.org".into(),
        thread: Some("$root:example.org".into()),
        save: 1,
    };
    assert_eq!(format!("{event:?}"), "DraftNotSaved(in a thread)");
    let saved = MatrixEvent::DraftSaved {
        room_id: "!room:example.org".into(),
        thread: None,
        save: 1,
    };
    assert_eq!(format!("{saved:?}"), "DraftSaved");
    assert_eq!(
        event.describe(),
        "DraftNotSaved(!room:example.org, $root:example.org)"
    );
    let saved = MatrixEvent::DraftSaved {
        room_id: "!room:example.org".into(),
        thread: Some("$root:example.org".into()),
        save: 1,
    };
    assert_eq!(format!("{saved:?}"), "DraftSaved(in a thread)");
    assert_eq!(
        saved.describe(),
        "DraftSaved(!room:example.org, $root:example.org)"
    );
    // A timeline's messages: how many. A picture: nothing of what it is of, nor its
    // blurred preview.
    let picture = crate::model::ImageInfo {
        blurhash: crate::images::BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
        ..crate::images::testing::remote_image("mxc://example.org/cat", Some((4, 3)))
    };
    let debug = format!("{picture:?}");
    assert!(debug.contains("blurhash: true"), "{debug}");
    for private in ["LEHV", "example.org", "cat.png"] {
        assert!(!debug.contains(private), "{debug}");
    }
    // One that moves: neither its key nor where it is from.
    let job = crate::images::Job {
        id: 4_711,
        size: (4, 3),
        graphics: crate::images::testing::kitty_that_plays(),
    };
    let crate::model::ImageSource::Matrix(media) = picture.source.clone() else {
        panic!("a picture of a room");
    };
    let command = MatrixCmd::FetchAnimation {
        key: picture.key.clone(),
        media,
        size: Some(5),
        viewer: true,
        job,
    };
    assert_eq!(format!("{command:?}"), "FetchAnimation(viewer: true)");
    assert_eq!(command.describe(), "FetchAnimation(viewer: true)");
    let event = MatrixEvent::Animation {
        key: picture.key.clone(),
        viewer: true,
        job,
        result: Err(crate::images::Refused::TooMuch),
    };
    assert_eq!(format!("{event:?}"), "Animation(Err(TooMuch))");
    let event = MatrixEvent::Timeline {
        room_id: "!room:example.org".into(),
        generation: 2,
        messages: vec![crate::model::Message {
            image: Some(picture),
            ..Default::default()
        }],
        reached_start: false,
        detached: None,
    };
    for told in [format!("{event:?}"), event.describe()] {
        assert!(told.contains("1 messages"), "{told}");
        assert!(!told.contains("LEHV"), "{told}");
    }
    // Files stopped part-way: how far, never the reason (it may name a file).
    let event = MatrixEvent::FilesPartlySent {
        send: 3,
        from: 1,
        reason: "notes.txt: stopped".into(),
    };
    assert_eq!(format!("{event:?}"), "FilesPartlySent(from 1)");
    for event in [
        MatrixEvent::EditQueued(3),
        MatrixEvent::EditNoted(noted()),
        MatrixEvent::EditUnsure(3),
        MatrixEvent::NotDeleted(crate::model::ItemRef::Event("$secret".to_owned())),
        MatrixEvent::AloneUnsure("your vote"),
    ] {
        let told = format!("{event:?}");
        let plain = [
            "EditQueued(send 3)",
            "EditNoted(send 3)",
            "EditUnsure(send 3)",
            "NotDeleted(ItemRef::Event)",
            "AloneUnsure(your vote)",
        ];
        assert!(plain.contains(&told.as_str()), "{told}");
    }
    let event = MatrixEvent::FilesUnsure { send: 3, from: 1 };
    assert_eq!(format!("{event:?}"), "FilesUnsure(from 1)");
    let event = MatrixEvent::SendsWait {
        room_id: "!secret:example.org".to_owned(),
        waiting: Some(Waiting {
            messages: vec![(None, 2), (Some("$secret".to_owned()), 1)],
            first: Some("$secret".to_owned()),
            step: LaneStep::Reading("secret.jpg".to_owned()),
        }),
    };
    let shown = format!("{event:?}");
    assert!(shown.contains("3 for Reading"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
    let not_sent = NotSent {
        thread: Some("$secret".to_owned()),
        item: crate::model::ItemRef::Transaction("secret".to_owned()),
    };
    assert!(!format!("{not_sent:?}").contains("secret"));
    let event = MatrixEvent::QueueWaits {
        room_id: "!secret:example.org".to_owned(),
        held_up: Some(HeldUp::NotSent(Some(not_sent))),
    };
    let shown = format!("{event:?}");
    assert!(shown.contains("NotSent(in a thread)"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
    // One file of a send: which place, and whether it goes, never its name.
    for (result, told) in [
        (
            Ok(crate::model::ItemRef::Transaction("secret".to_owned())),
            "ok: true",
        ),
        (Err("notes.txt is gone".to_owned()), "ok: false"),
    ] {
        let event = MatrixEvent::FileOfSend {
            send: 3,
            at: 1,
            result,
        };
        for said in [format!("{event:?}"), event.describe()] {
            assert_eq!(said, format!("FileOfSend(file 1, {told})"));
        }
    }
    for (taken, told) in [(true, "ok: true"), (false, "ok: false")] {
        let event = MatrixEvent::FileTakenOut {
            send: 3,
            at: 1,
            taken,
        };
        for said in [format!("{event:?}"), event.describe()] {
            assert_eq!(said, format!("FileTakenOut(file 1, {told})"));
        }
    }
    // Big uploads cut off: how many, never the room or the name.
    let event = MatrixEvent::BigUploadsInterrupted {
        uploads: vec![Interrupted {
            room_id: "!room:example.org".into(),
            name: "secret plans.mp4".into(),
            size: 5,
            waiting: false,
            maybe_sent: false,
        }],
        more: 2,
    };
    assert_eq!(format!("{event:?}"), "BigUploadsInterrupted(3 uploads)");
    let event = MatrixEvent::Waited(Waited {
        rooms: vec![("!room:example.org".into(), 2)],
        gone: 1,
        ..Waited::default()
    });
    assert_eq!(format!("{event:?}"), "Waited");
    assert_eq!(event.describe(), "Waited");
    let event = MatrixEvent::NothingWaited;
    assert_eq!(format!("{event:?}"), "NothingWaited");
    assert_eq!(event.describe(), "NothingWaited");
    assert_eq!(format!("{:?}", MatrixCmd::WaitedTold), "WaitedTold");
    let last = LastDraft {
        room_id: "!room:example.org".into(),
        thread: Some("$root".into()),
        text: "secret plans".into(),
        below_stored: true,
    };
    assert_eq!(
        format!("{last:?}"),
        "LastDraft { in_thread: true, bytes: 12, below_stored: true, .. }"
    );
    let command = MatrixCmd::KeepDrafts {
        user_id: "@alice:example.org".into(),
        drafts: vec![last],
        unsent: crate::matrix::Unsent {
            files: 4711,
            ..Default::default()
        },
    };
    assert_eq!(format!("{command:?}"), "KeepDrafts(1 drafts)");
    let event = MatrixEvent::Queued {
        request: Some(7),
        queued: Queued::Something(4711),
        drafts: vec![("!room:example.org".into(), Some("$root".into()))],
    };
    assert_eq!(format!("{event:?}"), "Queued(Something)");
    assert_eq!(event.describe(), "Queued(Something)");
    for room_id in [None, Some("!room:example.org".to_owned())] {
        let command = MatrixCmd::AskQueued {
            request: 7,
            room_id,
        };
        assert_eq!(format!("{command:?}"), "AskQueued");
    }
    let place = ("!room:example.org".into(), Some("$root".into()));
    for places in [None, Some(vec![place])] {
        let event = MatrixEvent::DraftsCameBack {
            places,
            note: Some(1),
        };
        assert_eq!(format!("{event:?}"), "DraftsCameBack");
        assert_eq!(event.describe(), "DraftsCameBack");
    }
    let event = MatrixEvent::DraftsKept {
        user_id: "@alice:example.org".into(),
        places: vec![("!room:example.org".into(), Some("$root".into()))],
        noted: true,
    };
    assert_eq!(format!("{event:?}"), "DraftsKept(1 places)");
    assert_eq!(event.describe(), "DraftsKept(1 places)");
    let bridges_ev = MatrixEvent::RoomBridges {
        room_id: "!room:example.org".into(),
        networks: vec!["Signal".into()],
    };
    assert_eq!(format!("{bridges_ev:?}"), "RoomBridges(1 bridges)");
    assert_eq!(
        bridges_ev.describe(),
        "RoomBridges(!room:example.org, 1 bridges)"
    );
    let command = MatrixCmd::Manage(ManageCmd::Leave {
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(Leave)");
    // Replaced rooms: the way to the new room and the upgrade name no room, and a
    // room list says nothing of what its rooms continue in or continue.
    let command = MatrixCmd::Manage(ManageCmd::FollowTombstone {
        request: 1,
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(FollowTombstone(request 1))");
    let command = MatrixCmd::Manage(ManageCmd::Upgrade {
        request: 2,
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(Upgrade(request 2))");
    // Who gets into a room: which rule, and how many spaces; no room, no space, and
    // nothing of what the server said about it.
    let command = MatrixCmd::Manage(ManageCmd::SetJoinRule {
        room_id: "!room:example.org".into(),
        rule: RoomJoinRule::Restricted,
        add: vec!["!space:example.org".into(), "!other:example.org".into()],
        remove: vec!["!old:example.org".into()],
    });
    assert_eq!(
        format!("{command:?}"),
        "Manage(SetJoinRule(Restricted, add: 2, remove: 1))"
    );
    let command = MatrixCmd::Manage(ManageCmd::SetGuestAccess {
        room_id: "!room:example.org".into(),
        access: RoomGuestAccess::CanJoin,
    });
    assert_eq!(format!("{command:?}"), "Manage(SetGuestAccess(CanJoin))");
    let command = MatrixCmd::Manage(ManageCmd::SetListed {
        room_id: "!room:example.org".into(),
        listed: true,
    });
    assert_eq!(format!("{command:?}"), "Manage(SetListed(true))");
    let command = MatrixCmd::Manage(ManageCmd::Access {
        request: 6,
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Manage(Access(request 6))");
    let event = MatrixEvent::Manage(ManageEvent::Access {
        request: 6,
        room_id: "!room:example.org".into(),
        listed: Err("refused by example.org".into()),
        guests: Ok(RoomGuestAccess::Forbidden),
    });
    assert_eq!(
        format!("{event:?}"),
        "Manage(Access(request 6, listed ok: false, guests ok: true))"
    );
    let event = MatrixEvent::Manage(ManageEvent::StepDone {
        request: 7,
        room_id: "!room:example.org".into(),
        change: Change::Ban,
        result: Err("refused by example.org".into()),
    });
    assert_eq!(
        format!("{event:?}"),
        "Manage(StepDone(request 7, Ban, ok: false))"
    );
    // Push while the browser app is closed: no key, no address, no server's words.
    let command = MatrixCmd::Push(PushCmd::Unregister {
        request: 3,
        pushkey: Some("BPrivateKeyOfTheBrowser".into()),
    });
    assert_eq!(
        format!("{command:?}"),
        "Push(Unregister(request 3, key given: true))"
    );
    let event = MatrixEvent::Push(PushEvent::Registered {
        request: 4,
        result: Err("refused by example.org".into()),
    });
    assert_eq!(
        format!("{event:?}"),
        "Push(Registered(request 4, ok: false))"
    );
    let event = MatrixEvent::Push(PushEvent::Offer {
        request: 5,
        offer: crate::push::Offer::Unusable,
    });
    assert_eq!(format!("{event:?}"), "Push(Offer(request 5, unusable))");
    let rooms = MatrixEvent::Rooms(vec![RoomSummary {
        id: "!room:example.org".into(),
        name: "Secret Garden".into(),
        category: RoomCategory::Room,
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        preview: None,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: true,
        call_participants: 0,
        lineage: crate::replaced::Lineage {
            tombstoned: true,
            successor: Some("!successor:secret.example".into()),
            reason: Some("secret reason".into()),
            predecessor: Some("!predecessor:secret.example".into()),
            predecessor_via: vec!["secret.example".into()],
        },
    }]);
    for text in [format!("{rooms:?}"), rooms.describe()] {
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("Secret"), "{text}");
        assert!(!text.contains("example.org"), "{text}");
    }
    assert_eq!(format!("{:?}", MatrixCmd::NudgeSync), "NudgeSync");
    assert_eq!(MatrixCmd::NudgeSync.describe(), "NudgeSync");
    assert_eq!(format!("{:?}", MatrixCmd::PauseSync), "PauseSync");
    assert_eq!(MatrixCmd::PauseSync.describe(), "PauseSync");
    assert_eq!(format!("{:?}", MatrixCmd::ResumeSync), "ResumeSync");
    assert_eq!(MatrixCmd::ResumeSync.describe(), "ResumeSync");
    assert_eq!(format!("{:?}", MatrixCmd::Abandon), "Abandon");
    assert_eq!(MatrixCmd::Abandon.describe(), "Abandon");
    assert_eq!(
        format!("{:?}", MatrixCmd::NudgeSyncAfterFocus),
        "NudgeSyncAfterFocus"
    );
    assert_eq!(MatrixCmd::NetworkGone.describe(), "NetworkGone");
    assert_eq!(
        MatrixCmd::NudgeSyncAfterFocus.describe(),
        "NudgeSyncAfterFocus"
    );
    // Files: how many, and how many of them are voice messages. No path, no
    // caption, and nothing of the sound.
    let mut command = MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 7,
        room_id: "!room:example.org".into(),
        files: vec![
            std::path::PathBuf::from("/home/someone/secret-plan.pdf").into(),
            std::path::PathBuf::from("/run/user/1000/default-audio/voice-0123456789abcdef.ogg")
                .into(),
        ],
        caption: Some(crate::format::parse("the secret plan for example.org")),
        reply_to: Some("$event:example.org".into()),
        noted: Vec::new(),
    };
    assert_eq!(format!("{command:?}"), "SendFiles(2 files)");
    assert_eq!(command.describe(), "SendFiles(!room:example.org, 2 files)");
    if let MatrixCmd::SendFiles { files, .. } = &mut command {
        files[1].voice = Some(VoiceMeta {
            duration: Duration::from_millis(12_345),
            waveform: vec![77; 5],
        });
        // Nor does a file on its own say where it is.
        assert_eq!(format!("{files:?}"), "[OutgoingFile, OutgoingFile(voice)]");
    }
    assert_eq!(format!("{command:?}"), "SendFiles(2 files, 1 voice)");
    assert_eq!(
        command.describe(),
        "SendFiles(!room:example.org, 2 files, 1 voice)"
    );
    // From memory (the browser): a length, no name, no content.
    let secret = crate::files::Source::Bytes {
        name: "secret-plan.pdf".into(),
        mime: "application/pdf".into(),
        data: b"the secret plan".to_vec().into(),
        video: None,
        small: None,
    };
    let command = MatrixCmd::SendFiles {
        metadata: Metadata::Keep,
        send: 8,
        room_id: "!room:example.org".into(),
        files: vec![secret.clone().into()],
        caption: None,
        reply_to: None,
        noted: Vec::new(),
    };
    assert_eq!(format!("{command:?}"), "SendFiles(1 files)");
    if let MatrixCmd::SendFiles { files, .. } = &command {
        assert_eq!(format!("{files:?}"), "[OutgoingFile(15 bytes)]");
    }
    let command = MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: secret,
    };
    assert_eq!(format!("{command:?}"), "SetOwnAvatar(Bytes(15 bytes))");
    let command = MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: std::path::PathBuf::from("/home/someone/secret-face.png").into(),
    };
    assert_eq!(format!("{command:?}"), "SetOwnAvatar(Path)");
    // A big file the page holds: its numbers and its size; no room, no name, no
    // caption, no message replied to, and no reason it failed for.
    let film = crate::files::PickedFile::from_bytes("secret-film.mp4", "video/mp4", vec![0; 9]);
    let command = MatrixCmd::BigUpload(BigUploadCmd::Start {
        metadata: Metadata::Keep,
        upload: 4,
        attempt: 2,
        room_id: "!room:example.org".into(),
        file: film.clone(),
        caption: Some(crate::format::parse("the secret plan for example.org")),
        reply_to: Some("$event:example.org".into()),
    });
    let start = "Start(upload 4, attempt 2, 9 bytes, caption: true, reply: true)";
    assert_eq!(format!("{command:?}"), format!("BigUpload({start})"));
    assert_eq!(
        command.describe(),
        format!("BigUpload(!room:example.org, {start})")
    );
    let command = MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: 4 });
    assert_eq!(format!("{command:?}"), "BigUpload(Cancel(upload 4))");
    let command = MatrixCmd::BigUpload(BigUploadCmd::Waiting {
        room_id: "!room:example.org".into(),
        files: vec![WaitingFile {
            upload: 5,
            name: "secret-film.mp4".into(),
            size: 9,
        }],
    });
    assert_eq!(format!("{command:?}"), "BigUpload(Waiting(1 files))");
    assert_eq!(
        command.describe(),
        "BigUpload(!room:example.org, Waiting(1 files))"
    );
    let command = MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads: vec![5] });
    assert_eq!(format!("{command:?}"), "BigUpload(Forget(1 files))");
    let command = MatrixCmd::BigUpload(BigUploadCmd::Told);
    assert_eq!(format!("{command:?}"), "BigUpload(Told)");
    let command = MatrixCmd::BigUpload(BigUploadCmd::Keep {
        uploads: vec![1, 2],
    });
    assert_eq!(format!("{command:?}"), "BigUpload(Keep(2 files))");
    let command = MatrixCmd::SetOwnAvatar {
        metadata: Metadata::Keep,
        source: crate::files::Source::Picked(film),
    };
    assert_eq!(format!("{command:?}"), "SetOwnAvatar(Picked(9 bytes))");
    let event = MatrixEvent::BigUpload(BigUploadUpdate {
        upload: 4,
        attempt: 2,
        state: BigUploadState::Failed("the server said: 500 private.example.org".into()),
    });
    let shown = format!("{event:?} {}", event.describe());
    assert!(!shown.contains("private"), "{shown}");
    assert!(
        shown.contains("upload: 4, attempt: 2, state: Failed"),
        "{shown}"
    );
    // The answer to a cancel: only whether the file went.
    let event = MatrixEvent::BigUpload(BigUploadUpdate {
        upload: 4,
        attempt: 2,
        state: BigUploadState::Cancelled { sent: true },
    });
    let shown = format!("{event:?} {}", event.describe());
    assert!(
        shown.contains("upload: 4, attempt: 2, state: Cancelled(sent: true)"),
        "{shown}"
    );
    // Browser avatar bytes: length, mime, and dimensions only — never URL or raw bytes.
    let event = MatrixEvent::AvatarBytes {
        url: "mxc://private.example.org/secret-avatar".into(),
        bytes: b"SECRET_AVATAR_PAYLOAD".to_vec(),
        mime: "image/jpeg",
        original: (96, 96),
    };
    let shown = format!("{event:?} {}", event.describe());
    assert!(shown.contains("AvatarBytes"), "{shown}");
    assert!(shown.contains("bytes_len: 21"), "{shown}");
    assert!(shown.contains("image/jpeg"), "{shown}");
    assert!(shown.contains("96x96"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    assert!(!shown.contains("secret-avatar"), "{shown}");
    assert!(!shown.contains("SECRET_AVATAR"), "{shown}");
    // Browser emote bytes: length, mime, and dimensions only — never URL or raw bytes.
    let event = MatrixEvent::EmoteBytes {
        url: "mxc://private.example.org/secret-emote".into(),
        bytes: b"SECRET_EMOTE_PAYLOAD".to_vec(),
        mime: "image/png",
        original: (64, 64),
    };
    let shown = format!("{event:?} {}", event.describe());
    assert!(shown.contains("EmoteBytes"), "{shown}");
    assert!(shown.contains("bytes_len: 20"), "{shown}");
    assert!(shown.contains("image/png"), "{shown}");
    assert!(shown.contains("64x64"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    assert!(!shown.contains("secret-emote"), "{shown}");
    assert!(!shown.contains("SECRET_EMOTE"), "{shown}");
    // A sound to transcribe: its number, and no reason as anything worded it.
    let event = MatrixEvent::SpeechFetched {
        id: 3,
        result: Err("the download from private.example.org failed".into()),
    };
    let shown = format!("{event:?} {}", event.describe());
    assert!(shown.contains("SpeechFetched(run 3"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    assert_eq!(
        format!("{:?}", MatrixCmd::CancelSpeech { id: 3 }),
        "CancelSpeech(run 3)"
    );
    // Saved messages: neither which, nor what was found about them.
    let command = MatrixCmd::Saved(SavedCmd::Fetch {
        request: 3,
        items: vec![("!room:example.org".into(), "$event:example.org".into())],
    });
    assert_eq!(format!("{command:?}"), "Saved(Fetch(request 3, 1 items))");
    assert_eq!(command.describe(), "Saved(Fetch(request 3, 1 items))");
    let event = MatrixEvent::Saved(SavedEvent::Details {
        request: 3,
        items: vec![crate::saved::SavedDetails {
            room_id: "!room:example.org".into(),
            event_id: "$event:example.org".into(),
            sender: "Alice of example.org".into(),
            sender_id: Some("@alice:example.org".into()),
            snippet: "the secret plan for example.org".into(),
            text: crate::saved::SavedText::Text,
        }],
    });
    assert_eq!(format!("{event:?}"), "Saved(Details(request 3, 1 items))");
    let click = MatrixEvent::NoticeClicked {
        room_id: "!room:example.org".into(),
        event: Some((
            "$event:example.org".into(),
            Some("$root:example.org".into()),
        )),
    };
    assert_eq!(format!("{click:?}"), "NoticeClicked");
    let late = MatrixEvent::LateNotice(Notice {
        room_id: "!room:example.org".into(),
        room: "Plans of example.org".into(),
        sender: "Alice of example.org".into(),
        body: "the secret plan for example.org".into(),
        highlight: true,
        thread: Some("$root:example.org".into()),
    });
    assert_eq!(format!("{late:?}"), "LateNotice(highlight: true)");
    assert_eq!(late.describe(), "LateNotice(highlight: true)");
    // What `serve` asks for and is told: no room, no text, no event, no reason, and
    // nothing of the key with which a client may repeat it.
    let key = || crate::agent::retry::RetryKey::parse("key", "secret-plan").ok();
    let command = MatrixCmd::Agent(AgentCmd::Send {
        request: 4,
        room_id: "!room:example.org".into(),
        text: "the secret plan for example.org".into(),
        key: key(),
    });
    assert_eq!(format!("{command:?}"), "Agent(Send(request 4))");
    assert_eq!(
        command.describe(),
        "Agent(Send(request 4, !room:example.org))"
    );
    let command = MatrixCmd::Agent(AgentCmd::Watch {
        room_id: "!room:example.org".into(),
    });
    assert_eq!(format!("{command:?}"), "Agent(Watch)");
    let command = MatrixCmd::Agent(AgentCmd::Edit {
        request: 5,
        room_id: "!room:example.org".into(),
        event_id: "$event:example.org".into(),
        signature: "[builder of example.org] ".into(),
        text: "[builder of example.org] the secret plan".into(),
        key: key(),
    });
    assert_eq!(format!("{command:?}"), "Agent(Edit(request 5))");
    let place = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
    let command = MatrixCmd::Agent(AgentCmd::Upload {
        request: 6,
        room_id: "!room:example.org".into(),
        file: Box::new(FileToSend {
            name: "secret-plan.pdf".into(),
            bytes: b"the secret plan".to_vec(),
            signature: Some("[builder of example.org] ".into()),
            caption: Some("[builder of example.org] the secret plan".into()),
            reply_to: Some("$event:example.org".into()),
            key: key(),
            place: place.try_acquire_owned().unwrap(),
        }),
    });
    assert_eq!(format!("{command:?}"), "Agent(Upload(request 6, 15 bytes))");
    assert_eq!(
        command.describe(),
        "Agent(Upload(request 6, !room:example.org, 15 bytes))"
    );
    // Collecting a room's text: no room, no event, no name, no folder.
    let command = MatrixCmd::Collect(CollectCmd::Archive {
        request: 6,
        room_id: "!room:example.org".into(),
        span: crate::collect::Span::Days(7),
        to: crate::files::SaveTo::Dir("/home/alice/secret-folder".into()),
        room_name: "Plans of example.org".into(),
        file_name: "Plans-of-example.org-2026-11-29.md".into(),
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Archive(request 6, Days(7)))"
    );
    assert_eq!(
        command.describe(),
        "Collect(Archive(request 6, !room:example.org, Days(7)))"
    );
    let download_archive = MatrixCmd::Collect(CollectCmd::Archive {
        request: 6,
        room_id: "!room:example.org".into(),
        span: crate::collect::Span::Days(7),
        to: crate::files::SaveTo::Download,
        room_name: "Plans of example.org".into(),
        file_name: "Plans-of-example.org-2026-11-29-1405.md".into(),
    });
    assert_eq!(
        format!("{download_archive:?}"),
        "Collect(Archive(request 6, Days(7)))"
    );
    let attachment = crate::model::Attachment {
        key: "mxc://example.org/secret-media".into(),
        name: "secret-plan.pdf".into(),
        size: Some(42),
        kind: crate::model::MediaKind::File,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            matrix_sdk::ruma::OwnedMxcUri::from("mxc://example.org/secret-media"),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    };
    let save_dir = MatrixCmd::SaveFile {
        file: attachment.clone(),
        to: crate::files::SaveTo::Dir("/home/alice/secret-folder".into()),
        open: false,
        max_bytes: None,
    };
    assert_eq!(format!("{save_dir:?}"), "SaveFile(Dir, open: false)");
    let save_download = MatrixCmd::SaveFile {
        file: attachment.clone(),
        to: crate::files::SaveTo::Download,
        open: true,
        max_bytes: Some(crate::files::DESKTOP_DOWNLOAD_LIMIT),
    };
    assert_eq!(
        format!("{save_download:?}"),
        "SaveFile(Download, open: true)"
    );
    let fetch_video = MatrixCmd::FetchVideo {
        id: 9,
        file: crate::model::Attachment {
            mime: Some("video/x-secret-vendor".into()),
            ..attachment
        },
        max_bytes: 100_000_000,
    };
    let fetch_video_dbg = format!("{fetch_video:?}");
    assert_eq!(fetch_video_dbg, "FetchVideo(video 9, max 100000000)");
    assert_eq!(format!("{:?}", MatrixCmd::CancelVideo), "CancelVideo");
    let video_fetched = MatrixEvent::VideoFetched {
        id: 9,
        result: Ok(b"classified-video".to_vec().into()),
    };
    assert_eq!(
        format!("{video_fetched:?}"),
        "VideoFetched(video 9, ok: true)"
    );
    let held = crate::files::Content::Held(crate::files::HeldDownload::new(Checked::of(
        b"classified-video",
    )));
    assert_eq!(format!("{held:?}"), "Held(16 bytes)");
    let video_held = MatrixEvent::VideoFetched {
        id: 9,
        result: Ok(held),
    };
    assert_eq!(format!("{video_held:?}"), "VideoFetched(video 9, ok: true)");
    let video_err = MatrixEvent::VideoFetched {
        id: 9,
        result: Err(crate::video::FetchError::TooLarge),
    };
    assert_eq!(format!("{video_err:?}"), "VideoFetched(video 9, ok: false)");
    let saved_bytes_event = MatrixEvent::FileSaved {
        key: "mxc://example.org/secret-media".into(),
        open: true,
        result: Ok(crate::files::Saved::Bytes {
            name: "secret-plan.pdf".into(),
            mime: "application/pdf".into(),
            data: b"classified".to_vec().into(),
        }),
    };
    assert_eq!(format!("{saved_bytes_event:?}"), "FileSaved(ok: true)");
    let command = MatrixCmd::Collect(CollectCmd::Unread {
        request: 7,
        room_id: "!room:example.org".into(),
        from: Some("$event:example.org".into()),
        newest: 50,
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Unread(request 7, from: true))"
    );
    let command = MatrixCmd::Collect(CollectCmd::Last {
        request: 8,
        room_id: "!room:example.org".into(),
        count: 50,
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Last(request 8, 50 messages))"
    );
    assert_eq!(
        command.describe(),
        "Collect(Last(request 8, !room:example.org, 50 messages))"
    );
    // The gallery's walk: no room, no place in the history, no file names.
    let command = MatrixCmd::Collect(CollectCmd::Gallery {
        request: 9,
        room_id: "!room:example.org".into(),
        from: Some("s72_secret_place".into()),
        most: 5_000,
        memory: Some(WalkMemory::default()),
    });
    assert_eq!(
        format!("{command:?}"),
        "Collect(Gallery(request 9, from: true, 5000 events, memory: true))"
    );
    assert_eq!(
        command.describe(),
        "Collect(Gallery(request 9, !room:example.org, from: true, 5000 events, memory: true))"
    );
    for (event, shown) in [
        (
            CollectEvent::Gallery {
                request: 9,
                found: vec![crate::gallery::Item {
                    id: "$event:example.org".into(),
                    kind: crate::gallery::Kind::File,
                    name: "secret-plans.pdf".into(),
                    size: Some(12),
                    sender: "Alice of example.org".into(),
                    sent_at: Some(1),
                    time: "12:00".into(),
                    date: Some(jiff::civil::date(2026, 12, 8)),
                    day: String::new(),
                    image: None,
                    file: None,
                }],
                gone: vec!["$gone:example.org".into()],
                looked: 100,
            },
            "Collect(Gallery(request 9, 1 found, 1 gone, 100 looked at))",
        ),
        (
            CollectEvent::GalleryDone {
                request: 9,
                end: GalleryEnd {
                    cut: Some(crate::collect::Cut::Limit),
                    from: Some("s72_secret_place".into()),
                },
                memory: Some(WalkMemory::default()),
            },
            "Collect(GalleryDone(request 9, GalleryEnd { cut: Some(Limit), from: true }, memory: true))",
        ),
        (
            CollectEvent::Progress {
                request: 6,
                loaded: 200,
            },
            "Collect(Progress(request 6, 200 loaded))",
        ),
        (
            CollectEvent::Unread {
                request: 7,
                result: Ok(UnreadText {
                    text: "the secret plan for example.org".into(),
                    messages: 1,
                    cut: false,
                    known: true,
                    stopped: None,
                }),
            },
            "Collect(Unread(request 7, 1 messages))",
        ),
        (
            CollectEvent::Archived {
                request: 6,
                result: Ok(Archived {
                    saved: crate::files::Saved::Path("/home/alice/secret-folder/Plans.md".into()),
                    messages: 3,
                    cut: None,
                }),
            },
            "Collect(Archived(request 6, 3 messages))",
        ),
        (
            CollectEvent::Archived {
                request: 6,
                result: Ok(Archived {
                    saved: crate::files::Saved::Bytes {
                        name: "Plans-of-example.md".into(),
                        mime: "text/markdown".into(),
                        data: b"# Plans of example.org".to_vec().into(),
                    },
                    messages: 3,
                    cut: None,
                }),
            },
            "Collect(Archived(request 6, 3 messages))",
        ),
        (
            CollectEvent::Archived {
                request: 6,
                result: Err("could not write /home/alice/secret-folder".into()),
            },
            "Collect(Archived(request 6, ok: false))",
        ),
    ] {
        assert_eq!(format!("{:?}", MatrixEvent::Collect(event)), shown);
    }
    let told = crate::agent::proto::Msg {
        event_id: "$event:example.org".into(),
        sender: "@alice:example.org".into(),
        sender_name: "Alice of example.org".into(),
        timestamp_ms: 1,
        kind: "text".into(),
        body: "the secret plan for example.org".into(),
        edited: false,
        own: false,
        truncated: false,
        hidden_characters: false,
        warning: None,
        verified: true,
        untrusted: None,
        reply_to: Some("$secret:example.org".into()),
        media: Some(crate::agent::proto::MediaHint {
            kind: "file".into(),
            bytes: Some(7),
            mime: Some("example.org/secret".into()),
        }),
        reactions: vec![crate::agent::proto::Reaction {
            key: "example.org".into(),
            count: 1,
        }],
    };
    let found = told.clone();
    for (event, shown) in [
        (
            AgentEvent::Sent {
                request: 4,
                result: Ok("$event:example.org".into()),
            },
            "Agent(Sent(request 4, ok: true))",
        ),
        (
            AgentEvent::Sent {
                request: 4,
                result: Err("#secret:example.org refused it".into()),
            },
            "Agent(Sent(request 4, ok: false))",
        ),
        (
            AgentEvent::Read {
                request: 5,
                result: Ok(vec![told.clone()].into()),
            },
            "Agent(Read(request 5, 1 messages))",
        ),
        (
            AgentEvent::Watched {
                room_id: "!room:example.org".into(),
                messages: vec![told.clone(), told],
            },
            "Agent(Watched(2 messages))",
        ),
        (
            AgentEvent::WatchEnded {
                room_id: "!room:example.org".into(),
                reason: "not in #secret:example.org".into(),
            },
            "Agent(WatchEnded)",
        ),
        (
            AgentEvent::Found {
                request: 6,
                result: Ok(Box::new(Found {
                    message: found,
                    name: Some("plan of example.org.pdf".into()),
                    file: Ok(HeldFile::for_test("secret")),
                })),
            },
            "Agent(Found(request 6, ok: true))",
        ),
        (
            AgentEvent::Fetched {
                request: 7,
                result: Ok(b"example.org".to_vec()),
            },
            "Agent(Fetched(request 7, 11 bytes))",
        ),
    ] {
        assert_eq!(format!("{:?}", MatrixEvent::Agent(event)), shown);
    }
    let event = MatrixEvent::Agent(AgentEvent::WatchEnded {
        room_id: "!room:example.org".into(),
        reason: "gone".into(),
    });
    assert_eq!(
        event.describe(),
        "Agent(WatchEnded(!room:example.org, gone))"
    );
    let event = MatrixEvent::Timeline {
        room_id: "!room:example.org".into(),
        generation: 3,
        messages: Vec::new(),
        reached_start: true,
        detached: None,
    };
    assert_eq!(
        format!("{event:?}"),
        "Timeline(generation 3, 0 messages, start: true, detached: false)"
    );
    let failed = "Could not join #secret:example.org: not allowed";
    for event in [
        MatrixEvent::ActionFailed(failed.into()),
        MatrixEvent::Error(failed.into()),
        MatrixEvent::LoginFailed(failed.into()),
        MatrixEvent::Sync(SyncStatus::Error(failed.into())),
        MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        },
        MatrixEvent::Blocked {
            hold: Hold::Unreadable,
            reason: failed.into(),
        },
    ] {
        let text = format!("{event:?}");
        assert!(!text.contains("example.org"), "{text}");
    }
    let blocked = MatrixEvent::Blocked {
        hold: Hold::Keyring,
        reason: failed.into(),
    };
    assert_eq!(format!("{blocked:?}"), "Blocked(Keyring)");
    assert_eq!(format!("{:?}", MatrixCmd::RetryRestore), "RetryRestore");
    assert_eq!(
        MatrixEvent::ActionFailed(failed.into()).describe(),
        format!("ActionFailed({failed})")
    );
    let packs = |room_id: Option<&str>| MatrixEvent::EmotePacks {
        room_id: room_id.map(str::to_owned),
        catalog: EmoteCatalog::default(),
    };
    let event = packs(Some("!room:example.org"));
    assert_eq!(
        format!("{event:?}"),
        "EmotePacks(EmoteCatalog { packs: 0 })"
    );
    assert_eq!(
        event.describe(),
        "EmotePacks(!room:example.org, EmoteCatalog { packs: 0 })"
    );
    assert_eq!(
        format!("{:?}", packs(None)),
        "EmotePacks(no room, EmoteCatalog { packs: 0 })"
    );
    let cmd = MatrixCmd::SetImagePackEnabledGlobally {
        room_id: "!packroom:example.org".into(),
        state_key: "secret_state_key".into(),
        enabled: true,
    };
    let cmd_dbg = format!("{cmd:?}");
    assert_eq!(cmd_dbg, "SetImagePackEnabledGlobally(true)");
    assert!(!cmd_dbg.contains("packroom"), "{cmd_dbg}");
    assert!(!cmd_dbg.contains("secret_state_key"), "{cmd_dbg}");
    assert!(cmd.describe().contains("!packroom:example.org"));

    let res = MatrixEvent::ImagePackGlobalResult {
        room_id: "!packroom:example.org".into(),
        state_key: "secret_state_key".into(),
        enabled: false,
        result: Err("raw error detail".into()),
    };
    let res_dbg = format!("{res:?}");
    assert_eq!(res_dbg, "ImagePackGlobalResult(false, ok: false)");
    assert!(!res_dbg.contains("packroom"), "{res_dbg}");
    assert!(!res_dbg.contains("secret_state_key"), "{res_dbg}");
    assert!(!res_dbg.contains("raw error detail"), "{res_dbg}");
    assert!(res.describe().contains("!packroom:example.org"));

    // Setting up recovery: neither the recovery key, nor the password, nor where the
    // key file goes, nor the web page, nor what went wrong; not even in `describe`.
    const KEY: &str = "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC";
    let commands = [
        MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request: 1,
            password: Some(zeroize::Zeroizing::new("hunter2".to_owned())),
        }),
        MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey {
            request: 2,
            may_lose: false,
        }),
        MatrixCmd::Devices(DevicesCmd::SaveRecoveryKey {
            request: 3,
            dir: "/home/someone/Downloads".into(),
            name: "matrix-rat-recovery-key-2026-12-11.txt".into(),
            text: zeroize::Zeroizing::new(format!("Recovery key: {KEY}")),
        }),
        MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint),
        MatrixCmd::Devices(DevicesCmd::KeyConfirmed),
        MatrixCmd::Devices(DevicesCmd::Catch {
            request: 4,
            command: CatchCmd::On {
                key: RecoveryKey::new(KEY.to_owned()),
                may_lose: true,
            },
        }),
        MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request: 6 }),
    ];
    let outcomes = [
        RecoveryOutcome::Done {
            key: RecoveryKey::new(KEY.to_owned()),
            old_key_left: true,
        },
        RecoveryOutcome::NeedsPassword { rejected: true },
        RecoveryOutcome::Web {
            url: Some("https://account.example.org/?action=org.matrix.cross_signing_reset".into()),
        },
        RecoveryOutcome::BackupExists,
        RecoveryOutcome::Failed("raw error detail".into()),
    ];
    let events = outcomes
        .into_iter()
        .map(|outcome| {
            MatrixEvent::Devices(DevicesEvent::Recovery {
                request: 1,
                outcome,
            })
        })
        .chain([
            MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
                url: Some("https://account.example.org/approve".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::RecoveryKeySaved {
                request: 3,
                result: Ok("/home/someone/Downloads/recovery.txt".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::RecoveryKeySaved {
                request: 3,
                result: Err("raw error detail".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::RecoveryHint),
            MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed),
            MatrixEvent::Devices(DevicesEvent::Catch {
                request: 4,
                outcome: CatchOutcome::Loses(RecoveryKey::new(KEY.to_owned())),
            }),
            MatrixEvent::Devices(DevicesEvent::Catch {
                request: 5,
                outcome: CatchOutcome::Failed("raw error detail".into()),
            }),
            MatrixEvent::Devices(DevicesEvent::CatchesAfterLogout {
                request: 6,
                caught: true,
            }),
        ]);
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?} {}\n", command.describe()));
    }
    for event in events {
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    for secret in [
        "EsTx",
        "Key1",
        "zABC",
        "hunter2",
        "someone",
        "recovery-key",
        "recovery.txt",
        "account.example.org",
        "raw error detail",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    assert!(text.contains("SetUpRecovery(1, password: true)"), "{text}");
    assert!(
        text.contains("Recovery(1, Done(old key left: true))"),
        "{text}"
    );
    assert!(text.contains("RecoveryKeySaved(3, ok: false)"), "{text}");

    // Adding a device: neither the code, nor the digits, nor the address (which has
    // the code to approve in it); not even in `describe`.
    let commands = [
        MatrixCmd::Devices(DevicesCmd::GrantSupport { request: 1 }),
        MatrixCmd::Devices(DevicesCmd::Grant { request: 2 }),
        MatrixCmd::Devices(DevicesCmd::GrantDigits {
            request: 3,
            digits: 97,
        }),
        MatrixCmd::Devices(DevicesCmd::GrantCancel { request: 4 }),
    ];
    let steps = [
        GrantStep::Code(CodeData(b"aaaa".to_vec())),
        GrantStep::Scanned,
        GrantStep::Approve {
            address: "https://account.example.org/link?code=ABCD-EFGH".into(),
            at_login_server: false,
        },
        GrantStep::Keys,
        GrantStep::Done,
        GrantStep::Ended(GrantEnd::Expired),
    ];
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?} {}\n", command.describe()));
    }
    for step in steps {
        let event = MatrixEvent::Devices(DevicesEvent::Grant { request: 5, step });
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    let event = MatrixEvent::Devices(DevicesEvent::GrantSupport {
        request: 6,
        support: GrantSupport::NotOffered,
    });
    text.push_str(&format!("{event:?} {}\n", event.describe()));
    for secret in ["97", "aaaa", "[", "account", "example", "ABCD"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    // But what happened is there to be read.
    for said in ["GrantDigits(3)", "Expired", "NotOffered"] {
        assert!(text.contains(said), "{said} not in {text}");
    }

    // The login by a code: not the code, the digits, or the code of the approval page.
    let commands = [
        MatrixCmd::LoginQr {
            request: 1,
            homeserver: "https://matrix.example.org".into(),
        },
        MatrixCmd::LoginQrDigits {
            request: 2,
            digits: 97,
        },
    ];
    let steps = [
        QrLoginStep::Code(CodeData(b"aaaa".to_vec())),
        QrLoginStep::Scanned,
        QrLoginStep::Approve {
            user_code: Some("ABCD-EFGH".into()),
        },
        QrLoginStep::Keys,
        QrLoginStep::Ended {
            end: QrLoginEnd::WrongDigits,
            left: Left::Nothing,
        },
    ];
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?}\n"));
    }
    text.push_str(&commands[1].describe());
    for step in steps {
        let event = MatrixEvent::LoginQr { request: 5, step };
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    for secret in ["97", "aaaa", "[", "example", "ABCD"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    for said in ["LoginQr(1)", "LoginQrDigits(2)", "Ended(WrongDigits"] {
        assert!(text.contains(said), "{said} not in {text}");
    }

    // Changed identities: neither the room watched, nor the people and their names,
    // nor what went wrong; not even in `describe`.
    use crate::identity::{ChangedPerson, IdentityKey, Warning};
    let key = Some(IdentityKey([213; 32]));
    let commands = [
        MatrixCmd::Identity(IdentityCmd::Watch(Some(IdentityWatch {
            id: 2,
            room_id: "!hidden:example.org".into(),
        }))),
        MatrixCmd::Identity(IdentityCmd::Resolve {
            request: 5,
            user_id: "@bob:example.org".into(),
            warning: Warning::VerifiedChanged,
            key,
        }),
    ];
    let events = [
        MatrixEvent::Identity(IdentityEvent::Changed {
            watch: 2,
            people: vec![
                ChangedPerson::new(
                    "@bob:example.org".into(),
                    Some("Bob Secret"),
                    true,
                    Warning::Changed,
                )
                .with_key(key),
                ChangedPerson::new(
                    "@bob2:example.org".into(),
                    Some("Bob Secret"),
                    true,
                    Warning::Lapsed,
                ),
            ],
            total: 3,
        }),
        MatrixEvent::Identity(IdentityEvent::Resolved {
            request: 5,
            result: Err("raw error detail".into()),
        }),
    ];
    let mut text = String::new();
    for command in &commands {
        text.push_str(&format!("{command:?} {}\n", command.describe()));
    }
    for event in &events {
        text.push_str(&format!("{event:?} {}\n", event.describe()));
    }
    for private in ["hidden", "bob", "Bob", "Secret", "raw error detail", "213"] {
        assert!(!text.contains(private), "{private} in {text}");
    }
    assert!(
        text.contains("Identity(Resolve(request 5, VerifiedChanged))"),
        "{text}"
    );
    assert!(
        text.contains("Identity(Changed(watch 2, 2 of 3))"),
        "{text}"
    );
    // A page of history that failed says which request, and nothing of why.
    let failed = MatrixEvent::PaginateFailed {
        generation: 7,
        newer: false,
    };
    assert_eq!(format!("{failed:?}"), "PaginateFailed(generation 7)");
    let failed = MatrixEvent::PaginateFailed {
        generation: 7,
        newer: true,
    };
    assert_eq!(format!("{failed:?}"), "PaginateFailed(generation 7, newer)");
}
