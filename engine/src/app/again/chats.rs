//! Starting a chat with somebody, answering an invitation or taking back a request to join, and
//! leaving a message to somebody that was begun: each asks first, and the second tap on the same
//! cell answers.

use std::time::Duration;

use super::everywhere::everything_that_asks;
use super::{Open, SIZES, Screen, press_and_see};
use crate::action::{Action, Pane};
use crate::input::KeyCode;
use crate::manage::{Click, InfoPopup, InfoRow, NewPopup, Stage};
use crate::matrix::{
    ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, PreviewJoinRule, PreviewMembership, RoomPreview,
};
use crate::modal::Modal;
use crate::model::{Room, RoomKind};
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// The longest questions, on more than one line on a phone.
#[test]
fn a_second_tap_starts_a_chat_and_declines_an_invitation_also_on_a_phone() {
    let clock = GivenClock::start();
    for size in SIZES {
        let mut screen = Screen::open(size, "user info idle", |_| ());
        let question = screen.asks("to start");
        let sent = screen.tap_twice("Direct chat", &question, |screen| {
            let sent = screen.sent();
            let [
                MatrixCmd::Manage(ManageCmd::DirectChat {
                    request, user_id, ..
                }),
            ] = sent.as_slice()
            else {
                panic!("{sent:?}");
            };
            screen
                .app
                .on_matrix(MatrixEvent::Manage(ManageEvent::NoDirectChat {
                    request: *request,
                    user_id: user_id.clone(),
                }));
            screen.draw();
            clock.pass(GUARD);
        });
        let sent = sent.unwrap_or_else(|| panic!("{size:?}\n{}", screen.text()));
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Manage(ManageCmd::DirectChat {
                    create: true,
                    ..
                })]
            ),
            "{size:?}: {sent:?}\n{}",
            screen.text()
        );

        let mut screen = Screen::open(size, "room info main", |app| {
            let mut info = InfoPopup::new("!room:example.org", "Room", RoomKind::Invite);
            info.select(InfoRow::Leave);
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
        });
        let question = screen.asks("to decline");
        let sent = screen.tap_twice("Decline", &question, |_| ());
        let sent = sent.unwrap_or_else(|| panic!("{size:?}\n{}", screen.text()));
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Manage(ManageCmd::Leave { .. })]
            ),
            "{size:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// "Direct chat" in user info, and " chat " at a member's row, where there is none yet: how to
/// press it, and what the question calls that. (Enter on a member's row opens user info.)
pub(super) fn no_chat_yet() -> [(&'static str, Screen, Open, &'static str); 2] {
    let on_enter: Open = |screen| screen.key(KeyCode::Enter);
    let on_button: Open = |screen| {
        let button = HitId::Do(Action::Manage(Click::MemberChat));
        let at = screen.app.hits.rect_of(button).unwrap();
        screen.tap((at.x + 1, at.y));
    };
    [
        ("user info idle", on_enter, "Enter"),
        ("extra: room info member selected", on_button, "Click"),
    ]
    .map(|(window, press, key)| (window, Screen::open((80, 24), window, |_| ()), press, key))
}

/// The server says that there is none.
pub(super) fn there_is_no_chat(screen: &mut Screen) {
    let sent = screen.sent();
    let [
        MatrixCmd::Manage(ManageCmd::DirectChat {
            request, user_id, ..
        }),
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    let answer = ManageEvent::NoDirectChat {
        request: *request,
        user_id: user_id.clone(),
    };
    screen.app.on_matrix(MatrixEvent::Manage(answer));
    screen.draw();
}

/// It comes when the server has answered, and what is pressed just then was not meant for it.
#[test]
fn whether_to_start_a_chat_has_a_moment_to_be_read() {
    for (window, mut screen, press, key) in no_chat_yet() {
        let clock = GivenClock::start();
        press(&mut screen);
        clock.pass(Duration::from_secs(2));
        there_is_no_chat(&mut screen);
        let question = format!("{key} again to start one, Esc to stay");
        let question = question.as_str();
        for _ in 0..2 {
            assert!(
                screen.find(question).is_some(),
                "{window}\n{}",
                screen.text()
            );
            press(&mut screen);
            assert!(screen.sent().is_empty(), "{window}");
            clock.pass(GUARD / 2);
        }
        assert!(
            screen.find(question).is_some(),
            "{window}\n{}",
            screen.text()
        );
        press(&mut screen);
        let sent = screen.sent();
        assert!(
            sent.iter().any(|sent| matches!(
                sent,
                MatrixCmd::Manage(ManageCmd::DirectChat { create: true, .. })
            )),
            "{window}: {sent:?}"
        );
    }
}

const PARTY: &str = "!party:example.org";

/// An invitation is open: what the screen is then, and where it has "Decline".
fn invited(size: (u16, u16)) -> (Screen, Option<(u16, u16)>) {
    waits(size, &INVITATION)
}

/// A room that waits for an answer: the user's to an invitation, or its people's to a
/// request to join.
struct Waits {
    kind: RoomKind,
    /// What gives it up, and how the palette calls that.
    action: Action,
    in_palette: &'static str,
    /// The row for it in Room info, and its question.
    row: &'static str,
    question: &'static str,
}

const INVITATION: Waits = Waits {
    kind: RoomKind::Invite,
    action: Action::DeclineInvite,
    in_palette: "Decline invite",
    row: "Decline invitation",
    question: "to decline, Esc to keep it",
};

const REQUEST: Waits = Waits {
    kind: RoomKind::Knock,
    action: Action::WithdrawKnock,
    in_palette: "Withdraw join request",
    row: "Withdraw request",
    question: "to withdraw, Esc to keep waiting",
};

/// Such a room is open: what the screen is then, and where it has the button that gives it
/// up.
fn waits(size: (u16, u16), room: &Waits) -> (Screen, Option<(u16, u16)>) {
    let mut screen = Screen::new(size);
    let party = Room::new(PARTY, "Party", room.kind);
    screen.app.rooms.push(party);
    screen.app.open_room(screen.app.rooms.len() - 1);
    screen.draw();
    screen.sent();
    let button = HitId::Do(room.action);
    let at = screen.app.hits.rect_of(button).map(|at| (at.x + 1, at.y));
    (screen, at)
}

/// Whether what was sent answers the invitation or takes the request back.
fn answers(sent: &[MatrixCmd]) -> bool {
    sent.iter().any(|command| {
        matches!(
            command,
            MatrixCmd::Join { .. } | MatrixCmd::Manage(ManageCmd::Leave { .. })
        )
    })
}

/// "Decline" beside "Accept", and "Withdraw" at a request to join, ask as their rows in Room
/// info do, and there. The second tap of a double tap, wherever it lands, and an Enter held
/// down are no answer, nor do they take the question away: in a large terminal the button
/// stands beside the window.
#[test]
fn decline_and_withdraw_ask_and_a_double_tap_is_no_answer() {
    const LARGE: (u16, u16) = (200, 60);
    for room in [INVITATION, REQUEST] {
        let mut seen = 0;
        for size in SIZES.into_iter().chain([LARGE]) {
            let clock = GivenClock::start();
            let (mut screen, at) = waits(size, &room);
            let Some(at) = at else { continue };
            seen += 1;
            let question = screen.asks(room.question);
            screen.tap(at);
            let sent = screen.sent();
            assert!(!answers(&sent), "{size:?}: {sent:?}");
            let beside = screen.app.hits.at(at.0, at.1) == Some(HitId::Backdrop);
            assert_eq!(beside, size == LARGE, "{size:?}\n{}", screen.text());
            let row = screen.find(room.row).unwrap();
            for wait in [GUARD / 2, GUARD / 4, GUARD / 8] {
                // Looked at after each: a question that went would be asked again by the
                // next.
                for what in ["the same cell", "the row", "Enter"] {
                    match what {
                        "the same cell" => screen.tap(at),
                        "the row" => screen.tap(row),
                        _ => screen.key(KeyCode::Enter),
                    }
                    let sent = screen.sent();
                    assert!(!answers(&sent), "{size:?}, {what}: {sent:?}");
                    assert_eq!(
                        ui::question_words(&screen.app).as_deref(),
                        Some(question.as_str()),
                        "{size:?}, {what}\n{}",
                        screen.text()
                    );
                    let first = room.question.split(',').next().unwrap();
                    assert!(screen.find(&screen.asks(first)).is_some());
                }
                clock.pass(wait);
            }
            clock.pass(GUARD);
            screen.tap(row);
            let sent = screen.sent();
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::Leave { room_id })] if room_id == PARTY
                ),
                "{size:?}: {sent:?}\n{}",
                screen.text()
            );
        }
        assert!(seen > SIZES.len() / 2, "{seen}");
    }
}

#[test]
fn the_question_whether_to_decline_goes_with_esc_and_with_another_room() {
    let clock = GivenClock::start();
    for size in [(80, 24), (41, 31)] {
        let (mut screen, at) = invited(size);
        let at = at.unwrap();
        let party = screen.app.active;
        screen.tap(at);
        assert!(ui::question_words(&screen.app).is_some());
        // Esc keeps the invitation, and leads back to it.
        screen.key(KeyCode::Esc);
        assert_eq!(ui::question_words(&screen.app), None);
        screen.key(KeyCode::Esc);
        assert!(screen.app.modal.is_none(), "{}", screen.text());
        let button = HitId::Do(Action::DeclineInvite);
        assert_eq!(screen.app.hits.at(at.0, at.1), Some(button));
        // A tap on another room's notification opens that room, and the question is gone.
        screen.tap(at);
        assert!(ui::question_words(&screen.app).is_some());
        let other = screen.app.rooms[0].id.clone();
        screen.app.on_notice_click(&other, None);
        assert_eq!(screen.app.active, 0);
        assert!(screen.app.modal.is_none(), "{}", screen.text());
        screen.app.open_room(party);
        screen.draw();
        clock.pass(GUARD);
        screen.key(KeyCode::Enter);
        assert_eq!(ui::question_words(&screen.app), None);
        let sent = screen.sent();
        assert!(!answers(&sent), "{size:?}: {sent:?}");
    }
}

/// The first moment is that of the button's question alone: one asked after it in the window
/// itself is answered at once.
#[test]
fn a_question_asked_in_the_window_after_esc_is_answered_at_once() {
    let _clock = GivenClock::start();
    let (mut screen, at) = invited((80, 24));
    screen.tap(at.unwrap());
    screen.key(KeyCode::Esc);
    assert_eq!(ui::question_words(&screen.app), None);
    screen.key(KeyCode::Enter);
    assert!(ui::question_words(&screen.app).is_some());
    let sent = screen.sent();
    assert!(!answers(&sent), "{sent:?}");
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(answers(&sent), "{sent:?}\n{}", screen.text());
}

/// From the palette, with the Enter that chose it held a moment too long, and by a key of the
/// user's own. Without a connection there is nothing to ask.
#[test]
fn decline_and_withdraw_ask_wherever_they_are_chosen() {
    let _clock = GivenClock::start();
    let asked = |screen: &Screen| ui::question_words(&screen.app);
    for room in [INVITATION, REQUEST] {
        let (mut screen, _) = waits((80, 24), &room);
        screen.app.perform(Action::OpenPalette);
        for c in room.in_palette.chars() {
            screen.key(KeyCode::Char(c));
        }
        assert!(screen.find(&format!("{}…", room.in_palette)).is_some());
        screen.key(KeyCode::Enter);
        screen.key(KeyCode::Enter);
        let question = screen.asks(room.question);
        assert_eq!(asked(&screen).as_deref(), Some(question.as_str()));
        let sent = screen.sent();
        assert!(!answers(&sent), "{sent:?}");

        let (mut screen, _) = waits((80, 24), &room);
        screen.app.perform(room.action);
        assert_eq!(asked(&screen).as_deref(), Some(question.as_str()));
        let sent = screen.sent();
        assert!(!answers(&sent), "{sent:?}");

        let (mut screen, _) = waits((80, 24), &room);
        screen.app.on_matrix(MatrixEvent::SessionRestarting);
        screen.app.perform(room.action);
        assert!(screen.app.modal.is_none());
        let sent = screen.sent();
        assert!(!answers(&sent), "{sent:?}");
    }
}

/// What the server says of that room.
pub(super) fn preview(membership: PreviewMembership) -> RoomPreview {
    RoomPreview {
        room_id: PARTY.into(),
        canonical_alias: None,
        name: Some("Party".into()),
        topic: None,
        avatar: None,
        joined_members: 3,
        join_rule: if membership == PreviewMembership::Knocked {
            PreviewJoinRule::Knock
        } else {
            PreviewJoinRule::Public
        },
        encrypted: None,
        world_readable: false,
        membership,
        via: Vec::new(),
        space: false,
    }
}

/// "Withdraw request" at the room's preview, which a link to it or the directory opens, asks
/// as well: whichever room is open meanwhile.
#[test]
fn withdraw_at_the_preview_of_a_room_asks_too() {
    for size in [(80, 24), (41, 31)] {
        for by_key in [true, false] {
            let clock = GivenClock::start();
            let (mut screen, _) = waits(size, &REQUEST);
            screen.app.open_room(0);
            let mut form = NewPopup::new(Stage::Preview);
            form.preview = Some(preview(PreviewMembership::Knocked));
            screen.app.modal = Some(Modal::New(Box::new(form)));
            screen.draw();
            let at = screen.find("Withdraw request").unwrap();
            let press = |screen: &mut Screen| match by_key {
                true => screen.key(KeyCode::Enter),
                false => screen.tap(at),
            };
            screen.sent();
            press(&mut screen);
            press(&mut screen);
            let sent = screen.sent();
            assert!(!answers(&sent), "{size:?}: {sent:?}");
            let question = screen.asks(REQUEST.question);
            assert_eq!(
                ui::question_words(&screen.app).as_deref(),
                Some(question.as_str()),
                "{}",
                screen.text()
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::Leave { room_id })] if room_id == PARTY
                ),
                "{size:?}: {sent:?}\n{}",
                screen.text()
            );
        }
    }
}

/// The server knows of a request to join before the room list does. Then there is no question
/// yet, and least of all is the room joined.
#[test]
fn withdraw_at_the_preview_of_a_room_that_is_not_in_the_list_yet_joins_nothing() {
    for by_key in [true, false] {
        let mut screen = Screen::new((80, 24));
        let mut form = NewPopup::new(Stage::Preview);
        form.preview = Some(preview(PreviewMembership::Knocked));
        screen.app.modal = Some(Modal::New(Box::new(form)));
        screen.draw();
        let at = screen.find("Withdraw request").unwrap();
        screen.sent();
        match by_key {
            true => screen.key(KeyCode::Enter),
            false => screen.tap(at),
        }
        let sent = screen.sent();
        assert!(sent.is_empty(), "{sent:?}");
        assert!(
            screen
                .find("Your join request is not in the room")
                .is_some(),
            "{}",
            screen.text()
        );
    }
}

/// `/leave` is for these rooms, too.
#[test]
fn leave_declines_an_invitation_and_withdraws_a_request() {
    for room in [INVITATION, REQUEST] {
        let clock = GivenClock::start();
        let (mut screen, _) = waits((80, 24), &room);
        screen.app.composer.set_text("/leave");
        screen.app.focus = Pane::Composer;
        screen.key(KeyCode::Enter);
        let question = screen.asks(room.question);
        let asked = ui::question_words(&screen.app);
        assert_eq!(asked.as_deref(), Some(question.as_str()));
        assert!(screen.app.composer.text().is_empty());
        let sent = screen.sent();
        assert!(!answers(&sent), "{sent:?}");
        clock.pass(GUARD);
        screen.key(KeyCode::Enter);
        let sent = screen.sent();
        assert!(answers(&sent), "{sent:?}\n{}", screen.text());
    }
}

/// The way out of the "New chat" window with a message written: the words for Esc, on the
/// window's last line, ask there, whole, and the second tap drops the message.
#[test]
fn a_second_tap_on_esc_drops_the_message_that_was_begun() {
    for size in SIZES {
        for window in ["extra: new chat starting", "extra: new chat not started"] {
            let mut screen = Screen::open(size, window, |_| ());
            let words = if screen.app.key_bar {
                "Tap again to drop your message"
            } else {
                "Esc again drops your message"
            };
            let at = screen.app.hits.rect_of(HitId::PopupEscape).unwrap();
            // The first and the last cell of it.
            for column in [at.x, at.right() - 1] {
                let mut screen = Screen::open(size, window, |_| ());
                let sent = screen.tap_twice_at((column, at.y), words, |screen| {
                    assert_eq!(ui::question_words(&screen.app).as_deref(), Some(words));
                    let Some(Modal::New(popup)) = &screen.app.modal else {
                        panic!("{size:?} {window}: the window is gone");
                    };
                    assert_eq!(&*popup.message, "Hello Bob,\nare you there?");
                });
                assert!(sent.is_empty(), "{sent:?}");
                assert!(screen.app.modal.is_none(), "{size:?} {window}");
            }
            // The key bar's Esc, or the keyboard's, asks and answers as well.
            screen.key(KeyCode::Esc);
            assert!(screen.find(words).is_some(), "{}", screen.text());
            screen.key(KeyCode::Esc);
            assert!(screen.app.modal.is_none(), "{size:?} {window}");
        }
    }
    // Where there is no room for all of it, it is short, not cut.
    for (touch, words) in [(true, "Tap again drops"), (false, "Esc again drops")] {
        let mut screen = Screen::open((22, 12), "extra: new chat starting", |app| {
            app.set_key_bar(touch);
        });
        screen.key(KeyCode::Esc);
        assert!(
            screen.find(&format!(" {words} ")).is_some(),
            "{}",
            screen.text()
        );
        assert_eq!(ui::question_words(&screen.app).as_deref(), Some(words));
    }
}

/// The window gets so low that the rows of the request fill it: no line is left to ask on, and
/// what cannot be read any more is not answered by the next press.
#[test]
fn a_request_that_fills_the_window_is_not_declined_unseen() {
    let mut asked = everything_that_asks().into_iter();
    let (_, mut screen, del) = asked
        .find(|(what, ..)| *what == "a request with its reason")
        .unwrap();
    for size in [(41, 8), (80, 8)] {
        screen.resize((80, 24));
        if ui::question_words(&screen.app).is_none() {
            press_and_see(&mut screen, del);
        }
        assert!(ui::question_words(&screen.app).is_some(), "{size:?}");
        screen.resize(size);
        let text = screen.text();
        assert!(text.contains("› Dave"), "{size:?}\n{text}");
        assert_eq!(ui::question_words(&screen.app), None, "{size:?}\n{text}");
        screen.sent();
        press_and_see(&mut screen, del);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{size:?}: {sent:?}");
    }
}
