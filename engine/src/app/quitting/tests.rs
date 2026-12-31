use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::app::attach::tests::told_of;
use crate::app::recovery::SAVE_FIRST;
use crate::app::voice::VoiceNote;
use crate::child::Ran;
use crate::clipboard::{self, Done, Tool};
use crate::devices::{KeysPopup, KeysStage};
use crate::gallery::testing;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crate::manage::{NewPopup, Stage};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RecoveryKey};
use crate::modal::Modal;
use crate::model::{ItemRef, Message, Room, RoomKind};
use crate::recovery::ShownKey;
use crate::time::given::GivenClock;
use crate::ui::hit::HitId;
use crate::upload::tests::Scratch;
use crate::verify::GUARD;
use crate::video::Formats;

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

/// A voice message waits in `room`.
fn records(app: &mut App, room: &str) {
    let long = Duration::from_secs(3);
    let voice = VoiceNote::from_bytes(b"OggS".to_vec(), long, vec![100, 1024]);
    app.attach.add_voice((room.into(), None), voice, 4);
}

/// A file of the user's is attached.
fn attaches(app: &mut App, dir: &Path) {
    let path = dir.join("cat.png");
    std::fs::write(&path, b"a picture").unwrap();
    let file = crate::upload::check(&path).unwrap();
    assert_eq!(app.attach_files(vec![file]), 1);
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

fn clicks(app: &mut App, column: u16, row: u16) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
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
        ("a file of the user's", |app, dir| attaches(app, dir)),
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
    records(&mut app, "!b");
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

/// What is in the send queue is safe there, though its send is not answered yet: only what the
/// worker still has to read is asked about.
#[test]
fn of_a_send_only_what_is_not_in_the_queue_yet_is_asked_about() {
    let clock = GivenClock::start();
    let dir = Scratch::new("quit-part");
    let (mut app, _commands) = connected();
    pastes(&mut app, &dir.0);
    records(&mut app, "!a");
    attaches(&mut app, &dir.0);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let send = app.attach.last_send();
    assert!(app.attachments().is_empty());
    let quits = |app: &mut App| {
        // (No answer to the question before.)
        clock.pass(LEAVE_AGAIN);
        app.toast = None;
        ctrl_q(app);
        assert!(app.attach.sends_out(), "the file of the user's is not read");
        said(app).to_owned()
    };
    assert_eq!(
        quits(&mut app),
        "You would lose a voice message and a pasted picture. Quit again to leave anyway."
    );
    told_of(&mut app, send, 0, None);
    assert_eq!(
        quits(&mut app),
        "A voice message is not sent yet. Quit again to leave anyway: it would be lost."
    );
    assert!(!app.should_quit());
    told_of(&mut app, send, 1, None);
    assert_eq!(quits(&mut app), "");
    assert!(app.should_quit());
}

/// That is no question, so no second Quit answers it.
#[test]
fn a_recovery_key_on_the_screen_holds_however_often_the_user_quits() {
    let clock = GivenClock::start();
    let dir = Scratch::new("quit-key");
    let (mut app, _commands) = connected();
    pastes(&mut app, &dir.0);
    app.perform(Action::Quit);
    assert_eq!(said(&app), ONE_PICTURE);
    let key = RecoveryKey::new("a key of no account".to_owned());
    app.modal = Some(Modal::Keys(Box::new(KeysPopup {
        stage: KeysStage::Key(ShownKey::new(key, false, false)),
        focus: None,
    })));
    for _ in 0..3 {
        clock.pass(GUARD);
        app.toast = None;
        app.perform(Action::Quit);
        assert_eq!(said(&app), SAVE_FIRST);
        assert!(!app.should_quit());
    }
    // It is saved: now the picture is asked about, and that is a question.
    app.modal = None;
    clock.pass(LEAVE_AGAIN);
    app.perform(Action::Quit);
    assert_eq!(said(&app), ONE_PICTURE);
    assert!(!app.should_quit());
    clock.pass(GUARD);
    app.perform(Action::Quit);
    assert!(app.should_quit());
}

#[test]
fn an_answer_is_only_about_what_was_named() {
    let named = Lost {
        key: Some(Key::First),
        voice: 1,
        recording: false,
        pictures: 1,
        message: false,
    };
    let more = [
        Lost {
            key: Some(Key::New),
            ..named
        },
        Lost { voice: 2, ..named },
        Lost {
            recording: true,
            ..named
        },
        Lost {
            pictures: 2,
            ..named
        },
        Lost {
            message: true,
            ..named
        },
    ];
    for lost in more {
        assert!(!lost.is_all_in(&named), "{lost:?}");
        // The other way round there is less, or the other key.
        assert_eq!(named.is_all_in(&lost), lost.key == named.key, "{lost:?}");
    }
    assert!(named.is_all_in(&named) && Lost::default().is_all_in(&named));
}

/// One picture is taken out, and another is pasted: there are as many as were named, but nobody was
/// asked about this one.
#[test]
fn a_picture_in_place_of_the_one_that_was_named_is_asked_about() {
    let clock = GivenClock::start();
    let dir = Scratch::new("quit-other");
    let (mut app, _commands) = connected();
    pastes(&mut app, &dir.0);
    ctrl_q(&mut app);
    press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.attachments().is_empty());
    pastes(&mut app, &dir.0);
    clock.pass(GUARD);
    ctrl_q(&mut app);
    assert!(!app.should_quit());
    clock.pass(GUARD);
    ctrl_q(&mut app);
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

/// What it is called, the file with the call of [`App::quit_asked`] that it ends in, and what the
/// user does.
type Way = (&'static str, &'static str, fn(&mut App));

/// All that the user can quit with. Most of it performs the action, for which `app/perform.rs` asks. The
/// picture viewer and the video take their keys by themselves, each with a call of its own. (Only
/// the browser shows a video, and it has no Quit: should a terminal show one, it asks, too.)
const WAYS: [Way; 8] = [
    ("the key", "app/perform.rs", ctrl_q),
    ("the key, over the help", "app/perform.rs", |app| {
        app.help_open = true;
        ctrl_q(app);
    }),
    ("the key, over a window", "app/perform.rs", |app| {
        app.perform(Action::OpenPalette);
        assert!(app.modal.is_some());
        ctrl_q(app);
    }),
    ("the key, over a picture", "app/media/viewer.rs", |app| {
        app.images.open_viewer(&testing::picture("cat.png"));
        assert!(app.images.viewer_open());
        ctrl_q(app);
    }),
    ("the key, over a video", "app/video.rs", |app| {
        app.rooms[0].messages = vec![testing::with_video("$film", 1, false)];
        app.set_video_formats(Formats::ALL);
        assert!(app.open_video(0) && app.video_open());
        ctrl_q(app);
    }),
    ("the action", "app/perform.rs", |app| {
        app.perform(Action::Quit)
    }),
    ("the palette", "app/perform.rs", |app| {
        finds_quit(app);
        press(app, KeyCode::Enter, KeyModifiers::NONE);
    }),
    ("a click in the palette", "app/perform.rs", |app| {
        finds_quit(app);
        let entry = app.hits.rect_of(HitId::Palette(0)).expect("it is listed");
        clicks(app, entry.x + 1, entry.y);
    }),
];

/// Whatever the user quits with asks; only a signal and a window that closes do not.
#[test]
fn every_way_to_quit_asks_about_a_picture() {
    let clock = GivenClock::start();
    for (n, (way, _, quits)) in WAYS.into_iter().enumerate() {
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

/// Whoever takes keys by himself, and quits with one, has a way of his own in [`WAYS`]: a call that
/// is new is missing there until somebody has written down how one comes to it. And nobody but
/// the shell ends the app without a question.
#[test]
fn whoever_lets_the_user_quit_is_among_the_ways() {
    let who_has = |call: &str| -> Vec<(String, usize)> {
        crate::sources::of_the_program()
            .into_iter()
            .map(|(name, code)| (name, code.matches(call).count()))
            .filter(|(_, times)| *times > 0)
            .collect()
    };
    let mut listed: Vec<_> = WAYS
        .iter()
        .map(|(_, file, _)| ((*file).to_owned(), 1))
        .collect();
    listed.sort();
    listed.dedup();
    assert_eq!(who_has("quit_asked()"), listed);

    let ends = ["app/quitting.rs", "app/shell_hooks.rs"].map(|file| (file.to_owned(), 1));
    assert_eq!(who_has("should_quit = true"), ends);
    let without_a_question = who_has(".quit()");
    let by_the_shell = |(name, _): &(String, usize)| name.starts_with("shell/");
    assert!(
        !without_a_question.is_empty() && without_a_question.iter().all(by_the_shell),
        "{without_a_question:?}"
    );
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

/// A click ends the press that asked, and the question is still open: from then on a Ctrl-Q that is
/// down is no answer only because it says that it is held.
#[test]
fn ctrl_q_that_is_still_down_after_a_click_does_not_throw_a_picture_away() {
    let clock = GivenClock::start();
    let dir = Scratch::new("quit-click");
    let (mut app, _commands) = connected();
    pastes(&mut app, &dir.0);
    draw(&mut app, 80, 24);
    ctrl_q(&mut app);
    clock.pass(GUARD);
    clicks(&mut app, 60, 10);
    assert!(app.modal.is_none() && !app.images.viewer_open());
    app.on_event(InputEvent::Key(KeyEvent {
        kind: KeyEventKind::Repeat,
        ..KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)
    }));
    assert!(!app.should_quit());
    assert_eq!(said(&app), ONE_PICTURE);
    ctrl_q(&mut app);
    assert!(app.should_quit(), "pressed again");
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
        records(&mut app, "!b");
        app.devices.recovery_request = Some(1);
        draw(&mut app, columns, rows);
        app.perform(Action::Quit);
        let shown = draw(&mut app, columns, rows);
        assert!(!app.toast_truncated && shown.contains(question), "{shown}");
    }
}
