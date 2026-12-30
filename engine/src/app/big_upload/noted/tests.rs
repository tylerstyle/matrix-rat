use tokio::sync::mpsc::UnboundedReceiver;

use super::WAITING_FILE;
use crate::action::Action;
use crate::app::App;
use crate::app::big_upload::Phase;
use crate::app::big_upload::tests::{
    big, commands, connected, file_sends, key, small, toast, type_text, update, waiting_notes,
};
use crate::images::human_size;
use crate::input::KeyCode;
use crate::matrix::{BigUploadCmd, BigUploadState, Interrupted, MatrixCmd, MatrixEvent};

/// Uploads and files that wait their turn behind another upload are noted in the
/// worker as under way, so that a page closed (or killed) before they go has them
/// told at the next start, like an upload cut off; once they go on, or are taken
/// off, or their room is gone, the note goes. The upload that starts is noted by the
/// worker itself. One command for the files of a send: a paused tab's worker holds
/// only a few. Before, only the upload that ran was noted: those waiting behind it
/// were lost without a word.
#[test]
fn files_waiting_their_turn_are_noted_until_they_go_on() {
    let (mut app, mut receiver) = connected();
    let waiting = |name: &str| Some(name.to_owned());
    let worker_notes = |sent: &[MatrixCmd]| {
        sent.iter()
            .filter(|c| {
                matches!(
                    c,
                    MatrixCmd::BigUpload(
                        BigUploadCmd::Waiting { .. } | BigUploadCmd::Forget { .. }
                    )
                )
            })
            .count()
    };
    app.on_files(vec![big("v0.mp4")]);
    key(&mut app, KeyCode::Enter);
    assert!(waiting_notes(&commands(&mut receiver)).is_empty());
    app.on_files(vec![big("v1.mp4"), small("p2.png"), small("p2b.png")]);
    key(&mut app, KeyCode::Enter);
    let sent = commands(&mut receiver);
    assert_eq!(
        waiting_notes(&sent),
        [
            (WAITING_FILE + 1, waiting("p2.png")),
            (WAITING_FILE + 2, waiting("p2b.png")),
            (2, waiting("v1.mp4"))
        ]
    );
    assert_eq!(worker_notes(&sent), 2);
    app.on_files(vec![small("p3.png")]);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        waiting_notes(&commands(&mut receiver)),
        [(WAITING_FILE + 3, waiting("p3.png"))]
    );

    // Taken off: the queued upload, and a waiting file.
    let shown = |app: &App, waits: bool, id: u64| {
        app.messages()
            .iter()
            .position(|m| m.local.is_some_and(|l| l.waiting == waits && l.id == id))
            .expect("its stand-in")
    };
    app.timeline.selected = Some(shown(&app, false, 2));
    app.perform(Action::Delete);
    assert_eq!(waiting_notes(&commands(&mut receiver)), [(2, None)]);
    app.timeline.selected = Some(shown(&app, true, 3));
    app.perform(Action::Delete);
    assert_eq!(
        waiting_notes(&commands(&mut receiver)),
        [(WAITING_FILE + 3, None)]
    );

    // Gone on: p2 and p2b, once v0 (which they now wait behind) is in the send queue.
    // They stay noted until the send queue holds them too (before, they were
    // forgotten as they went to the worker, which may take a while to read them):
    // the worker is told which notes are theirs, and forgets each as its file gets
    // there. Nothing is left for the app to say once it answers (before, it said so
    // then, too late where the session had ended first).
    app.on_matrix(update(1, 1, BigUploadState::Sent));
    let sent = commands(&mut receiver);
    assert!(waiting_notes(&sent).is_empty());
    let sends = file_sends(&sent);
    assert_eq!(sends.len(), 1);
    let noted: Vec<&Vec<u64>> = sent
        .iter()
        .filter_map(|command| match command {
            MatrixCmd::SendFiles { noted, .. } => Some(noted),
            _ => None,
        })
        .collect();
    assert_eq!(noted, [&vec![WAITING_FILE + 1, WAITING_FILE + 2]]);
    app.on_matrix(MatrixEvent::FilesSent(sends[0]));
    let sent = commands(&mut receiver);
    assert!(waiting_notes(&sent).is_empty());
    assert_eq!(worker_notes(&sent), 0);

    // Their room gone: waiting files are forgotten with it.
    app.on_files(vec![big("v4.mp4")]);
    key(&mut app, KeyCode::Enter);
    app.on_files(vec![small("p5.png")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.forget_big_uploads("!a");
    assert_eq!(
        waiting_notes(&commands(&mut receiver)),
        [(WAITING_FILE + 4, None)]
    );
}

/// Big uploads a closed or killed page cut off are told at the next start, by
/// name, size and room, once the rooms are listed; and only once.
#[test]
fn uploads_a_closed_page_cut_off_are_told_at_the_next_start() {
    let (mut app, mut receiver) = connected();
    app.rooms.clear();
    let cut_off = |name: &str| Interrupted {
        room_id: "!film".to_owned(),
        name: name.to_owned(),
        size: 3 * 1024 * 1024 * 1024,
        waiting: false,
        maybe_sent: false,
    };
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut_off("holiday.mp4")],
        more: 0,
    });
    // No rooms yet: it waits for them, and the worker keeps them.
    assert_eq!(toast(&app), "");
    assert!(
        !commands(&mut receiver)
            .iter()
            .any(|command| matches!(command, MatrixCmd::BigUpload(_)))
    );
    let mut listed = crate::matrix::RoomSummary {
        encrypted: false,
        id: "!film".to_owned(),
        name: "Film night".to_owned(),
        category: crate::matrix::RoomCategory::Room,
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
        call_participants: 0,
        lineage: Default::default(),
    };
    app.on_matrix(MatrixEvent::Rooms(vec![listed.clone()]));
    assert_eq!(
        toast(&app),
        format!(
            "An upload did not finish and was not sent: holiday.mp4 ({}) in Film night. \
             Attach it again",
            human_size(3 * 1024 * 1024 * 1024)
        )
    );
    // Told: the worker keeps them no longer.
    let told: Vec<String> = commands(&mut receiver)
        .iter()
        .filter(|command| matches!(command, MatrixCmd::BigUpload(_)))
        .map(|command| format!("{command:?}"))
        .collect();
    assert_eq!(told, ["BigUpload(Told)"]);
    // Told once.
    app.toast = None;
    listed.unread = true;
    app.on_matrix(MatrixEvent::Rooms(vec![listed]));
    assert_eq!(toast(&app), "");

    // Several: how many, and the first.
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut_off("one.mp4"), cut_off("two.mp4")],
        more: 0,
    });
    assert!(
        toast(&app).starts_with("2 uploads did not finish and were not sent, one.mp4 ("),
        "{}",
        toast(&app)
    );

    // More than were noted: all of them are counted, the first named.
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut_off("one.mp4"), cut_off("two.mp4")],
        more: 5,
    });
    assert!(
        toast(&app).starts_with(
            "7 files were not sent (uploads cut off, or waiting their turn), one.mp4 ("
        ),
        "{}",
        toast(&app)
    );
    // Only counted, none named.
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: Vec::new(),
        more: 3,
    });
    assert_eq!(
        toast(&app),
        "3 files were not sent (uploads cut off, or waiting their turn). Attach them again"
    );
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: Vec::new(),
        more: 1,
    });
    assert_eq!(
        toast(&app),
        "A file was not sent (an upload cut off, or waiting its turn). Attach it again"
    );
}

/// On resume after a pause, what the app says of big uploads is said again in full:
/// the worker may have dropped it (it holds only so many commands while paused).
/// Uploads and files waiting are noted again, only what the app still has stays
/// noted, and a cancel not answered yet is asked again. Before, a dropped note,
/// forget or cancel was never made up: a file was lost without a word, or told as
/// not sent although it was, and a cancelled upload went on.
#[test]
fn on_resume_the_big_uploads_are_told_again_in_full() {
    let (mut app, mut receiver) = connected();
    // A page without big uploads says nothing more on resume.
    app.resume_sync();
    let said: Vec<String> = commands(&mut receiver)
        .iter()
        .map(|command| format!("{command:?}"))
        .collect();
    assert_eq!(said, ["ResumeSync"]);

    // Three big films: the first runs (and is cancelled, the answer still to
    // come), the others wait.
    app.on_files(vec![big("one.mp4"), big("two.mp4"), big("three.mp4")]);
    key(&mut app, KeyCode::Enter);
    let _ = commands(&mut receiver);
    app.big_uploads.list[0].phase = Phase::Cancelling;
    app.resume_sync();
    let sent = commands(&mut receiver);
    let said: Vec<String> = sent.iter().map(|command| format!("{command:?}")).collect();
    assert_eq!(
        said,
        [
            "ResumeSync",
            "BigUpload(Waiting(2 files))",
            "BigUpload(Keep(3 files))",
            "BigUpload(Cancel(upload 1))"
        ]
    );
    assert_eq!(
        waiting_notes(&sent),
        [
            (2, Some("two.mp4".to_owned())),
            (3, Some("three.mp4".to_owned()))
        ]
    );
}

/// Once the uploads a page cut off are told of, every resume says so to the worker
/// again, in case the word was dropped while it was paused: they are told once. Not
/// before they are told of, and not after a logout. Before, a word dropped while the
/// worker was paused was never said again, and the next start told them again.
#[test]
fn the_word_that_uploads_cut_off_were_told_of_is_said_again_on_resume() {
    let (mut app, mut receiver) = connected();
    let said = |receiver: &mut UnboundedReceiver<MatrixCmd>| -> Vec<String> {
        commands(receiver)
            .iter()
            .map(|command| format!("{command:?}"))
            .collect()
    };
    let cut = vec![Interrupted {
        room_id: "!a".to_owned(),
        name: "film.mp4".to_owned(),
        size: 5,
        waiting: false,
        maybe_sent: false,
    }];
    // No rooms to name yet: not told, and nothing to say on resume.
    let rooms = std::mem::take(&mut app.rooms);
    app.on_big_uploads_interrupted(cut.clone(), 0);
    app.resume_sync();
    assert_eq!(said(&mut receiver), ["ResumeSync"]);
    app.rooms = rooms;
    app.tell_interrupted_uploads();
    assert_eq!(said(&mut receiver), ["BigUpload(Told)"]);
    app.resume_sync();
    assert_eq!(said(&mut receiver), ["ResumeSync", "BigUpload(Told)"]);
    app.resume_sync();
    assert_eq!(said(&mut receiver), ["ResumeSync", "BigUpload(Told)"]);
    // A new start found more: not said until they are told of.
    let rooms = std::mem::take(&mut app.rooms);
    app.on_big_uploads_interrupted(cut, 0);
    app.resume_sync();
    assert_eq!(said(&mut receiver), ["ResumeSync"]);
    app.rooms = rooms;
    app.tell_interrupted_uploads();
    assert_eq!(said(&mut receiver), ["BigUpload(Told)"]);
    // A logout: what was told belongs to the session that ended.
    app.big_uploads.clear();
    app.resume_sync();
    assert_eq!(said(&mut receiver), ["ResumeSync"]);
}

/// Told at the next start: of one whose message was being handed to the send queue as the page
/// closed, it is not said that it was not sent.
#[test]
fn a_big_file_that_may_have_been_sent_is_told_so_at_the_next_start() {
    let (mut app, mut receiver) = connected();
    // (Somebody writes: a window would take the next key.)
    type_text(&mut app, "hello");
    let cut = |name: &str, maybe_sent: bool| Interrupted {
        room_id: "!a".to_owned(),
        name: name.to_owned(),
        size: 5,
        waiting: false,
        maybe_sent,
    };
    let film = format!(
        "It is not known whether film.mp4 ({}) in Alpha was sent. Look before you attach it \
         again",
        human_size(5)
    );
    commands(&mut receiver);
    app.on_big_uploads_interrupted(vec![cut("film.mp4", true)], 0);
    assert_eq!(app.tell_later, [film.as_str()]);
    let told = |command: &MatrixCmd| matches!(command, MatrixCmd::BigUpload(BigUploadCmd::Told));
    assert!(commands(&mut receiver).iter().any(told));

    app.tell_later.clear();
    app.on_big_uploads_interrupted(vec![cut("film.mp4", true), cut("two.mp4", false)], 0);
    assert_eq!(app.tell_later, [film.as_str()]);
    assert!(
        toast(&app).starts_with("An upload did not finish and was not sent: two.mp4 ("),
        "{}",
        toast(&app)
    );
}

/// A file that was still waiting its turn when the page closed never started: it is
/// told as a file not sent, not as an upload that did not finish; several as files,
/// and a mix as both. Before, each was told as an upload cut off.
#[test]
fn a_file_that_waited_its_turn_is_told_as_not_sent() {
    let (mut app, _commands) = connected();
    let cut = |name: &str, waiting: bool| Interrupted {
        room_id: "!a".to_owned(),
        name: name.to_owned(),
        size: 5,
        waiting,
        maybe_sent: false,
    };
    app.on_big_uploads_interrupted(vec![cut("photo.png", true)], 0);
    assert_eq!(
        toast(&app),
        format!(
            "A file waiting to be sent was not sent: photo.png ({}) in Alpha. Attach it again",
            human_size(5)
        )
    );
    app.on_big_uploads_interrupted(vec![cut("one.png", true), cut("two.png", true)], 0);
    assert!(
        toast(&app).starts_with("2 files waiting to be sent were not sent, one.png ("),
        "{}",
        toast(&app)
    );
    app.on_big_uploads_interrupted(vec![cut("film.mp4", false), cut("two.png", true)], 0);
    assert!(
        toast(&app).starts_with(
            "2 files were not sent (uploads cut off, or waiting their turn), film.mp4 ("
        ),
        "{}",
        toast(&app)
    );
    app.on_big_uploads_interrupted(vec![cut("film.mp4", false)], 0);
    assert!(
        toast(&app).starts_with("An upload did not finish and was not sent: film.mp4 ("),
        "{}",
        toast(&app)
    );
}
