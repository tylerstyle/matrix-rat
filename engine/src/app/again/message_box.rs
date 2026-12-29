//! An Enter that chose something in a window or a menu is still down as the message box gets the
//! keys back. It must not send the draft that waits there, while an Enter of its own sends at
//! once.

use std::time::Duration;

use super::soon_after::SOON;
use super::{HELD, Open, Screen, from_menu, from_palette, hold_enter, moderated_on};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::complete::Member;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::matrix::{ManageCmd, MatrixCmd, MatrixEvent};
use crate::model::ItemRef;
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::verify::GUARD;

/// Whether a command is the one that is meant.
type Meant = fn(&MatrixCmd) -> bool;

/// What stands in the message box, not finished yet, and whether this sends it or runs it.
const DRAFTS: [(&str, Meant); 3] = [
    ("not done y", |sent| matches!(sent, MatrixCmd::Send { .. })),
    ("/me is not d", |sent| {
        matches!(sent, MatrixCmd::Send { .. })
    }),
    ("/topic not d", |sent| {
        matches!(sent, MatrixCmd::Manage(ManageCmd::SetTopic { .. }))
    }),
];

/// What an Enter does that leaves the message box with the focus, and the draft in it.
fn back_to_the_message_box() -> [(&'static str, Open); 4] {
    [
        ("the palette", |screen| from_palette(screen, "Big emoji")),
        ("Reply in the menu", |screen| from_menu(screen, "Reply")),
        ("Reply at a message", |screen| {
            let room = screen.app.active;
            let message = &mut screen.app.rooms[room].messages[0];
            message.item = Some(ItemRef::Event("$1:example.org".into()));
            screen.app.focus = Pane::Timeline;
            screen.app.timeline.selected = Some(0);
            screen.key(KeyCode::Enter);
        }),
        ("the room in the list", |screen| {
            screen.app.perform(Action::Focus(Pane::Sidebar));
            screen.key(KeyCode::Enter);
        }),
    ]
}

/// A draft in the message box, and what `moves` does with an Enter.
fn with_a_draft(platform: Platform, draft: &str, moves: Open) -> Screen {
    let mut screen = moderated_on(platform, (80, 24));
    screen.app.composer.set_text(draft);
    moves(&mut screen);
    let text = screen.text();
    assert!(screen.app.window_open().is_none(), "{text}");
    assert_eq!(screen.app.focus, Pane::Composer, "{text}");
    screen
}

/// An Enter that closed a window, began a reply or opened a room is still down as the message
/// box has the focus: it sends no draft, and runs no command that stands there. The next one
/// does, at once where it is known to be one.
#[test]
fn an_enter_that_is_held_down_after_it_did_something_else_sends_no_draft() {
    for (draft, goes) in DRAFTS {
        for (what, moves) in back_to_the_message_box() {
            for (platform, kind) in HELD {
                let case = format!("{draft}, {what}, {platform:?} {kind:?}");
                let clock = GivenClock::start();
                let mut screen = with_a_draft(platform, draft, moves);
                hold_enter(&mut screen, &clock, kind);
                let sent = screen.sent();
                assert!(!sent.iter().any(goes), "{case}: {sent:?}");
                assert_eq!(screen.app.composer.text(), draft, "{case}");
                if platform == Platform::Terminal {
                    clock.pass(GUARD);
                }
                screen.key(KeyCode::Enter);
                let sent = screen.sent();
                let text = screen.text();
                assert!(sent.iter().any(goes), "{case}: {sent:?}\n{text}");
            }
            for platform in [Platform::Browser, Platform::Terminal] {
                let case = format!("{draft}, {what}, {platform:?}");
                let clock = GivenClock::start();
                let mut screen = with_a_draft(platform, draft, moves);
                screen.sent();
                clock.pass(SOON);
                screen.key(KeyCode::Enter);
                let told = platform == Platform::Browser;
                assert_eq!(screen.sent().iter().any(goes), told, "{case}");
            }
        }
    }
}

/// Enter sends at once with nothing before it, and right after something was typed, pasted or
/// clicked.
#[test]
fn an_enter_sends_at_once_unless_the_one_before_did_something_else() {
    let sends = |screen: &mut Screen| {
        screen.key(KeyCode::Enter);
        let sent = screen.sent();
        sent.iter()
            .any(|sent| matches!(sent, MatrixCmd::Send { .. }))
    };
    let goes_on: [(&str, Open); 4] = [
        ("typed", |screen| screen.key(KeyCode::Char('!'))),
        ("moved", |screen| screen.key(KeyCode::End)),
        ("pasted", |screen| {
            screen.app.on_event(InputEvent::Paste("!".into()));
        }),
        ("clicked", |screen| {
            let at = screen.find("unfinished").unwrap();
            screen.tap(at);
        }),
    ];
    for platform in [Platform::Browser, Platform::Terminal] {
        let _clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.composer.set_text("unfinished");
        assert!(sends(&mut screen), "{platform:?}");
        for (what, goes_on) in goes_on {
            let entry: Open = |screen| from_palette(screen, "Big emoji");
            let mut screen = with_a_draft(platform, "unfinished", entry);
            goes_on(&mut screen);
            assert!(sends(&mut screen), "{what}, {platform:?}");
        }
    }
}

/// The Enter that takes a name which is offered does not send the message as well while it is
/// said to be held. Another one does, however soon: and so does one that is held where nobody
/// says so.
#[test]
fn an_enter_that_is_held_down_takes_a_name_and_sends_no_message() {
    let named = |platform| {
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.on_matrix(MatrixEvent::RoomMembers {
            room_id: screen.app.rooms[screen.app.active].id.clone(),
            members: vec![Member {
                user_id: "@bob:example.org".into(),
                display_name: "Bob".into(),
            }],
            can_mention_room: false,
        });
        for c in "ask @Bo".chars() {
            screen.key(KeyCode::Char(c));
        }
        assert!(screen.app.complete.active.is_some(), "{}", screen.text());
        screen.key(KeyCode::Enter);
        assert!(screen.app.complete.active.is_none(), "{}", screen.text());
        let text = screen.app.composer.text();
        assert!(text.starts_with("ask ") && text.contains("Bob"), "{text}");
        let sent = screen.sent();
        let message = |sent: &MatrixCmd| matches!(sent, MatrixCmd::Send { .. });
        assert!(!sent.iter().any(message), "{sent:?}");
        screen
    };
    let sends = |screen: &mut Screen| {
        let sent = screen.sent();
        sent.iter()
            .any(|sent| matches!(sent, MatrixCmd::Send { .. }))
    };
    for (platform, kind) in HELD {
        let clock = GivenClock::start();
        let mut screen = named(platform);
        hold_enter(&mut screen, &clock, kind);
        let told = kind == KeyEventKind::Repeat;
        assert_eq!(sends(&mut screen), !told, "{platform:?} {kind:?}");
        let mut screen = named(platform);
        clock.pass(SOON);
        screen.key(KeyCode::Enter);
        assert!(sends(&mut screen), "{platform:?}");
    }
}

/// Only sending waits for another press: an Enter that makes a new line goes on doing it.
#[test]
fn an_enter_that_is_held_down_after_it_did_something_else_goes_on_with_new_lines() {
    use crate::keymap::Context;

    for (what, moves) in back_to_the_message_box() {
        for (platform, kind) in HELD {
            let case = format!("{what}, {platform:?} {kind:?}");
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            let (enter, none) = (KeyCode::Enter, KeyModifiers::NONE);
            let keys = &mut screen.app.keymap;
            keys.apply_rebind(Context::Composer, Action::Newline, enter, none);
            screen.app.composer.set_text("one");
            moves(&mut screen);
            hold_enter(&mut screen, &clock, kind);
            let text = screen.app.composer.text();
            assert_eq!(text, format!("one{}", "\n".repeat(60)), "{case}");
        }
    }
}

/// Enter was pressed for the shell or the editor, and is still down as the app has the terminal
/// (again): what stands in the message box waits for the next one.
#[test]
fn an_enter_that_gave_the_app_the_terminal_sends_nothing_while_it_is_down() {
    let started: fn(&mut App) = App::enter_may_be_down;
    for (way, come) in [
        ("started", started),
        ("back from the shell or the editor", App::terminal_is_back),
    ] {
        for (draft, meant) in DRAFTS {
            let clock = GivenClock::start();
            let mut screen = moderated_on(Platform::Terminal, (80, 24));
            screen.app.composer.set_text(draft);
            come(&mut screen.app);
            hold_enter(&mut screen, &clock, KeyEventKind::Press);
            let sent = screen.sent();
            assert!(!sent.iter().any(meant), "{way}, {draft}: {sent:?}");
            assert_eq!(screen.app.composer.text(), draft, "{way}");
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(sent.iter().any(meant), "{way}, {draft}: {sent:?}");
        }
    }
}

/// The file of an `/upload` is attached once it was looked at, which may take longer than Enter
/// is down, or not: what sends it is another press.
#[test]
fn the_enter_that_runs_an_upload_does_not_send_the_file_while_it_is_down() {
    let scratch = crate::upload::tests::Scratch::new("held-enter");
    let file = scratch.file("notes.txt", b"notes");
    let sends = |sent: &[MatrixCmd]| {
        let files = |sent: &MatrixCmd| matches!(sent, MatrixCmd::SendFiles { .. });
        sent.iter().any(files)
    };
    for (platform, kind) in HELD {
        if platform.is_browser() {
            continue;
        }
        for looks in [Duration::ZERO, Duration::from_millis(600)] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            screen.app.set_async_fs_queries(true);
            let command = format!("/upload {}", file.display());
            screen.app.composer.set_text(&command);
            screen.key(KeyCode::Enter);
            let query = screen
                .app
                .take_fs_queries()
                .pop()
                .expect("a look at the file");
            if !looks.is_zero() {
                clock.pass(looks);
                let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                screen
                    .app
                    .on_event(InputEvent::Key(KeyEvent { kind, ..enter }));
            }
            screen.app.on_fs_reply(query.run());
            assert_eq!(screen.app.attachments().len(), 1, "{}", screen.text());
            hold_enter(&mut screen, &clock, kind);
            // (Sending looks at the files again first.)
            assert!(
                screen.app.take_fs_queries().is_empty(),
                "{kind:?} {looks:?}"
            );
            assert!(!sends(&screen.sent()), "{kind:?} {looks:?}");
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let query = screen
                .app
                .take_fs_queries()
                .pop()
                .expect("a look at the file");
            screen.app.on_fs_reply(query.run());
            assert!(sends(&screen.sent()), "{kind:?} {looks:?}");
        }
    }
}
