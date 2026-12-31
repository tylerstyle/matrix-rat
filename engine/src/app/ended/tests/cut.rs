//! The files that a send left behind, which only the status line tells of: whoever has read that need
//! not hear it again after the session, and whoever could not has to.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;

/// So many files go to the worker, as one send.
fn sends(app: &mut App, files: usize) -> u64 {
    for _ in 0..files {
        app.puts_a_file_in_the_box(HERE);
    }
    app.perform(Action::Send);
    app.attach.last_send()
}

/// The worker has sent the first file of `send`, and could not send the others.
fn is_cut(app: &mut App, send: u64) {
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send,
        from: 1,
        reason: "Could not send".into(),
    });
}

/// The session ends: so many files count.
fn files_lost(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
    to_note(commands);
    ends(app, true);
    to_note(commands).iter().map(|(files, ..)| files).sum()
}

/// Two of three files stay behind, and the session ends: before a frame has shown that, while it is
/// on the screen, and once it is gone again.
#[test]
fn files_that_a_cut_send_left_behind_count_until_somebody_could_read_of_them() {
    let _clock = GivenClock::start();
    for unsure in [false, true] {
        for (drawn, gone, files) in [
            (false, false, 2),
            (false, true, 2),
            (true, false, 2),
            (true, true, 0),
        ] {
            let (mut app, mut commands) = logged_in();
            let send = sends(&mut app, 3);
            match unsure {
                true => app.on_matrix(MatrixEvent::FilesUnsure { send, from: 1 }),
                false => is_cut(&mut app, send),
            }
            if drawn {
                app.is_seen();
            }
            if gone {
                app.toast = None;
            }
            assert_eq!(
                files_lost(&mut app, &mut commands),
                files,
                "unsure: {unsure}, drawn: {drawn}, gone: {gone}"
            );
        }
    }
}

/// Right before a session ends the worker answers whatever is under way, all at once: each answer
/// takes the words of the one before from the status line. What was not on the screen by then
/// counts, and what was does not.
#[test]
fn what_the_next_answer_takes_from_the_status_line_counts_unless_it_was_read() {
    let _clock = GivenClock::start();
    type Next = fn(&mut App);
    let files: Next = |app| {
        let send = app.attach.last_send();
        let reason = "Could not send".to_owned();
        app.on_matrix(MatrixEvent::FilesNotSent { send, reason });
    };
    let text: Next = |app| {
        app.composer.set_text("and this");
        app.perform(Action::Send);
        let reason = "Could not send".to_owned();
        let send = app.drafts.last_send();
        app.on_matrix(MatrixEvent::TextNotSent { send, reason });
    };
    let action: Next =
        |app| app.on_matrix(MatrixEvent::ActionFailed("Could not do that".to_owned()));
    // (The two files of the send that did not go at all are in the message box again.)
    for (what, next, back) in [
        ("files", files, 1),
        ("a text", text, 0),
        ("else", action, 0),
    ] {
        for (read, lost) in [(false, 2), (true, 0)] {
            let (mut app, mut commands) = logged_in();
            let send = sends(&mut app, 3);
            if back > 0 {
                sends(&mut app, back);
            }
            is_cut(&mut app, send);
            let said = |app: &App| app.toast.as_ref().map(|(text, _)| text.clone());
            let words = said(&app);
            assert!(words.is_some());
            if read {
                app.is_seen();
            }
            next(&mut app);
            assert_ne!(said(&app), words, "{what}: it says something else");
            app.is_seen();
            let files = files_lost(&mut app, &mut commands);
            assert_eq!(files, lost + back, "{what}, read: {read}");
        }
    }
}

/// Several sends left files behind, and only the last words were ever on the screen.
#[test]
fn what_several_cut_sends_left_behind_counts_together() {
    let _clock = GivenClock::start();
    for (read, files) in [(false, 1 + 3 + 2), (true, 1 + 3)] {
        let (mut app, mut commands) = logged_in();
        let all = [2, 4, 3].map(|files| sends(&mut app, files));
        for send in all {
            is_cut(&mut app, send);
        }
        if read {
            app.is_seen();
            app.toast = None;
        }
        assert_eq!(files_lost(&mut app, &mut commands), files, "read: {read}");
        // It belongs to the session that has ended, and not to the next one.
        app.on_matrix(MatrixEvent::DraftsKept {
            user_id: ME.into(),
            places: Vec::new(),
            noted: true,
        });
        logs_in(&mut app, ME);
        assert_eq!(files_lost(&mut app, &mut commands), 0, "read: {read}");
    }
}

/// On a small screen the window that is open may be above the status line. What nobody could see
/// counts as if it had not been drawn.
#[test]
fn words_under_a_window_were_not_on_the_screen() {
    let _clock = GivenClock::start();
    let mut covered = 0;
    for size in [(100, 30), (80, 24), (41, 12), (41, 4), (41, 3), (41, 2)] {
        for help in [false, true] {
            let (mut app, mut commands) = logged_in();
            app.screen = ratatui::layout::Rect::new(0, 0, size.0, size.1);
            let send = sends(&mut app, 3);
            is_cut(&mut app, send);
            app.help_open = help;
            let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
            let drawn = terminal.draw(|frame| crate::ui::draw(frame, &mut app));
            let cells = drawn.unwrap().buffer.content();
            let screen: String = cells.iter().map(|cell| cell.symbol()).collect();
            let there = screen.contains("Could not send: 2 of 3");
            covered += usize::from(!there);
            app.toast = None;
            let files = if there { 0 } else { 2 };
            assert_eq!(
                files_lost(&mut app, &mut commands),
                files,
                "{size:?}, {help}"
            );
        }
    }
    assert!(covered > 0, "nothing was above the line at any size");
}

/// Whoever leaves a room was told what goes with it, and nothing is said of its files. They do not
/// count because something else happens to be on the status line.
#[test]
fn files_of_a_room_that_was_left_are_nothing_to_tell() {
    let (mut app, mut commands) = logged_in();
    let send = sends(&mut app, 3);
    app.rooms.retain(|room| room.id != HERE);
    app.show_toast("Something else");
    is_cut(&mut app, send);
    let said = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert_eq!(said, Some("Something else"), "it stays");
    assert_eq!(files_lost(&mut app, &mut commands), 0);
}
