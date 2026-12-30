use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::app::voice::VoiceNote;
use crate::child::Ran;
use crate::clipboard::{self, Done, Tool};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::manage::{NewPopup, Stage};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::modal::Modal;
use crate::model::{ItemRef, Message, Room, RoomKind};
use crate::time::given::GivenClock;
use crate::ui::hit::HitId;
use crate::upload::tests::Scratch;
use crate::verify::GUARD;

const ONE_PICTURE: &str =
    "A pasted picture is not sent yet. Quit again to leave anyway: it would be lost.";

/// With two rooms, the first one open, and a worker that nobody listens to.
fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let mut alpha = Room::new("!a", "Alpha", RoomKind::Room);
    alpha.messages = vec![Message {
        id: "one".into(),
        item: Some(ItemRef::Event("$one".into())),
        sender: "ann".into(),
        body: "first".into(),
        ..Message::default()
    }];
    app.rooms = vec![alpha, Room::new("!b", "Beta", RoomKind::Room)];
    app.active = 0;
    app.set_focus(Pane::Composer);
    (app, commands)
}

/// A picture from the clipboard goes into the message box that is shown.
fn pastes(app: &mut App, dir: &Path) {
    let mut png = Vec::new();
    crate::images::demo_picture(64, 48)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    app.request_paste_with(vec![Tool::WlPaste]);
    let request = app.take_paste_request().expect("a request");
    let clipboard = |argv: &[&str], _| match argv.contains(&"--list-types") {
        true => Ran::well(b"image/png\n"),
        false => Ran::well(png.clone()),
    };
    let result = clipboard::paste_from(&request, dir, clipboard);
    let id = request.id;
    app.finish_paste(Done { id, result });
}

fn records(app: &mut App) {
    let long = Duration::from_secs(3);
    let voice = VoiceNote::from_bytes(b"OggS".to_vec(), long, vec![100, 1024]);
    app.attach.add_voice(("!b".into(), None), voice, 4);
}

fn begins_a_message(app: &mut App) {
    let mut popup = NewPopup::new(Stage::Direct);
    popup.user.set("@bob:example.org");
    popup.message.set("see you");
    app.modal = Some(Modal::New(Box::new(popup)));
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, modifiers)));
}

fn ctrl_q(app: &mut App) {
    press(app, KeyCode::Char('q'), KeyModifiers::CONTROL);
}

fn draw(app: &mut App, columns: u16, rows: u16) -> String {
    app.screen = Rect::new(0, 0, columns, rows);
    let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    let rows = terminal.backend().buffer().content().chunks(columns.into());
    let rows = rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
    // (Words of a notice on two rows stand one after the other.)
    let rows: Vec<String> = rows.map(|row| row.trim().to_owned()).collect();
    rows.join(" ")
}

fn said(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text)
}

/// The picture is ours, and goes with the app: so it is asked about wherever it waits. A file of
/// the user's stays where it was.
#[test]
fn a_pasted_picture_is_asked_about_wherever_it_waits_and_a_file_is_not() {
    let clock = GivenClock::start();
    type Waits = fn(&mut App, &Path);
    let two = "2 pasted pictures are not sent yet. Quit again to leave anyway: they would be lost.";
    let asks: [(&str, Waits, &str); 6] = [
        ("here", |app, dir| pastes(app, dir), ONE_PICTURE),
        (
            "in another room",
            |app, dir| {
                app.open_room(1);
                pastes(app, dir);
                app.open_room(0);
                assert!(app.attachments().is_empty());
            },
            ONE_PICTURE,
        ),
        (
            "in a thread that is closed",
            |app, dir| {
                app.open_thread(0);
                pastes(app, dir);
                app.close_thread();
                assert!(app.attachments().is_empty());
            },
            ONE_PICTURE,
        ),
        (
            "beside a reply",
            |app, dir| {
                app.compose_mode = crate::app::ComposeMode::Reply(0);
                app.composer.set_text("look");
                pastes(app, dir);
            },
            ONE_PICTURE,
        ),
        (
            "on its way to the worker",
            |app, dir| {
                pastes(app, dir);
                press(app, KeyCode::Enter, KeyModifiers::NONE);
                assert!(app.attachments().is_empty() && app.attach.sends_out());
            },
            ONE_PICTURE,
        ),
        (
            "in two chats",
            |app, dir| {
                pastes(app, dir);
                app.open_room(1);
                pastes(app, dir);
            },
            two,
        ),
    ];
    for (n, (wherever, waits, question)) in asks.into_iter().enumerate() {
        let dir = Scratch::new(&format!("quit-asks-{n}"));
        let (mut app, _commands) = connected();
        waits(&mut app, &dir.0);
        clock.pass(GUARD);
        ctrl_q(&mut app);
        assert!(!app.should_quit(), "{wherever}");
        assert_eq!(said(&app), question, "{wherever}");
        clock.pass(GUARD);
        ctrl_q(&mut app);
        assert!(app.should_quit(), "{wherever}: asked twice");
    }

    let goes: [(&str, Waits); 3] = [
        ("a file of the user's", |app, dir| {
            let path = dir.join("cat.png");
            std::fs::write(&path, b"a picture").unwrap();
            assert_eq!(
                app.attach_files(vec![crate::upload::check(&path).unwrap()]),
                1
            );
        }),
        ("one that was taken out again", |app, dir| {
            pastes(app, dir);
            press(app, KeyCode::Char('c'), KeyModifiers::CONTROL);
            assert!(app.attachments().is_empty());
        }),
        ("one that was sent", |app, dir| {
            pastes(app, dir);
            press(app, KeyCode::Enter, KeyModifiers::NONE);
            app.on_matrix(MatrixEvent::FilesSent(app.attach.last_send()));
        }),
    ];
    for (n, (what, waits)) in goes.into_iter().enumerate() {
        let dir = Scratch::new(&format!("quit-goes-{n}"));
        let (mut app, _commands) = connected();
        waits(&mut app, &dir.0);
        clock.pass(GUARD);
        ctrl_q(&mut app);
        assert!(app.should_quit(), "{what}: {}", said(&app));
    }
}

/// Not one after the other. Only what came after the question is asked about anew, with the rest.
#[test]
fn one_question_names_all_that_would_be_lost() {
    let clock = GivenClock::start();
    let dir = Scratch::new("quit-all");
    let (mut app, _commands) = connected();
    let asks = |app: &mut App, question: &str| {
        clock.pass(GUARD);
        app.perform(Action::Quit);
        assert_eq!(said(app), question);
        assert!(!app.should_quit());
    };
    pastes(&mut app, &dir.0);
    records(&mut app);
    asks(
        &mut app,
        "You would lose a voice message and a pasted picture. Quit again to leave anyway.",
    );
    pastes(&mut app, &dir.0);
    begins_a_message(&mut app);
    asks(
        &mut app,
        "You would lose a voice message, 2 pasted pictures and the message you began. Quit \
         again to leave anyway.",
    );
    app.devices.recovery_request = Some(1);
    asks(
        &mut app,
        "You would lose the recovery key that is being made, a voice message, 2 pasted \
         pictures and the message you began. Quit again to leave anyway.",
    );
    // Less than was named needs no other question.
    app.devices.recovery_request = None;
    clock.pass(GUARD);
    app.perform(Action::Quit);
    assert!(app.should_quit());
}

#[test]
fn an_answer_that_comes_too_late_is_none() {
    let clock = GivenClock::start();
    let dir = Scratch::new("quit-late");
    let (mut app, _commands) = connected();
    pastes(&mut app, &dir.0);
    for _ in 0..2 {
        app.toast = None;
        app.perform(Action::Quit);
        assert!(!app.should_quit());
        assert_eq!(said(&app), ONE_PICTURE);
        clock.pass(LEAVE_AGAIN);
    }
}

/// Whatever the user quits with asks; only a signal and a window that closes do not.
#[test]
fn every_way_to_quit_asks_about_a_picture() {
    type Way = fn(&mut App);
    let ways: [(&str, Way); 5] = [
        ("the key", ctrl_q),
        ("the key, over the help", |app| {
            app.help_open = true;
            ctrl_q(app);
        }),
        ("the action", |app| app.perform(Action::Quit)),
        ("the palette", |app| {
            finds_quit(app);
            press(app, KeyCode::Enter, KeyModifiers::NONE);
        }),
        ("a click in the palette", |app| {
            finds_quit(app);
            let entry = app.hits.rect_of(HitId::Palette(0)).expect("it is listed");
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: entry.x + 1,
                row: entry.y,
                modifiers: KeyModifiers::NONE,
            }));
        }),
    ];
    let clock = GivenClock::start();
    for (n, (way, quits)) in ways.into_iter().enumerate() {
        let dir = Scratch::new(&format!("quit-ways-{n}"));
        let (mut app, _commands) = connected();
        pastes(&mut app, &dir.0);
        app.on_tick();
        clock.pass(GUARD * 2);
        quits(&mut app);
        assert!(!app.should_quit(), "{way}");
        assert_eq!(said(&app), ONE_PICTURE, "{way}");
    }

    let dir = Scratch::new("quit-signal");
    let (mut app, _commands) = connected();
    pastes(&mut app, &dir.0);
    app.quit();
    assert!(app.should_quit());
}

/// "Quit" is typed into the palette, and is what Enter runs.
fn finds_quit(app: &mut App) {
    app.perform(Action::OpenPalette);
    for c in "quit".chars() {
        press(app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    app.after_a_pause();
    app.clicks_apart();
    let shown = draw(app, 80, 24);
    assert!(shown.contains("Quit"), "{shown}");
}

#[test]
fn ctrl_q_that_is_held_down_does_not_throw_a_picture_away() {
    let dir = Scratch::new("quit-held");
    crate::app::again::ctrl_q_that_is_held_down_does_not_quit(|| {
        let (mut app, _commands) = connected();
        pastes(&mut app, &dir.0);
        app
    });
}

/// Whatever would be lost is named whole, with what to do about it: in 80x24 and in a window half
/// as wide.
#[test]
fn the_question_fits_a_narrow_window() {
    let _clock = GivenClock::start();
    let mut cut = Vec::new();
    for key in [None, Some(Key::First), Some(Key::New)] {
        for (voice, recording) in [(0, false), (1, false), (1, true), (12, false)] {
            for pictures in [0, 1, 12] {
                for message in [false, true] {
                    let lost = Lost {
                        key,
                        voice,
                        recording,
                        pictures,
                        message,
                    };
                    for (columns, rows) in [(80, 24), (41, 12)] {
                        let fits = |text: &str| {
                            crate::ui::notice_fits(Rect::new(0, 0, columns, rows), text)
                        };
                        match lost.question(fits) {
                            None => assert_eq!(lost, Lost::default()),
                            Some(question) if fits(&question) => {}
                            Some(question) => cut.push((columns, question)),
                        }
                    }
                }
            }
        }
    }
    assert!(cut.is_empty(), "{cut:#?}");

    // And it is on the screen as it was measured.
    for (columns, rows, question) in [
        (
            80,
            24,
            "You would lose the recovery key that is being made, a voice message and 2 pasted \
             pictures. Quit again to leave anyway.",
        ),
        (
            41,
            12,
            "Quit again to leave. Lost: new key, voice message, 2 pictures",
        ),
    ] {
        let dir = Scratch::new(&format!("quit-fits-{columns}"));
        let (mut app, _commands) = connected();
        pastes(&mut app, &dir.0);
        pastes(&mut app, &dir.0);
        records(&mut app);
        app.devices.recovery_request = Some(1);
        draw(&mut app, columns, rows);
        app.perform(Action::Quit);
        let shown = draw(&mut app, columns, rows);
        assert!(!app.toast_truncated && shown.contains(question), "{shown}");
    }
}
