//! Files that are with the worker, as their conversation shows them: from when, and until the message
//! itself is there. (What shows them is in `app/big_upload/with_worker.rs`.)

use super::{
    behind, connected, key, names, now_has, number, passes, remote, screen, send_files, sent,
    stand_ins, told_of, type_text,
};
use crate::app::App;
use crate::input::KeyCode;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{ItemRef, Message};
use crate::time::given::GivenClock;
use crate::upload::tests::Scratch;

/// A small picture is in the chat before anybody misses it. What takes longer than a second
/// is shown, from the first send on: each file until the conversation has the message itself,
/// so that it is there once at every moment. A refused one goes back to the composer.
#[test]
fn a_file_is_shown_as_on_its_way_once_that_takes_longer_than_a_second() {
    let scratch = Scratch::new("app-long-files");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    let files = ["one.txt", "two.txt", "three.txt"];
    let send = send_files(&mut app, &scratch, &files, "all of them");
    for millis in [0, 500, 400] {
        passes(&mut app, &clock, millis);
        assert!(behind(&app).is_empty());
    }
    assert!(!screen(&mut app, 80, 24).contains("◌ sending"));
    passes(&mut app, &clock, 200);
    let shown = [
        "📎 one.txt · 5 B\nall of them",
        "📎 two.txt · 5 B",
        "📎 three.txt · 5 B",
    ];
    assert_eq!(behind(&app), shown);
    assert!(
        stand_ins(&app)
            .iter()
            .all(|(_, label)| label == "◌ sending")
    );
    let on_screen = screen(&mut app, 80, 24);
    assert!(on_screen.contains("◌ sending"), "{on_screen}");
    // It stays there until the conversation has the message, and the selection goes on to that.
    app.timeline.selected = Some(2);
    told_of(&mut app, send, 0, None);
    assert_eq!(behind(&app), shown);
    now_has(&mut app, &[]);
    assert_eq!(behind(&app), shown);
    let one = (number(send, 0), "one.txt");
    now_has(&mut app, std::slice::from_ref(&one));
    assert_eq!(behind(&app), ["one.txt", shown[1], shown[2]]);
    assert_eq!(app.timeline.selected, Some(2));
    // The list may be first.
    now_has(&mut app, &[one.clone(), (number(send, 1), "two.txt")]);
    told_of(&mut app, send, 1, None);
    assert_eq!(behind(&app), ["one.txt", "two.txt", shown[2]]);
    told_of(&mut app, send, 2, Some("three.txt does not exist"));
    assert_eq!(behind(&app), ["one.txt", "two.txt"]);
    assert_eq!(names(&app), ["three.txt"]);
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(behind(&app), ["one.txt", "two.txt"]);
    assert!(!app.big_uploads.shows_deferred());
}

/// Nothing flickers: what is in the send queue within the second never has a stand-in, also
/// while others of the same send are still read.
#[test]
fn a_file_that_goes_within_a_second_has_no_stand_in() {
    let scratch = Scratch::new("app-quick-files");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    let quick = send_files(&mut app, &scratch, &["quick.txt"], "");
    let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
    passes(&mut app, &clock, 900);
    told_of(&mut app, quick, 0, None);
    app.on_matrix(MatrixEvent::FilesSent(quick));
    told_of(&mut app, send, 0, None);
    passes(&mut app, &clock, 200);
    assert_eq!(behind(&app), ["📎 two.txt · 5 B"]);
    // Nobody would hear of what is in a send any more.
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert!(behind(&app).is_empty());
}

/// The whole send is answered right behind its last file, before the conversation has the
/// message: the stand-in waits for that all the same, but not for ever.
#[test]
fn the_last_stand_in_of_a_send_stays_until_the_message_is_there() {
    let scratch = Scratch::new("app-last-stand-in");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    for comes in [true, false] {
        let send = send_files(&mut app, &scratch, &["one.txt"], "");
        passes(&mut app, &clock, 1_100);
        told_of(&mut app, send, 0, None);
        app.on_matrix(MatrixEvent::FilesSent(send));
        passes(&mut app, &clock, 250);
        assert_eq!(behind(&app), ["📎 one.txt · 5 B"]);
        if comes {
            now_has(&mut app, &[(number(send, 0), "one.txt")]);
            assert_eq!(behind(&app), ["one.txt"]);
            now_has(&mut app, &[]);
        } else {
            passes(&mut app, &clock, 2_000);
        }
        assert!(behind(&app).is_empty());
    }
}

/// The server has the message before the conversation shows it, and that shows it by what the
/// server calls it. The app hears of that before the message is there or after it, and before
/// the message is said to be in the send queue or after it. No other message takes the place of
/// a stand-in: neither older ones of ours that are loaded meanwhile, nor what we write after it.
#[test]
fn a_message_that_is_sent_already_takes_its_stand_ins_place() {
    let scratch = Scratch::new("app-sent-already");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
    passes(&mut app, &clock, 1_100);
    told_of(&mut app, send, 0, None);
    told_of(&mut app, send, 1, None);
    let shown = ["📎 one.txt · 5 B", "📎 two.txt · 5 B"];
    let ours = |n: u64, body: &str| Message {
        own: true,
        ..remote(&format!("ours {n}"), body)
    };
    let list = |app: &mut App, older: &[Message], newer: &[Message]| {
        let mut messages = older.to_vec();
        messages.extend([remote("one", "first"), remote("two", "second")]);
        messages.extend_from_slice(newer);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: app.room_id().unwrap(),
            generation: app.generation,
            messages,
            reached_start: true,
            detached: None,
        });
    };
    let older = [ours(1, "one.txt"), ours(2, "two.txt")];
    list(&mut app, &older, &[]);
    let text = ours(3, "a text");
    list(&mut app, &older, std::slice::from_ref(&text));
    let all = ["one.txt", "two.txt", "first", "second", "a text"];
    let bodies = |app: &App| -> Vec<String> {
        let messages = app.messages().iter();
        messages.map(|message| message.body.clone()).collect()
    };
    assert_eq!(bodies(&app), [&all[..], &shown[..]].concat());
    // The second is there, and then the app hears that it is that one.
    let its_number = |at: usize| format!("{send}-{at}");
    let went = |app: &mut App, number: String, event_id: &str| {
        let event_id = event_id.to_owned();
        app.on_matrix(MatrixEvent::MessageWent { number, event_id });
    };
    let newer = [text, ours(4, "two.txt")];
    list(&mut app, &older, &newer);
    assert_eq!(bodies(&app).len(), 8);
    let found = (its_number(1), "$ours 4".to_owned());
    app.on_matrix(MatrixEvent::MessagesFound(vec![found]));
    let there = [&all[..], &["two.txt", shown[0]]].concat();
    assert_eq!(bodies(&app), there);
    // The first went, and is there a moment later.
    went(&mut app, its_number(0), "$ours 5");
    assert_eq!(bodies(&app), there);
    let newer = [&newer[..], &[ours(5, "one.txt")]].concat();
    list(&mut app, &older, &newer);
    let there = [&all[..], &["two.txt", "one.txt"]].concat();
    assert_eq!(bodies(&app), there);
    // This one went before the app heard that it was in the send queue.
    let send = send_files(&mut app, &scratch, &["one.txt"], "");
    app.a_second_passes();
    let newer = [&newer[..], &[ours(6, "one.txt")]].concat();
    went(&mut app, format!("{send}-0"), "$ours 6");
    list(&mut app, &older, &newer);
    assert_eq!(bodies(&app).len(), 9);
    told_of(&mut app, send, 0, None);
    assert_eq!(bodies(&app), [&there[..], &["one.txt"]].concat());
}

/// What is written after a file is in the conversation after it, as it goes out.
#[test]
fn a_text_written_after_a_file_stands_below_it() {
    let scratch = Scratch::new("app-text-below");
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt"], "");
    type_text(&mut app, "after it");
    app.on_event(key(KeyCode::Enter));
    let order: Vec<&str> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::SendFiles { .. } => Some("file"),
            MatrixCmd::Send { .. } => Some("text"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["file", "text"]);
    passes(&mut app, &clock, 1_100);
    assert_eq!(behind(&app), ["📎 one.txt · 5 B"]);
    told_of(&mut app, send, 0, None);
    let text = (ItemRef::Transaction("text".to_owned()), "after it");
    now_has(&mut app, &[(number(send, 0), "one.txt"), text]);
    assert_eq!(behind(&app), ["one.txt", "after it"]);
}

/// The second goes on while another conversation is open, and what is on its way is shown
/// only where it goes.
#[test]
fn a_file_on_its_way_is_shown_in_its_own_conversation() {
    let scratch = Scratch::new("app-other-room");
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let of_room = send_files(&mut app, &scratch, &["room.txt"], "");
    app.open_thread(0);
    let of_thread = send_files(&mut app, &scratch, &["thread.txt"], "");
    assert_eq!(sent(&mut commands).len(), 2);
    app.close_thread();
    app.open_room(1);
    passes(&mut app, &clock, 1_100);
    assert!(stand_ins(&app).is_empty());
    app.open_room(0);
    let shown =
        |app: &App| -> Vec<String> { stand_ins(app).into_iter().map(|(body, _)| body).collect() };
    assert_eq!(shown(&app), ["📎 room.txt · 5 B"]);
    app.open_thread(0);
    assert_eq!(shown(&app), ["📎 thread.txt · 5 B"]);
    // Each goes where it is open or not.
    told_of(&mut app, of_room, 0, Some("room.txt does not exist"));
    assert_eq!(shown(&app), ["📎 thread.txt · 5 B"]);
    told_of(&mut app, of_thread, 0, Some("thread.txt does not exist"));
    assert!(shown(&app).is_empty());
    app.close_thread();
    assert!(shown(&app).is_empty());
}

/// A room is left while a send to it is not read yet: it is shown no more, and those of
/// other rooms are.
#[test]
fn a_send_that_is_not_read_yet_is_not_shown_once_its_room_is_gone() {
    let scratch = Scratch::new("app-fifth-room-gone");
    let (mut app, _commands) = connected();
    app.open_room(1);
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    app.open_room(0);
    send_files(&mut app, &scratch, &["alpha.txt"], "");
    app.a_second_passes();
    assert_eq!(stand_ins(&app).len(), 1);
    app.open_room(1);
    send_files(&mut app, &scratch, &["beta.txt"], "");
    app.a_second_passes();
    app.forget_big_uploads("!a");
    assert_eq!(stand_ins(&app).len(), 5);
    app.open_room(0);
    app.show_big_uploads();
    assert!(stand_ins(&app).is_empty());
}
