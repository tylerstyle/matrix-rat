use crate::action::Action;
use crate::app::big_upload::noted::WAITING_FILE;
use crate::app::big_upload::tests::{
    big, commands, connected, key, remote, small, starts, timeline, toast, type_text, update,
    waiting_notes, waiting_stand_in,
};
use crate::files::{Picked, Source};
use crate::input::KeyCode;
use crate::matrix::{BigUploadState, MatrixCmd, MatrixEvent};

#[test]
fn mixed_batches_preserve_exact_pick_order_across_small_and_spilled_files() {
    let (mut app, mut receiver) = connected();
    // Order: big("first.mp4"), small("second.txt"), big("third.mp4")
    app.on_files(vec![
        big("first.mp4"),
        small("second.txt"),
        big("third.mp4"),
    ]);
    type_text(&mut app, "story");
    key(&mut app, KeyCode::Enter);

    // Step 1: only first.mp4 (id=1, with caption) starts; second.txt and third.mp4 wait.
    let step1 = commands(&mut receiver);
    assert_eq!(starts(&step1), [(1, 1, "!a".to_owned(), None, true, None)]);
    assert!(
        !step1
            .iter()
            .any(|cmd| matches!(cmd, MatrixCmd::SendFiles { .. })),
        "small file picked after big file must not jump ahead"
    );

    // Step 2: once first.mp4 finishes, second.txt goes through SendFiles while third.mp4 waits.
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let step2 = commands(&mut receiver);
    let send_id = step2
        .iter()
        .find_map(|cmd| match cmd {
            MatrixCmd::SendFiles {
                send,
                files,
                caption,
                ..
            } => {
                assert_eq!(files.len(), 1);
                assert!(caption.is_none());
                Some(*send)
            }
            _ => None,
        })
        .expect("second.txt dispatched after first.mp4 finished");
    assert!(
        starts(&step2).is_empty(),
        "third.mp4 must wait for second.txt"
    );

    // Step 3: once SendFiles confirms second.txt, third.mp4 (id=2) starts.
    app.on_matrix(MatrixEvent::FilesSent(send_id));
    let step3 = commands(&mut receiver);
    assert_eq!(starts(&step3), [(2, 1, "!a".to_owned(), None, false, None)]);
}

/// Discriminates `uploads N1` (Medium): a room-scope deferred in-memory send must keep
/// its room scope (bare `MatrixCmd::SendFiles`, NEVER wrapped in `InThread`) even if
/// the user opens a thread while the preceding big upload is running; and a thread-scope
/// deferred send keeps its original thread even after the user closes the thread.
#[test]
fn deferred_in_memory_send_keeps_original_scope_when_thread_changes() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("root")]);
    // 1. Mixed batch in room A's main timeline: big1 -> small1 (deferred).
    app.on_files(vec![big("video.mp4"), small("photo.png")]);
    key(&mut app, KeyCode::Enter);
    let init = commands(&mut receiver);
    assert_eq!(starts(&init), [(1, 1, "!a".to_owned(), None, false, None)]);

    // User opens a thread on `$root` while video.mp4 is still uploading.
    app.open_thread(0);
    assert!(app.thread_open());
    commands(&mut receiver);

    // video.mp4 finishes -> photo.png MUST dispatch as bare SendFiles (NOT InThread).
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let dispatched = commands(&mut receiver);
    assert!(
        dispatched
            .iter()
            .any(|cmd| matches!(cmd, MatrixCmd::SendFiles { room_id, .. } if room_id == "!a")),
        "expected bare SendFiles for room-scope deferred send, got {dispatched:?}"
    );
    assert!(
        !dispatched
            .iter()
            .any(|cmd| matches!(cmd, MatrixCmd::InThread { .. })),
        "room-scope deferred send was wrongly wrapped in InThread: {dispatched:?}"
    );

    // 2. Reverse case: mixed batch picked INSIDE thread `$root`, then user closes thread.
    app.on_files(vec![big("thread-vid.mp4"), small("thread-pic.png")]);
    key(&mut app, KeyCode::Enter);
    let thread_init = commands(&mut receiver);
    assert_eq!(
        starts(&thread_init),
        [(2, 1, "!a".to_owned(), Some("$root".to_owned()), false, None)]
    );
    app.close_thread();
    assert!(!app.thread_open());
    commands(&mut receiver);

    app.on_matrix(update(2, 1, BigUploadState::Sent));
    let thread_dispatched = commands(&mut receiver);
    assert!(
        thread_dispatched.iter().any(|cmd| matches!(
            cmd,
            MatrixCmd::InThread { root, command }
                if root == "$root" && matches!(command.as_ref(), MatrixCmd::SendFiles { .. })
        )),
        "thread-scope deferred send lost its original thread: {thread_dispatched:?}"
    );
}

/// Discriminates `uploads N3`: deferred in-memory files appear as `"◌ waiting"`
/// stand-ins, `Del` cancels one without stalling a subsequent `Picked` upload, and a
/// deferred voice note survives `sweep()` and restores as a voice note on `FilesNotSent`.
#[test]
fn deferred_files_show_waiting_stand_ins_cancel_cleanly_and_preserve_voice_metadata() {
    let today = jiff::civil::date(2026, 12, 16);
    let (mut app, mut receiver) = connected();
    app.date_clock = crate::dates::Clock::Fixed(today);
    app.on_tick();
    // Part A: big1 -> small1 (deferred) -> big2; verify `"◌ waiting"` stand-in and Del.
    app.on_files(vec![big("first.mp4"), small("mid.png"), big("last.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);

    let mid = waiting_stand_in(&app, 1).expect("deferred file should have a stand-in");
    assert_eq!(mid.sending_label(), "◌ waiting");
    assert_eq!(mid.date, Some(today));
    assert!(mid.body.contains("mid.png"), "{}", mid.body);

    // Select the waiting stand-in and press Del -> removed with toast; last.mp4 is
    // unblocked once first.mp4 settles (never stalls waiting for the cancelled send_id).
    let mid_idx = app
        .messages()
        .iter()
        .position(|m| m.local.is_some_and(|l| l.waiting && l.id == 1))
        .unwrap();
    app.timeline.selected = Some(mid_idx);
    assert!(app.selected_big_upload_running());
    app.perform(Action::Delete);
    assert!(waiting_stand_in(&app, 1).is_none());
    assert!(toast(&app).contains("upload cancelled"), "{}", toast(&app));
    // Finishing first.mp4 now starts last.mp4 directly without sending mid.png.
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let after = commands(&mut receiver);
    assert!(
        !after
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "cancelled deferred file must not be sent"
    );
    assert_eq!(starts(&after), [(2, 1, "!a".to_owned(), None, false, None)]);
    app.on_matrix(update(2, 1, BigUploadState::Sent));
    commands(&mut receiver);

    // Part B: deferred voice note survives `sweep()` and restores with VoiceNote metadata
    // intact if the worker later answers `FilesNotSent`.
    app.on_files(vec![big("lead.mp4")]);
    let scope = app.attach_scope().unwrap();
    let voice = crate::app::voice::VoiceNote::from_bytes(
        b"OggS-fake-voice".to_vec(),
        std::time::Duration::from_secs(4),
        vec![100, 400, 700],
    );
    app.attach.add_voice(scope, voice, 15);
    assert_eq!(app.attachments().len(), 2);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);

    // Voice metadata MUST still be in `attach.voices` after `sweep()`.
    assert_eq!(
        app.attach.voices.len(),
        1,
        "deferred voice note was dropped by sweep()"
    );
    let voice_stand_in = waiting_stand_in(&app, 2).expect("deferred voice stand-in");
    assert_eq!(voice_stand_in.sending_label(), "◌ waiting");
    assert!(
        voice_stand_in.body.starts_with("🎤 "),
        "{}",
        voice_stand_in.body
    );

    // Lead upload finishes -> voice note dispatches via SendFiles -> worker rejects.
    app.on_matrix(update(3, 1, BigUploadState::Sent));
    let sent = commands(&mut receiver);
    let voice_send_id = sent
        .iter()
        .find_map(|cmd| match cmd {
            MatrixCmd::SendFiles { send, files, .. } => {
                assert!(
                    files[0].voice.is_some(),
                    "voice metadata missing on dispatch"
                );
                Some(*send)
            }
            _ => None,
        })
        .expect("deferred voice note dispatched");
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: voice_send_id,
        reason: "offline".to_owned(),
    });
    assert_eq!(app.attachments().len(), 1);
    assert!(
        app.attach.voice(&app.attachments()[0]).is_some(),
        "restored voice note lost its VoiceNote metadata"
    );
}

/// Discriminates `uploads N4`: sending a batch whose tail spilled, followed immediately
/// by another small photo in the same scope, defers the later photo behind the spilled
/// upload so all 6 files land in exact order `1..6`.
#[test]
fn later_send_does_not_overtake_earlier_spilled_upload_in_same_scope() {
    let (mut app, mut receiver) = connected();
    // Send 1: 3 in-memory photos + 2 spilled photos (4, 5).
    app.on_files(vec![
        small("p1.jpg"),
        small("p2.jpg"),
        small("p3.jpg"),
        big("p4.jpg"),
        big("p5.jpg"),
    ]);
    key(&mut app, KeyCode::Enter);
    let s1 = commands(&mut receiver);
    let send1 = s1
        .iter()
        .find_map(|c| match c {
            MatrixCmd::SendFiles { send, files, .. } => {
                assert_eq!(files.len(), 3);
                Some(*send)
            }
            _ => None,
        })
        .expect("initial 3 small files sent");
    assert!(starts(&s1).is_empty());

    // Immediately attach and send a 6th small photo while p4 and p5 are still queued.
    app.on_files(vec![small("p6.jpg")]);
    key(&mut app, KeyCode::Enter);
    let s2 = commands(&mut receiver);
    assert!(
        !s2.iter().any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "p6.jpg overtook spilled p4/p5: {s2:?}"
    );
    assert!(waiting_stand_in(&app, 4).is_some());

    // Settle 1..3 -> p4 starts -> settles -> p5 starts -> settles -> p6 dispatches!
    app.on_matrix(MatrixEvent::FilesSent(send1));
    assert_eq!(
        starts(&commands(&mut receiver)),
        [(1, 1, "!a".to_owned(), None, false, None)]
    );
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let after_p4 = commands(&mut receiver);
    assert_eq!(
        starts(&after_p4),
        [(2, 1, "!a".to_owned(), None, false, None)]
    );
    assert!(
        !after_p4
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "p6 must wait for p5, not dispatch after p4"
    );
    app.on_matrix(update(2, 1, BigUploadState::Sent));
    let after_p5 = commands(&mut receiver);
    assert!(
        after_p5
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { files, .. } if files.len() == 1)),
        "p6 should dispatch right after p5 finishes: {after_p5:?}"
    );
}

/// Discriminates `R3-3`: Send 1 = `[V1 (Picked), p2 (in-memory), V3 (Picked)]`, then
/// while V1 uploads, Send 2 = `[V4 (Picked)]`. When V1 finishes, p2 dispatches and
/// V4 MUST wait for V3 (strictly FIFO per scope) rather than overtaking V3.
#[test]
fn later_send_picked_upload_does_not_overtake_earlier_send_blocked_picked_upload() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("v1.mp4"), small("p2.png"), big("v3.mp4")]);
    key(&mut app, KeyCode::Enter);
    let first_starts = starts(&commands(&mut receiver));
    assert_eq!(first_starts.len(), 1);
    let v1_id = first_starts[0].0;

    // While V1 uploads, send V4 in the same room.
    app.on_files(vec![big("v4.mp4")]);
    key(&mut app, KeyCode::Enter);
    assert!(starts(&commands(&mut receiver)).is_empty());

    // V1 completes -> p2 dispatches; V3 is waiting on p2, so V4 MUST NOT start yet!
    app.on_matrix(update(v1_id, 1, BigUploadState::Sent));
    let after_v1 = commands(&mut receiver);
    let p2_send = after_v1
        .iter()
        .find_map(|c| match c {
            MatrixCmd::SendFiles { send, .. } => Some(*send),
            _ => None,
        })
        .expect("p2 must dispatch after V1");
    assert!(
        starts(&after_v1).is_empty(),
        "R3-3: V4 must not start while earlier V3 in the same scope waits on p2"
    );

    // p2 finishes -> V3 starts BEFORE V4!
    app.on_matrix(MatrixEvent::FilesSent(p2_send));
    let after_p2 = starts(&commands(&mut receiver));
    assert_eq!(after_p2.len(), 1);
    let v3_id = after_p2[0].0;
    assert_eq!(v3_id, 2, "R3-3: V3 (id=2) must start before V4 (id=3)");

    // V3 finishes -> now V4 starts!
    app.on_matrix(update(v3_id, 1, BigUploadState::Sent));
    let after_v3 = starts(&commands(&mut receiver));
    assert_eq!(after_v3.len(), 1);
    assert_eq!(after_v3[0].0, 3, "V4 (id=3) starts after V3 finishes");
}

/// Discriminates `R3-4`: while V0 is uploading, Send 2 queues `[V1 (Picked), p2 (in-memory)]`.
/// Pressing `Del` on queued V1 must re-point p2 onto V0 (NO `SendFiles` emitted yet!) and
/// dispatch p2 only once V0 finishes `Sent`.
#[test]
fn cancelling_queued_upload_repoints_deferred_followers_to_earlier_running_upload() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("v0.mp4")]);
    key(&mut app, KeyCode::Enter);
    let v0_id = starts(&commands(&mut receiver))[0].0;

    // Send 2: V1 (queued behind V0) + p2 (deferred after V1). Nothing is sent yet;
    // both are only noted as waiting, p2 as it is held back, then V1.
    app.on_files(vec![big("v1.mp4"), small("p2.png")]);
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    let said: Vec<String> = sent.iter().map(|command| format!("{command:?}")).collect();
    assert_eq!(
        said,
        ["BigUpload(Waiting(1 files))", "BigUpload(Waiting(1 files))"]
    );
    assert_eq!(
        waiting_notes(&sent),
        [
            (WAITING_FILE + 1, Some("p2.png".to_owned())),
            (2, Some("v1.mp4".to_owned()))
        ]
    );

    // Select V1's queued stand-in and press Del.
    let v1_row = app.rooms[0]
        .messages
        .iter()
        .position(|m| {
            m.local
                == Some(crate::model::LocalUpload {
                    id: 2,
                    encrypting: false,
                    waiting: false,
                    reading: false,
                    unsure: false,
                })
        })
        .expect("queued V1 stand-in must be visible");
    app.timeline.selected = Some(v1_row);
    app.perform(Action::Delete);

    // R3-4: p2 MUST NOT flush ahead of still-active V0! V1 is no longer noted.
    let cmds_after_del = commands(&mut receiver);
    assert_eq!(waiting_notes(&cmds_after_del), [(2, None)]);
    assert!(
        !cmds_after_del
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "R3-4: cancelling queued V1 must not dispatch p2 ahead of active V0"
    );
    assert!(
        waiting_stand_in(&app, 1).is_some(),
        "p2 must remain visible as waiting behind V0"
    );

    // Once V0 finishes Sent, p2 finally dispatches!
    app.on_matrix(update(v0_id, 1, BigUploadState::Sent));
    let cmds_after_v0 = commands(&mut receiver);
    assert!(
        cmds_after_v0
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "p2 must dispatch once earlier running V0 finishes"
    );
}

/// Discriminates `R3-9` (`attach.rs:347`): `attach_files` includes deferred in-memory
/// upload bytes (`pending_browser_bytes()`) in the 32 MiB browser cap, refusing a new
/// 18 MiB attachment while an 18 MiB deferred file is waiting behind a running big upload.
#[test]
fn browser_attach_files_counts_deferred_in_memory_bytes_against_pending_cap() {
    let (mut app, mut receiver) = connected();
    app.set_platform(crate::platform::Platform::Browser);

    // Send `[big1 (Picked), small1 (18 MiB in-memory)]` -> `small1` sits in deferred.
    let eighteen_mib: std::sync::Arc<[u8]> = vec![0x42u8; 18 * 1024 * 1024].into();
    app.on_files(vec![
        big("big1.mp4"),
        Picked::Read(Source::Bytes {
            name: "deferred18.bin".to_owned(),
            mime: String::new(),
            data: std::sync::Arc::clone(&eighteen_mib),
            video: None,
            small: None,
        }),
    ]);
    key(&mut app, KeyCode::Enter);
    let big1_id = starts(&commands(&mut receiver))[0].0;
    assert_eq!(app.pending_browser_bytes(), 18 * 1024 * 1024);

    // Composer has 0 pending bytes, yet attaching another 18 MiB exceeds 32 MiB because
    // `attach_files` accounts for `pending_browser_bytes()` (which includes deferred).
    app.on_files(vec![Picked::Read(Source::Bytes {
        name: "second18.bin".to_owned(),
        mime: String::new(),
        data: std::sync::Arc::clone(&eighteen_mib),
        video: None,
        small: None,
    })]);
    assert_eq!(
        app.pending_browser_bytes(),
        18 * 1024 * 1024,
        "second 18 MiB file must be refused while 18 MiB is deferred (18+18 > 32 MiB)"
    );
    assert!(
        toast(&app).contains("Too many files waiting in memory"),
        "expected memory-limit toast, got {:?}",
        toast(&app)
    );

    // Once big1 finishes and the deferred send settles, the 18 MiB file attaches cleanly.
    app.on_matrix(update(big1_id, 1, BigUploadState::Sent));
    let send_id = commands(&mut receiver)
        .iter()
        .find_map(|c| match c {
            MatrixCmd::SendFiles { send, .. } => Some(*send),
            _ => None,
        })
        .expect("deferred18 dispatched");
    app.on_matrix(MatrixEvent::FilesSent(send_id));
    assert_eq!(app.pending_browser_bytes(), 0);
    app.on_files(vec![Picked::Read(Source::Bytes {
        name: "second18.bin".to_owned(),
        mime: String::new(),
        data: eighteen_mib,
        video: None,
        small: None,
    })]);
    assert_eq!(app.pending_browser_bytes(), 18 * 1024 * 1024);
}

/// A later send's big upload in the same room waits behind an earlier send's deferred
/// in-memory run until that deferred send settles (`FilesSent` or `FilesNotSent`),
/// preserving message order across separate sends.
#[test]
fn later_send_picked_upload_waits_for_earlier_send_deferred_in_memory_run() {
    for settle_ok in [true, false] {
        let (mut app, mut receiver) = connected();
        // Send 1: V1 (spilled) + p2 (in-memory, deferred behind V1).
        app.on_files(vec![big("v1.mp4"), small("p2.png")]);
        key(&mut app, KeyCode::Enter);
        let first_starts = starts(&commands(&mut receiver));
        assert_eq!(first_starts.len(), 1);
        let v1_id = first_starts[0].0;

        // Send 2 while V1 uploads: V4 (spilled) must chain behind deferred p2.
        app.on_files(vec![big("v4.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert!(starts(&commands(&mut receiver)).is_empty());

        // V1 finishes -> p2 dispatches as SendFiles, and V4 MUST NOT start yet.
        app.on_matrix(update(v1_id, 1, BigUploadState::Sent));
        let after_v1 = commands(&mut receiver);
        let p2_send = after_v1
            .iter()
            .find_map(|c| match c {
                MatrixCmd::SendFiles { send, .. } => Some(*send),
                _ => None,
            })
            .expect("deferred p2 must dispatch when V1 finishes");
        assert!(
            starts(&after_v1).is_empty(),
            "V4 must wait until deferred p2 settles before starting"
        );

        // Once p2 settles (either sent or failed), V4 starts.
        if settle_ok {
            app.on_matrix(MatrixEvent::FilesSent(p2_send));
        } else {
            app.on_matrix(MatrixEvent::FilesNotSent {
                send: p2_send,
                reason: "offline".to_owned(),
            });
        }
        let after_p2 = starts(&commands(&mut receiver));
        assert_eq!(after_p2.len(), 1, "V4 must start once deferred p2 settles");
        assert_eq!(after_p2[0].0, 2);
    }
}
