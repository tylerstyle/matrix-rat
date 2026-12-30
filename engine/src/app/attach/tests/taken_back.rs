//! The user presses Del on a file that is with the worker: it is out, or its message is deleted, or the
//! user hears that it was too late. (The key is dealt with in `app/big_upload/cancel.rs`.)

use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    behind, connected, names, now_has, number, passes, screen, send_files, sent, stand_ins, toast,
    told_of,
};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::attach::answers::TOO_LATE_TO_TAKE_OUT;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::time::given::GivenClock;
use crate::upload::tests::Scratch;

/// A file can be taken back from the first send on, until the worker writes it into the send
/// queue.
#[test]
fn a_file_of_the_first_send_is_taken_back() {
    let scratch = Scratch::new("app-first-taken-back");
    for taken in [true, false] {
        let clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
        passes(&mut app, &clock, 1_100);
        assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
        app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
        let (said, caption) = if taken {
            let said = "one.txt: upload cancelled, nothing was sent: \
                        the text is back in the composer";
            (said, "a caption")
        } else {
            (TOO_LATE_TO_TAKE_OUT, "")
        };
        assert_eq!(toast(&app), said);
        assert_eq!(app.composer.text(), caption);
        assert_eq!(behind(&app).len(), usize::from(!taken));
        assert_eq!(app.attach.handed.contains_key(&send), !taken);
    }
}

/// The user presses Del on the only file of a message as the worker has just written it into
/// the send queue. The word on that, and the one that all is sent, come first. The user hears
/// all the same that it goes, on a phone, too.
#[test]
fn a_file_that_went_as_it_was_taken_back_is_told_of() {
    let scratch = Scratch::new("app-just-went");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
    app.a_second_passes();
    assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
    told_of(&mut app, send, 0, None);
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
    let shown = screen(&mut app, 41, 20).replace('"', " ");
    let lines: Vec<&str> = shown.lines().collect();
    let last = lines[lines.len() - 2..].join(" ");
    let last = last.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(last.contains(TOO_LATE_TO_TAKE_OUT), "{last}");
    // It is told once, though the worker answers Del as well: not after the next Del, which
    // cancels the message.
    app.toast = None;
    assert_eq!(deletes(&mut app, &mut commands, 0), []);
    assert!(behind(&app).is_empty());
    let taken = false;
    app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
    assert!(app.toast.is_none());
}

/// The connection is just made anew: what the worker is asked to do would be lost. So nothing
/// goes from the chat as if it were cancelled, and the user hears why.
#[test]
fn no_file_is_cancelled_while_the_worker_is_away() {
    let scratch = Scratch::new("app-cancel-away");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
    app.a_second_passes();
    told_of(&mut app, send, 0, None);
    let shown: Vec<String> = behind(&app).into_iter().map(str::to_owned).collect();
    app.session_restarting = true;
    for at in 0..2 {
        app.toast = None;
        while commands.try_recv().is_ok() {}
        assert_eq!(deletes(&mut app, &mut commands, at), []);
        let said = "Not connected; cannot cancel the upload right now";
        assert_eq!(toast(&app), said);
        assert_eq!(behind(&app), shown);
    }
    app.session_restarting = false;
    assert_eq!(deletes(&mut app, &mut commands, 1), [(send, 1)]);
}

/// Del is pressed on a file, and the room is gone from the list and there again before the
/// worker answers: that is no news of a file that anybody sees.
#[test]
fn nothing_is_said_of_a_file_whose_room_went_meanwhile() {
    let scratch = Scratch::new("app-room-went");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt"], "");
    app.a_second_passes();
    assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
    app.forget_big_uploads("!a");
    app.toast = None;
    let taken = false;
    app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
    assert!(app.toast.is_none());
}

/// In the send queue it is a message on its way, though the chat has not got that yet: Del
/// cancels it as one, and the caption, which went with it, is not shown with the next.
#[test]
fn a_file_that_just_went_is_cancelled_as_a_message() {
    let scratch = Scratch::new("app-went-cancelled");
    let (mut app, mut commands) = connected();
    let files = ["one.txt", "two.txt"];
    let send = send_files(&mut app, &scratch, &files, "both");
    app.a_second_passes();
    told_of(&mut app, send, 0, None);
    assert_eq!(behind(&app), ["📎 one.txt · 5 B\nboth", "📎 two.txt · 5 B"]);
    while commands.try_recv().is_ok() {}
    app.timeline.selected = Some(app.messages().len() - 2);
    app.perform(Action::Focus(Pane::Timeline));
    app.perform(Action::Delete);
    let asked: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    let is_it = |command: &MatrixCmd| {
        matches!(command, MatrixCmd::Redact { room_id, item, .. }
            if room_id == "!a" && *item == number(send, 0))
    };
    assert!(asked.iter().any(is_it));
    let asks_the_worker = |command: &MatrixCmd| matches!(command, MatrixCmd::TakeFileOut { .. });
    assert!(!asked.iter().any(asks_the_worker));
    assert_eq!(behind(&app), ["📎 two.txt · 5 B"]);
    assert!(app.composer.is_empty() && app.toast.is_none());
    // The other goes on.
    assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 1)]);
}

/// The user presses Del, and the file comes back into the composer by itself in the same
/// moment: that is what the user hears, and no more.
#[test]
fn a_file_that_comes_back_as_it_is_taken_out_is_told_of_once() {
    let scratch = Scratch::new("app-back-as-taken");
    for whole in [true, false] {
        let (mut app, mut commands) = connected();
        let files = ["one.txt", "two.txt"];
        let send = send_files(&mut app, &scratch, &files, "both");
        app.a_second_passes();
        let at = usize::from(!whole);
        assert_eq!(deletes(&mut app, &mut commands, at), [(send, at)]);
        let reason = "it does not exist";
        if whole {
            app.on_matrix(MatrixEvent::FilesNotSent {
                send,
                reason: reason.to_owned(),
            });
        } else {
            told_of(&mut app, send, 0, None);
            told_of(&mut app, send, 1, Some(reason));
        }
        let said = toast(&app).to_owned();
        assert!(said.contains(reason), "{said}");
        let taken = false;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
        assert_eq!(toast(&app), said);
    }
}

/// Del on the stand-in at `at` of those shown: what the worker is asked to take out.
fn deletes(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    at: usize,
) -> Vec<(u64, usize)> {
    let messages = app.messages().iter().enumerate();
    let mut stand_ins = messages.filter(|(_, message)| message.local.is_some());
    app.timeline.selected = Some(stand_ins.nth(at).unwrap().0);
    app.perform(Action::Focus(Pane::Timeline));
    app.perform(Action::Delete);
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::TakeFileOut { send, at } => Some((send, at)),
            _ => None,
        })
        .collect()
}

/// Whether a file that is with the worker is being written into the send queue, only the worker
/// knows. The app asks it, and does what it says: a file that is out is gone, another stays.
#[test]
fn a_file_with_the_worker_is_taken_out_if_the_worker_says_so() {
    let scratch = Scratch::new("app-taken-out");
    let (mut app, mut commands) = connected();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
    }
    let files = ["one.txt", "two.txt", "three.txt"];
    let send = send_files(&mut app, &scratch, &files, "all\nof them");
    assert_eq!(sent(&mut commands).len(), 5);
    app.a_second_passes();
    let shown = |app: &App| -> Vec<String> {
        let shown = stand_ins(app).into_iter().map(|(body, _)| body);
        shown.filter(|body| !body.contains("clip-")).collect()
    };
    let all = shown(&app);
    assert_eq!(all.len(), 3);
    app.timeline.selected = Some(app.messages().len() - 1);
    app.perform(Action::Focus(Pane::Timeline));
    let facts = crate::menu::MessageFacts {
        connected: true,
        ..Default::default()
    };
    let last = app.messages().last().unwrap();
    let items = crate::menu::message_items(last, facts, &app.keymap);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].label, "Cancel upload");
    let hints = screen(&mut app, 120, 24);
    assert!(hints.contains("cancel upload"), "{hints}");

    let taken_out = |app: &mut App, at, taken| {
        let send = app.attach.last_send();
        app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
    };
    // It is being written by now. (Before it are those of the first four.)
    assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
    assert_eq!(shown(&app), all, "the worker has not answered yet");
    taken_out(&mut app, 0, false);
    assert_eq!(shown(&app), all);
    assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
    // It was not, and the caption goes with the next.
    app.toast = None;
    for _ in 0..2 {
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
    }
    taken_out(&mut app, 0, true);
    let said = "one.txt: upload cancelled, nothing was sent";
    assert_eq!(toast(&app), said);
    taken_out(&mut app, 0, false);
    assert_eq!(toast(&app), said, "the second Del says nothing of its own");
    let left = ["📎 two.txt · 5 B\nall\nof them", "📎 three.txt · 5 B"];
    assert_eq!(shown(&app), left);
    assert!(app.composer.is_empty());
    // One that went by the time the worker hears of it.
    assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 1)]);
    told_of(&mut app, send, 1, None);
    assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
    now_has(&mut app, &[(number(send, 1), "two.txt")]);
    app.toast = None;
    taken_out(&mut app, 1, false);
    assert!(app.toast.is_none());
    // The caption went with it.
    assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 2)]);
    taken_out(&mut app, 2, true);
    assert!(shown(&app).is_empty() && app.composer.is_empty());
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(toast(&app), "three.txt: upload cancelled, nothing was sent");
    assert!(names(&app).is_empty() && app.composer.is_empty());
    assert!(!app.attach.handed.contains_key(&send));

    // The session ended at the same moment as the last one was taken out: what the worker
    // says of the rest is of no file that is left.
    let send = send_files(&mut app, &scratch, &["four.txt", "five.txt"], "");
    told_of(&mut app, send, 0, None);
    taken_out(&mut app, 1, true);
    app.toast = None;
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send,
        from: 1,
        reason: "The connection stopped".to_owned(),
    });
    assert!(app.toast.is_none());
    assert!(names(&app).is_empty());
}

/// The user leaves the room before the worker answers Del, or the session ends: nobody is told
/// of the file any more, and nothing of it is kept.
#[test]
fn a_file_taken_out_is_not_told_of_once_its_room_is_gone() {
    let scratch = Scratch::new("app-taken-out-gone");
    for (ended, taken) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut app, mut commands) = connected();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
        }
        let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
        app.a_second_passes();
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
        if ended {
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        } else {
            app.rooms.retain(|room| room.id != "!a");
        }
        app.toast = None;
        let at = 0;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
        assert_eq!(toast(&app), "", "{ended} {taken}");
        let stays = !ended && !taken;
        assert_eq!(app.attach.handed.contains_key(&send), stays);
        let caption = crate::app::drafts::Hand::Files(send);
        assert_eq!(app.drafts.is_out(caption), stays, "{ended} {taken}");
    }
}
