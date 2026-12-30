use crate::action::Action;
use crate::app::App;
use crate::app::big_upload::tests::{
    big, cancels, commands, connected, key, label, remote, small, stand_in, starts, timeline,
    toast, type_text, update,
};
use crate::files::Picked;
use crate::input::KeyCode;
use crate::matrix::{BigUploadState, MatrixCmd, MatrixEvent};
use crate::model::LocalUpload;

/// Enter with a big file waiting starts its upload on its own, around the send
/// queue: the caption goes with it, it shows at the end of the conversation as
/// "encrypting…" (an encrypted room), then "uploading 45%", and once its message is
/// in the queue its stand-in goes.
#[test]
fn a_big_file_goes_its_own_way_and_shows_how_far_it_is() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.on_files(vec![big("holiday.mp4")]);
    assert_eq!(app.attachments().len(), 1, "{}", toast(&app));
    type_text(&mut app, "our holiday");
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    assert_eq!(starts(&sent), [(1, 1, "!a".to_owned(), None, true, None)]);
    assert!(
        !sent
            .iter()
            .any(|command| matches!(command, MatrixCmd::SendFiles { .. })),
        "nothing for the send queue"
    );
    assert!(app.attachments().is_empty());
    assert!(app.composer.is_empty());
    assert!(app.sends_out(), "leaving the page now would lose it");

    let last = app.messages().last().unwrap();
    assert_eq!(
        last.local,
        Some(LocalUpload {
            id: 1,
            encrypting: true,
            waiting: false,
            reading: false,
            unsure: false,
        })
    );
    // As the timeline shows a video of ours (its icon is two cells wide).
    assert!(last.own, "{last:?}");
    assert!(
        last.body.starts_with("🎞  holiday.mp4 · 1.0 kB"),
        "{}",
        last.body
    );
    assert!(last.body.ends_with("\nour holiday"), "{}", last.body);
    assert_eq!(label(&app, 1), "◌ encrypting…");

    app.on_matrix(update(1, 1, BigUploadState::Encrypting));
    app.on_matrix(update(
        1,
        1,
        BigUploadState::Uploading {
            sent: 45,
            total: 100,
        },
    ));
    assert_eq!(label(&app, 1), "◌ uploading 45%");
    // The status line's bar counts it.
    assert!(matches!(
        app.upload_progress(),
        Some((crate::app::UploadBar::Percent(45), Some(0)))
    ));
    // Messages coming meanwhile keep it at the end.
    timeline(&mut app, vec![remote("one"), remote("two")]);
    assert_eq!(app.messages().len(), 3);
    assert_eq!(app.messages()[2].local.map(|local| local.id), Some(1));

    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert!(stand_in(&app, 1).is_none());
    assert!(!app.sends_out());
    assert!(app.upload_progress().is_none());
}

/// The session, or the worker, ended as the message about a big file was being handed to the
/// send queue: neither that it was sent nor that it was not is true.
#[test]
fn a_big_file_that_may_have_been_sent_says_so() {
    const UNSURE: &str = "It is not known whether this was sent. Look before you send it again";
    let with_a_film = || {
        let (mut app, receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("film.mp4")]);
        type_text(&mut app, "our film");
        key(&mut app, KeyCode::Enter);
        (app, receiver)
    };
    // The session ended; the worker crashed and starts again by itself, or does not.
    for crash in [None, Some(true), Some(false)] {
        let answer = |app: &mut App| {
            if crash.is_some() {
                app.on_matrix(MatrixEvent::WorkerCrashing);
            }
            app.on_matrix(update(1, 1, BigUploadState::Unsure));
            if let Some(restarts) = crash {
                app.on_worker_crashed(restarts);
                let said = "It is not known whether your last message was sent: look before \
                            you send it again";
                assert!(toast(app).ends_with(said), "{crash:?}: {}", toast(app));
            }
        };
        let (mut app, _receiver) = with_a_film();
        answer(&mut app);
        assert_eq!(label(&app, 1), format!("✕ {UNSURE}"));
        assert!(!app.sends_out(), "the page can be left");

        // The user cancelled it in that moment.
        let (mut app, _receiver) = with_a_film();
        assert!(app.drop_big_upload_at(1));
        answer(&mut app);
        assert!(app.big_uploads.list.is_empty());
        assert_eq!(app.composer.text(), "our film");
        if crash.is_none() {
            let said = "It is not known whether film.mp4 was sent. Look before you send it again";
            assert!(toast(&app).starts_with(said), "{}", toast(&app));
        }
    }

    // It can be tried again, or put away.
    let (mut app, mut receiver) = with_a_film();
    app.on_matrix(update(1, 1, BigUploadState::Unsure));
    commands(&mut receiver);
    assert!(app.retry_big_upload_at(1));
    assert_eq!(starts(&commands(&mut receiver)).len(), 1);
    app.on_matrix(update(1, 2, BigUploadState::Unsure));
    assert!(app.drop_big_upload_at(1));
    assert!(stand_in(&app, 1).is_none());
    assert_eq!(app.composer.text(), "our film");
    assert!(toast(&app).starts_with(UNSURE), "{}", toast(&app));
}

/// In a room that is not encrypted, small files go through the send queue first with
/// the caption, and big uploads follow one at a time in pick order once the send
/// queue confirms the preceding files (`H3-1`, `H3-2`).
#[test]
fn small_files_go_through_the_send_queue_and_big_ones_around_it() {
    let (mut app, mut receiver) = connected();
    app.show_room(1);
    commands(&mut receiver);
    app.on_files(vec![small("notes.txt"), big("film.mp4"), big("other.mp4")]);
    assert_eq!(app.attachments().len(), 3, "{}", toast(&app));
    type_text(&mut app, "look");
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    let queued = sent
        .iter()
        .find_map(|command| match command {
            MatrixCmd::SendFiles {
                send,
                files,
                caption,
                ..
            } => Some((*send, files.len(), caption.is_some())),
            _ => None,
        })
        .expect("the small file for the send queue");
    assert_eq!(queued, (1, 1, true));
    // Neither big upload starts until the preceding small file is handed to the send queue.
    assert!(starts(&sent).is_empty());
    assert_eq!(label(&app, 1), "◌ sending");
    assert_eq!(label(&app, 2), "◌ sending");

    app.on_matrix(MatrixEvent::FilesSent(1));
    let sent = commands(&mut receiver);
    assert_eq!(starts(&sent), [(1, 1, "!b".to_owned(), None, false, None)]);
    assert_eq!(label(&app, 1), "◌ uploading 0%");
    assert_eq!(label(&app, 2), "◌ sending");

    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let sent = commands(&mut receiver);
    assert_eq!(starts(&sent), [(2, 1, "!b".to_owned(), None, false, None)]);
    assert_eq!(label(&app, 2), "◌ uploading 0%");
}

/// Files sent before a big one, whose send stopped part-way (the session ended once
/// the first was in the send queue): that send is settled, and the big file waiting
/// behind it starts. Before, it waited for an answer that had come already.
#[test]
fn a_big_upload_behind_files_whose_send_stopped_part_way_starts() {
    let (mut app, mut receiver) = connected();
    app.show_room(1);
    commands(&mut receiver);
    app.on_files(vec![small("notes.txt"), small("more.txt"), big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    assert!(starts(&sent).is_empty());
    let send = sent
        .iter()
        .find_map(|command| match command {
            MatrixCmd::SendFiles { send, .. } => Some(*send),
            _ => None,
        })
        .expect("the small files for the send queue");
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send,
        from: 1,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert_eq!(
        starts(&commands(&mut receiver)),
        [(1, 1, "!b".to_owned(), None, false, None)]
    );
}

#[test]
fn ten_picked_uploads_run_one_at_a_time_in_pick_order() {
    let (mut app, mut receiver) = connected();
    let files: Vec<Picked> = (1..=10)
        .map(|n| big(&format!("photo-{n:02}.jpg")))
        .collect();
    app.on_files(files);
    assert_eq!(app.attachments().len(), 10, "{}", toast(&app));
    key(&mut app, KeyCode::Enter);

    // Only the very first Picked file starts immediately; the other 9 stay queued.
    let initial = commands(&mut receiver);
    assert_eq!(
        starts(&initial),
        [(1, 1, "!a".to_owned(), None, false, None)]
    );
    for id in 2..=10u64 {
        assert!(stand_in(&app, id).is_some(), "missing stand-in for {id}");
    }

    // Finishing each upload starts exactly the next one in pick order.
    for id in 1..=9u64 {
        app.on_matrix(update(id, 1, BigUploadState::Sent));
        let next = commands(&mut receiver);
        assert_eq!(
            starts(&next),
            [(id + 1, 1, "!a".to_owned(), None, false, None)],
            "upload {} should start right after upload {id}",
            id + 1
        );
    }
    app.on_matrix(update(10, 1, BigUploadState::Sent));
    assert!(starts(&commands(&mut receiver)).is_empty());
    assert!(!app.big_uploads.running());
}

/// A reply goes with the big file when it is the first; text written while it
/// uploads goes out at once.
#[test]
fn text_written_meanwhile_goes_out_at_once() {
    let (mut app, mut receiver) = connected();
    timeline(&mut app, vec![remote("one")]);
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    assert_eq!(
        starts(&sent),
        [(1, 1, "!a".to_owned(), None, false, Some("$one".to_owned()))]
    );
    type_text(&mut app, "it is on its way");
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    assert!(
        sent.iter()
            .any(|command| matches!(command, MatrixCmd::Send { .. })),
        "{sent:?}"
    );
    assert!(stand_in(&app, 1).is_some());
}

/// Covers all remaining queue exits (`uploads N7`):
/// (a) Del on a `Queued` stand-in;
/// (b) `Failed` and room-gone starting the next upload;
/// (c) `forget_big_uploads` starting another room's queued upload;
/// (d) deferred send dispatched on failure or cancel, and dropped when room is gone;
/// (e) deferred send's `FilesNotSent` unblocking the `Picked` file after it.
#[test]
fn big_upload_queue_exits_unblock_next_uploads_and_deferred_sends() {
    // (a) Del on a Queued stand-in removes it cleanly without sending Cancel to worker.
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("a1.mp4"), big("a2.mp4"), big("a3.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    let q2_idx = app
        .messages()
        .iter()
        .position(|m| m.local.is_some_and(|l| !l.waiting && l.id == 2))
        .unwrap();
    app.timeline.selected = Some(q2_idx);
    app.perform(Action::Delete);
    assert!(cancels(&commands(&mut receiver)).is_empty());
    assert!(stand_in(&app, 2).is_none());
    assert!(toast(&app).contains("upload cancelled"));
    // Finishing a1 starts a3 (skipping deleted a2).
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert_eq!(
        starts(&commands(&mut receiver)),
        [(3, 1, "!a".to_owned(), None, false, None)]
    );
    app.on_matrix(update(3, 1, BigUploadState::Sent));
    commands(&mut receiver);

    // (b) Failed upload starts the next queued upload; room-gone failure drops stand-in
    //     and starts the next room's upload.
    app.on_files(vec![big("f1.mp4"), big("f2.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_matrix(update(4, 1, BigUploadState::Failed("network".into())));
    assert_eq!(
        starts(&commands(&mut receiver)),
        [(5, 1, "!a".to_owned(), None, false, None)]
    );
    // Queue an upload in !b while f2 in !a is active, then remove !a and fail f2.
    app.show_room(1);
    commands(&mut receiver);
    app.on_files(vec![big("b1.mp4")]);
    key(&mut app, KeyCode::Enter);
    assert!(starts(&commands(&mut receiver)).is_empty());
    app.rooms.retain(|r| r.id != "!a");
    app.on_matrix(update(5, 1, BigUploadState::Failed("gone".into())));
    assert_eq!(
        starts(&commands(&mut receiver)),
        [(6, 1, "!b".to_owned(), None, false, None)]
    );

    // (c) `forget_big_uploads` on active room starts another room's queued upload.
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("ra.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.show_room(1);
    commands(&mut receiver);
    app.on_files(vec![big("rb.mp4")]);
    key(&mut app, KeyCode::Enter);
    assert!(starts(&commands(&mut receiver)).is_empty());
    app.forget_big_uploads("!a");
    let after_forget = commands(&mut receiver);
    assert_eq!(cancels(&after_forget), [1]);
    assert_eq!(
        starts(&after_forget),
        [(2, 1, "!b".to_owned(), None, false, None)]
    );

    // (d) Deferred send dispatched on Failure AND on Cancelled, and dropped when room is gone.
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("d1.mp4"), small("d1-after.txt")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_matrix(update(1, 1, BigUploadState::Failed("err".into())));
    assert!(
        commands(&mut receiver)
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "deferred send must dispatch when preceding upload fails"
    );

    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("c1.mp4"), small("c1-after.txt")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    commands(&mut receiver);
    app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: false }));
    assert!(
        commands(&mut receiver)
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "deferred send must dispatch when preceding upload cancel completes"
    );

    // Room gone before dispatch: deferred send is dropped (no SendFiles emitted).
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("g1.mp4"), small("g1-after.txt")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.rooms.retain(|r| r.id != "!a");
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    assert!(
        !commands(&mut receiver)
            .iter()
            .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
        "deferred send must be dropped when its room is gone"
    );

    // (e) Deferred send's `FilesNotSent` still unblocks the `Picked` file queued after it.
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("e1.mp4"), small("e2.txt"), big("e3.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let send_id = commands(&mut receiver)
        .iter()
        .find_map(|c| match c {
            MatrixCmd::SendFiles { send, .. } => Some(*send),
            _ => None,
        })
        .expect("e2 dispatched");
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: send_id,
        reason: "disk".to_owned(),
    });
    assert_eq!(
        starts(&commands(&mut receiver)),
        [(2, 1, "!a".to_owned(), None, false, None)],
        "FilesNotSent on deferred send must unblock subsequent Picked upload"
    );
}
