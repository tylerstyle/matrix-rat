//! What went with a session is told late, or its notice cannot be shown before the next one ends,
//! too: until it was on the screen nothing of it is forgotten, and from then on it is not said again.

use super::*;

/// How a session ends: for good, until the user logs in again, or as its profile cannot be opened.
const ENDS: [(&str, fn(&mut App)); 3] = [
    ("for good", |app| ends(app, true)),
    ("until a login", |app| ends(app, false)),
    ("blocked", is_blocked),
];

/// A file waits in a message box and a message is being changed, as a session ends whose store
/// notes nothing.
fn leaves_a_file_and_a_change(app: &mut App) {
    app.puts_a_file_in_the_box(HERE);
    app.edit_message(0);
    app.composer.set_text("as it is to be");
    is_blocked(app);
}

/// The app would tell it now. Something else keeps it from the screen, which is drawn all the same.
fn would_be_told(app: &mut App, clock: &GivenClock) {
    clock.pass(TOLD_BY_THE_STORE);
    for _ in 0..3 {
        app.on_tick();
        app.is_seen();
    }
}

const BOTH: &str = "Still waiting when the session ended, and not sent: 2 files, 1 change.";

/// Another window is open for as long as the session lasts. What was not told in it is told after
/// the next one, together with what went with this one, and then never again.
#[test]
fn what_a_window_kept_from_the_screen_is_told_after_the_next_session() {
    let clock = GivenClock::start();
    for (how, ends_so) in ENDS {
        let (mut app, mut commands) = logged_in();
        leaves_a_file_and_a_change(&mut app);
        logs_in(&mut app, ME);
        app.help_open = true;
        would_be_told(&mut app, &clock);
        assert!(app.modal.is_none(), "{how}: the help is open");
        app.puts_a_file_in_the_box(HERE);
        to_note(&mut commands);
        ends_so(&mut app);
        let asked: &[Counts] = match how {
            "blocked" => &[],
            _ => &[(2, 0, 1)],
        };
        assert_eq!(to_note(&mut commands), asked, "{how}");
        app.help_open = false;
        logs_in(&mut app, ME);
        let told = is_told(&mut app, &clock, &mut commands);
        assert_eq!(told, (BOTH.to_owned(), false), "{how}");

        // It was on the screen, so it is over, also if the session ends while it still is.
        ends_so(&mut app);
        assert!(to_note(&mut commands).is_empty(), "{how}: it was read");
        logs_in(&mut app, ME);
        let told = is_told(&mut app, &clock, &mut commands);
        assert_eq!(told.0, "", "{how}: once");
    }
}

/// The worker has something to tell as well, and the names of its rooms are waited for: the session
/// ends before they come. The worker says its part again, for nobody has told it that it was read.
#[test]
fn what_waits_for_the_names_of_rooms_is_told_after_the_next_session() {
    let clock = GivenClock::start();
    for (how, ends_so) in ENDS {
        let (mut app, mut commands) = logged_in();
        leaves_a_file_and_a_change(&mut app);
        let waited = || {
            MatrixEvent::Waited(Waited {
                rooms: vec![("!unlisted".to_owned(), 1)],
                ..Waited::default()
            })
        };
        logs_in(&mut app, ME);
        app.on_matrix(waited());
        app.on_tick();
        app.is_seen();
        assert!(app.modal.is_none(), "{how}: the room has no name yet");
        app.puts_a_file_in_the_box(HERE);
        ends_so(&mut app);
        logs_in(&mut app, ME);
        app.on_matrix(waited());
        clock.pass(Duration::from_secs(10));
        to_note(&mut commands);
        let told = is_told(&mut app, &clock, &mut commands);
        let words = "A message was still waiting when the session ended: it is back as a draft in \
                     1 room. Not sent: 2 files, 1 change.";
        assert_eq!(told, (words.to_owned(), true), "{how}");
    }
}

/// The worker stops while the notice waits for its turn, and the next one says the same: it is one
/// notice, with what only the app knows in it.
#[test]
fn a_worker_that_starts_again_makes_no_second_notice() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = logged_in();
    leaves_a_file_and_a_change(&mut app);
    logs_in(&mut app, ME);
    app.help_open = true;
    for votes in [1, 2] {
        app.on_matrix(MatrixEvent::Waited(Waited {
            unsent: Unsent {
                votes,
                ..Unsent::default()
            },
            ..Waited::default()
        }));
        app.on_tick();
        app.is_seen();
    }
    app.help_open = false;
    let told = is_told(&mut app, &clock, &mut commands);
    let words = "Still waiting when the session ended, and not sent: 1 file, 1 change, 2 votes.";
    assert_eq!(told, (words.to_owned(), true));
    app.modal = None;
    assert_eq!(is_told(&mut app, &clock, &mut commands).0, "", "once");
}
