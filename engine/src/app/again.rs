//! What asks to be pressed again is asked for on the same cell of the screen: a finger that
//! stays where it is presses it again, in a window of any size. ([`super::random`] holds
//! every window to it; here is what a user does in each, and what the second tap does.)

use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Margin, Position, Rect};
use tokio::sync::mpsc::UnboundedReceiver;

use super::held::Place;
use super::inventory::{extra_sweep_fixtures, fixtures};
use super::question::{About, NO_ROOM};
use super::{App, OsRequest, SelectedText};
use crate::action::{Action, Pane};
use crate::complete::Member;
use crate::images::{Graphics, ImageStore};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind, ShellCommand,
};
use crate::manage::{
    Click, Confirm, InfoPopup, InfoRow, NewPopup, OnTop, RoleChooser, RoomSetting, SettingSubview,
    SpaceRef, Stage,
};
use crate::matrix::{
    BackupStatus, DeviceTrust, DevicesCmd, DevicesEvent, EmoteCatalog, EmotePack, Identity,
    ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, Membership, OwnKeys,
    PastMessages, PreviewJoinRule, PreviewMembership, Queued, RecoveryStatus, RoomCategory,
    RoomDetails, RoomKnockRequest, RoomMember, RoomPreview, RoomSummary, Security, SpaceChild,
    SpaceDetails, StickerItem, SyncTrouble, UserProfile,
};
use crate::menu::Anchor;
use crate::modal::{LoginForm, Modal, Setting, SettingsMenu};
use crate::model::{ItemRef, MsgKind, PollAnswer, PollInfo, Room, RoomKind, RoomPower, SendState};
use crate::people::{UserAction, UserInfoRow};
use crate::person::{Own, Person};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::{HitId, InputTarget};
use crate::verify::GUARD;

/// Terminals and phones, upright, sideways and with the keyboard up.
const SIZES: [(u16, u16); 12] = [
    (80, 24),
    (80, 16),
    (60, 32),
    (60, 20),
    (45, 56),
    (41, 31),
    (41, 23),
    (41, 12),
    (36, 31),
    (36, 23),
    (100, 14),
    (100, 8),
];

/// The app with an account, on a phone or in a terminal of this size.
struct Screen {
    app: App,
    terminal: Terminal<TestBackend>,
    commands: UnboundedReceiver<MatrixCmd>,
}

/// The worker says whether something waits to be sent, and that there are so many drafts.
fn hears(app: &mut App, queued: Queued, drafts: usize) {
    let drafts = (0..drafts).map(|n| (format!("!begun{n}:x"), None));
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued,
        drafts: drafts.collect(),
    });
}

fn click((column, row): (u16, u16)) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

impl Screen {
    fn new(size: (u16, u16)) -> Self {
        Self::on(Platform::Browser, size)
    }

    fn on(platform: Platform, (width, height): (u16, u16)) -> Self {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = super::random::demo();
        app.is_demo = false;
        app.matrix = Some(handle);
        app.user_id = Some("@alice:example.org".into());
        app.set_platform(platform);
        app.set_key_bar(width < 60 || height <= 12);
        hears(&mut app, Queued::Nothing, 0);
        let mut screen = Self {
            app,
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
            commands,
        };
        screen.draw();
        screen
    }

    /// A window as the inventory opens it, changed by `then`.
    fn open(size: (u16, u16), window: &str, then: impl FnOnce(&mut App)) -> Self {
        Self::new(size).with(window, then)
    }

    fn with(self, window: &str, then: impl FnOnce(&mut App)) -> Self {
        let mut screen = self;
        let window = fixtures()
            .into_iter()
            .chain(extra_sweep_fixtures())
            .find(|fixture| fixture.name == window)
            .unwrap();
        (window.setup)(&mut screen.app);
        then(&mut screen.app);
        screen.draw();
        screen
    }

    fn draw(&mut self) {
        let app = &mut self.app;
        self.terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    }

    /// The window has another size now, as when a phone's keyboard opens.
    fn resize(&mut self, (width, height): (u16, u16)) {
        self.app.set_key_bar(width < 60 || height <= 12);
        self.terminal.backend_mut().resize(width, height);
        self.app.on_event(InputEvent::Resize(width, height));
        self.draw();
    }

    fn text(&self) -> String {
        self.terminal.backend().to_string()
    }

    /// What is there, and where the cursor stands: in a form that is where typing goes.
    fn shown(&mut self) -> (String, Position) {
        (self.text(), self.terminal.get_cursor_position().unwrap())
    }

    /// The words of a question that begins so: on a phone it asks for a tap.
    fn asks(&self, after: &str) -> String {
        let key = match self.app.key_bar {
            true => "Tap",
            false => "Enter",
        };
        format!("{key} again {after}")
    }

    /// The cell in the middle of `words`, if they are on the screen.
    fn find(&self, words: &str) -> Option<(u16, u16)> {
        let buffer = self.terminal.backend().buffer();
        let area = *buffer.area();
        for y in 0..area.height {
            for x in 0..area.width {
                let rest: String = (x..area.width).map(|x| buffer[(x, y)].symbol()).collect();
                if rest.starts_with(words) {
                    return Some((x + crate::text::width(words) as u16 / 2, y));
                }
            }
        }
        None
    }

    fn tap(&mut self, at: (u16, u16)) {
        self.app.on_event(InputEvent::Mouse(click(at)));
        self.draw();
    }

    fn key(&mut self, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        self.app.on_event(InputEvent::Key(key));
        self.draw();
    }

    fn sent(&mut self) -> Vec<MatrixCmd> {
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }

    /// Taps `words` twice on the same cell: after the first tap, and `between` for what else
    /// happens then, the screen holds `question`, also after a tap right after the first; what
    /// the second one sent is returned.
    /// `None` where the words are out of sight.
    fn tap_twice(
        &mut self,
        words: &str,
        question: &str,
        between: impl FnOnce(&mut Self),
    ) -> Option<Vec<MatrixCmd>> {
        let at = self.find(words)?;
        Some(self.tap_twice_at(at, question, between))
    }

    fn tap_twice_at(
        &mut self,
        at: (u16, u16),
        question: &str,
        between: impl FnOnce(&mut Self),
    ) -> Vec<MatrixCmd> {
        let target = self.app.hits.at(at.0, at.1);
        assert!(target.is_some());
        self.sent();
        self.tap(at);
        between(self);
        assert!(self.find(question).is_some(), "{}", self.text());
        assert_eq!(self.app.hits.at(at.0, at.1), target, "{}", self.text());
        self.sent();
        // A finger that bounces, or a double click: nobody has read the question yet.
        self.app.click_right_after();
        self.tap(at);
        let sent = self.sent();
        assert!(sent.is_empty(), "{sent:?}");
        assert!(self.find(question).is_some(), "{}", self.text());
        self.app.clicks_apart();
        self.tap(at);
        self.sent()
    }
}

#[test]
fn a_second_tap_on_leave_room_leaves_it() {
    for size in SIZES {
        let mut seen = 0;
        // From any row: the hint of each takes another number of lines.
        for selected in [
            InfoRow::Favourite,
            InfoRow::Invite,
            InfoRow::OwnName,
            InfoRow::Leave,
            InfoRow::Member(0),
        ] {
            let mut screen = Screen::open(size, "extra: room info populated", |app| {
                let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                    panic!("room info");
                };
                info.select(selected);
                info.reveal = true;
            });
            let question = screen.asks("to leave");
            let sent = screen.tap_twice("Leave room", &question, |_| ());
            let Some(sent) = sent else { continue };
            seen += 1;
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::Leave { .. })]
                ),
                "{size:?}, {selected:?}: {sent:?}\n{}",
                screen.text()
            );
        }
        assert!(seen > 0, "{size:?}");
    }
}

#[test]
fn a_second_tap_on_a_members_button_does_what_it_says() {
    type Sent = fn(&[MatrixCmd]) -> bool;
    let cases: [(usize, Click, Sent); 3] = [
        (1, Click::MemberIgnore, |sent| {
            matches!(sent, [MatrixCmd::IgnoreUser { .. }])
        }),
        (1, Click::MemberRemove, |sent| {
            matches!(sent, [MatrixCmd::Manage(ManageCmd::Kick { .. })])
        }),
        (3, Click::MemberUnban, |sent| {
            matches!(sent, [MatrixCmd::Manage(ManageCmd::Unban { .. })])
        }),
    ];
    for size in SIZES {
        for (member, click, right) in cases {
            let mut screen = Screen::open(size, "extra: room info populated", |app| {
                let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                    panic!("room info");
                };
                info.select(InfoRow::Member(member));
                info.reveal = true;
            });
            // On a phone the row has no room for its buttons: it opens the user info.
            let button = HitId::Do(Action::Manage(click));
            let Some(button) = screen.app.hits.rect_of(button) else {
                assert!(size.0 < 60, "{click:?} at {size:?}:\n{}", screen.text());
                continue;
            };
            let sent = screen.tap_twice_at((button.x + 1, button.y), "Esc to", |_| ());
            assert!(
                right(&sent),
                "{click:?} at {size:?}: {sent:?}\n{}",
                screen.text()
            );
        }
    }
}

#[test]
fn a_second_tap_on_ignore_user_ignores_them_also_with_a_ban_begun() {
    for size in SIZES {
        let mut seen = 0;
        for window in ["user info idle", "user info ban prompt"] {
            let mut screen = Screen::open(size, window, |_| ());
            // (Under the ban question the row may be out of sight: looked for with the wheel.)
            for _ in 0..12 {
                if screen.find("Ignore user").is_some() {
                    break;
                }
                screen.app.on_event(InputEvent::Scroll {
                    column: size.0 / 2,
                    row: size.1 / 3,
                    lines: 1,
                });
                screen.draw();
            }
            let sent = screen.tap_twice("Ignore user", "again", |_| ());
            let Some(sent) = sent else { continue };
            seen += 1;
            assert!(
                matches!(sent.as_slice(), [MatrixCmd::IgnoreUser { .. }]),
                "{window} at {size:?}: {sent:?}\n{}",
                screen.text()
            );
        }
        assert!(seen > 0, "{size:?}");
    }
}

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
fn no_chat_yet() -> [(&'static str, Screen, Open, &'static str); 2] {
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
fn there_is_no_chat(screen: &mut Screen) {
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
fn preview(membership: PreviewMembership) -> RoomPreview {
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

/// Whatever the question says is lost, with messages that are caught or not.
#[test]
fn a_second_tap_on_log_out_logs_out() {
    // The last ones: where the settings just about fit.
    let sizes = SIZES.into_iter().chain([(136, 10), (41, 58), (41, 64)]);
    for size in sizes {
        for unsent in [false, true] {
            for backup in [BackupStatus::Enabled, BackupStatus::Inactive] {
                for selected in [Setting::Profile, Setting::Sessions, Setting::Logout] {
                    log_out(size, unsent, backup, selected);
                }
            }
        }
    }
}

/// Two taps on "Log out" in the settings, opened at the row `selected`.
fn log_out(size: (u16, u16), unsent: bool, backup: BackupStatus, selected: Setting) {
    let mut screen = Screen::new(size);
    let app = &mut screen.app;
    if unsent {
        let room = app.active;
        app.rooms[room].messages[0].state = SendState::Sending;
    }
    app.on_matrix(MatrixEvent::Security(Security {
        backup,
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    let menu = SettingsMenu::select_on(selected, false, Platform::Browser);
    app.modal = Some(Modal::Settings(menu));
    screen.draw();
    let what = format!("{size:?}, unsent: {unsent}, {backup:?}, from {selected:?}");
    let question = screen.asks("logs out");
    let sent = screen.tap_twice("Log out", &question, |screen| {
        let sent = screen.sent();
        let [
            MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request }),
            MatrixCmd::AskQueued { .. },
        ] = sent.as_slice()
        else {
            panic!("{what}: {sent:?}");
        };
        let request = *request;
        let caught = true;
        let answer = DevicesEvent::CatchesAfterLogout { request, caught };
        screen.app.on_matrix(MatrixEvent::Devices(answer));
        screen.draw();
    });
    let Some(sent) = sent else {
        assert_ne!(selected, Setting::Logout, "{what}\n{}", screen.text());
        return;
    };
    assert!(
        matches!(sent.as_slice(), [MatrixCmd::Logout]),
        "{what}: {sent:?}\n{}",
        screen.text()
    );
}

/// What became of this device's own keys is told in a window that stays, and comes by itself.
/// While "Log out" asks, it waits: the question stands, and the next press answers it. Taken
/// back with Esc, the window comes once nothing else is open.
#[test]
fn news_of_this_devices_keys_waits_while_log_out_asks() {
    for size in SIZES {
        for found in [OwnKeys::SentAgain, OwnKeys::Lost] {
            let clock = GivenClock::start();
            let news = |own_keys| {
                MatrixEvent::Security(Security {
                    backup: BackupStatus::Enabled,
                    recovery: RecoveryStatus::Ready,
                    own_keys,
                    ..Security::default()
                })
            };
            let open = || {
                let mut screen = Screen::new(size);
                screen.app.on_matrix(news(OwnKeys::Gone));
                let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
                screen.app.modal = Some(Modal::Settings(menu));
                screen.draw();
                screen
            };
            let what = format!("{size:?}, {found:?}");

            let mut screen = open();
            let question = screen.asks("logs out");
            screen.tap(screen.find("Log out").unwrap());
            let sent = screen.sent();
            let [
                MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request }),
                MatrixCmd::AskQueued { .. },
            ] = sent.as_slice()
            else {
                panic!("{what}: {sent:?}");
            };
            let (request, caught) = (*request, true);
            let answer = DevicesEvent::CatchesAfterLogout { request, caught };
            screen.app.on_matrix(MatrixEvent::Devices(answer));
            screen.app.on_matrix(news(found));
            screen.app.tell_later_tick();
            screen.draw();
            assert_eq!(screen.app.window_asks(), Some(About::Logout), "{what}");
            assert!(
                screen.find(&question).is_some(),
                "{what}\n{}",
                screen.text()
            );
            // (The rows above can take fewer lines now.)
            screen.app.clicks_apart();
            screen.tap(screen.find("Log out").unwrap());
            let sent = screen.sent();
            assert!(
                matches!(sent.as_slice(), [MatrixCmd::Logout]),
                "{what}: {sent:?}\n{}",
                screen.text()
            );

            let mut screen = open();
            screen.tap(screen.find("Log out").unwrap());
            screen.app.on_matrix(news(found));
            screen.draw();
            assert_eq!(screen.app.window_asks(), Some(About::Logout), "{what}");
            for _ in 0..3 {
                if matches!(screen.app.modal, Some(Modal::Settings(_))) {
                    screen.key(KeyCode::Esc);
                }
            }
            assert!(screen.app.modal.is_none(), "{what}\n{}", screen.text());
            clock.pass(Duration::from_secs(10));
            screen.app.tell_later_tick();
            screen.draw();
            let text = match found {
                OwnKeys::Lost => crate::verify::KEYS_LOST,
                _ => crate::verify::KEYS_SENT_AGAIN,
            };
            assert!(
                matches!(&screen.app.modal, Some(Modal::Toast(note)) if note.text == text),
                "{what}\n{}",
                screen.text()
            );
        }
    }
}

/// Pressed on the last line of the list, with the account's name out of sight below it: the
/// question that would stand on that line is with the words then.
#[test]
fn log_out_asks_where_it_can_be_read_at_every_height() {
    let mut below = 0;
    for width in [36, 41, 45, 52, 60, 80] {
        for height in 8..=70 {
            let mut screen = Screen::new((width, height));
            let menu = SettingsMenu::select_on(Setting::Theme, false, Platform::Browser);
            screen.app.modal = Some(Modal::Settings(menu));
            screen.draw();
            let Some((column, row)) = screen.find("Log out") else {
                continue;
            };
            let target = screen.app.hits.at(column, row);
            below += usize::from(screen.app.hits.at(column, row + 1) != target);
            screen.tap((column, row));
            let question = screen.asks("logs out");
            assert_eq!(
                ui::question_words(&screen.app).as_deref(),
                Some(question.as_str())
            );
            let text = screen.text();
            let words: Vec<&str> = text
                .split([' ', '│', '"', '\n', '▲', '▼'])
                .filter(|word| !word.is_empty())
                .collect();
            let words = words.join(" ");
            assert!(words.contains(&question), "{width}x{height}\n{text}");
            // The way out stands behind it where one line has room for both. (Beside the label
            // there is less than below it, and below the list more than in the row.)
            let whole = words.contains(&format!("{question} · Esc stays"));
            let narrow = [36, 52, 60].contains(&width);
            assert!(whole || narrow, "{width}x{height}\n{text}");
            assert_eq!(
                whole,
                words.contains("· Esc stay"),
                "{width}x{height}\n{text}"
            );
        }
    }
    assert!(below > 0);
}

/// Where the settings have no line for the question, it is not asked, and a second tap does
/// not log out.
#[test]
fn log_out_does_not_ask_where_it_cannot_be_read() {
    // (Its row has all three rows there: none is left for what is lost.)
    let mut screen = with_losses((22, 8), true, Setting::Logout, LOSES[0]);
    let at = screen.find("Log out").unwrap();
    for _ in 0..3 {
        screen.tap(at);
        assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
        screen.app.clicks_apart();
    }
    let sent = screen.sent();
    assert!(!sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
    // With more room it is asked as anywhere.
    screen.resize((22, 23));
    let at = screen.find("Log out").unwrap();
    screen.tap(at);
    assert!(ui::question_words(&screen.app).is_some());
}

/// Tapped on a line of a long address, with "Log out" itself above the upper edge of a low
/// window: it asks on the lines of its row.
#[test]
fn log_out_asks_in_its_row_also_when_its_label_is_above_the_edge() {
    let mut asked = 0;
    for size in [(41, 8), (41, 9), (41, 12), (60, 8)] {
        for notches in 1..4 {
            let mut screen = Screen::new(size);
            screen.app.user_id = Some(format!("@{}:example.org", "alice-".repeat(20)));
            let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
            screen.app.modal = Some(Modal::Settings(menu));
            screen.draw();
            for _ in 0..notches {
                screen.app.on_event(InputEvent::Scroll {
                    column: size.0 / 2,
                    row: 2,
                    lines: 1,
                });
                screen.draw();
            }
            if screen.find("Log out").is_some() {
                continue;
            }
            let Some(at) = screen.find("alice-") else {
                continue;
            };
            screen.tap(at);
            let what = format!("{size:?}, {notches} lines down\n{}", screen.text());
            if ui::question_words(&screen.app).is_none() {
                continue;
            }
            asked += 1;
            assert!(screen.find(&screen.asks("logs out")).is_some(), "{what}");
            let target = screen.app.hits.at(at.0, at.1);
            assert!(
                matches!(target, Some(HitId::Setting(..))),
                "{target:?}, {what}"
            );
        }
    }
    assert!(asked > 0);
}

/// The settings at "Log out" in a window of this size, with an address of this many times six
/// letters, scrolled down by so many lines. The logout would lose something, which takes lines
/// of its own.
fn at_log_out(size: (u16, u16), bar: bool, address: usize, down: usize) -> Screen {
    let mut screen = Screen::new(size);
    let room = screen.app.active;
    screen.app.rooms[room].messages[0].state = SendState::Sending;
    screen.app.on_matrix(MatrixEvent::Security(Security {
        backup: BackupStatus::Inactive,
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    screen.app.user_id = Some(format!("@{}:example.org", "alice-".repeat(address)));
    let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
    screen.app.modal = Some(Modal::Settings(menu));
    turn_to(&mut screen, size, bar);
    for _ in 0..down {
        screen.app.on_event(InputEvent::Scroll {
            column: size.0 / 2,
            row: 2,
            lines: 1,
        });
        screen.draw();
    }
    screen
}

/// All messages are sent, and the keys are backed up.
fn loses_nothing(screen: &mut Screen) {
    let room = screen.app.active;
    screen.app.rooms[room].messages[0].state = SendState::Sent;
    screen.app.on_matrix(MatrixEvent::Security(Security {
        backup: BackupStatus::Enabled,
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    assert_eq!(screen.app.logout_losses(), None);
    screen.draw();
}

/// Another size, with the key bar or without it, which takes rows of its own.
fn turn_to(screen: &mut Screen, (width, height): (u16, u16), bar: bool) {
    screen.app.set_key_bar(bar);
    screen.terminal.backend_mut().resize(width, height);
    screen.app.on_event(InputEvent::Resize(width, height));
    screen.draw();
}

fn shows_a_setting(screen: &Screen) -> bool {
    let targets = screen.app.hits.entries();
    targets
        .iter()
        .any(|(_, target)| matches!(target, HitId::Setting(..)))
}

/// Tapped on a line of a long address, with its label above the edge; then the settings above
/// take more lines, and the whole row is below the window. The question is over, and what
/// there is of the settings is seen.
#[test]
fn log_out_asks_no_more_when_its_row_goes_out_of_sight() {
    let narrower: fn(&mut Screen, bool) = |screen, bar| turn_to(screen, (41, 8), bar);
    let trouble: fn(&mut Screen, bool) = |screen, _| {
        let trouble = SyncTrouble {
            why: "the server did not answer ".repeat(20),
            at: "12:34".into(),
            in_a_row: 3,
            reload: false,
        };
        screen.app.on_matrix(MatrixEvent::SyncTrouble(trouble));
        screen.draw();
    };
    for (then, what) in [(narrower, "a narrower window"), (trouble, "a longer row")] {
        for bar in [false, true] {
            let mut screen = at_log_out((60, 8), bar, 40, 1);
            // (Its row has all lines of the window: there is none for what would be lost.)
            loses_nothing(&mut screen);
            assert!(screen.find("Log out").is_none(), "{}", screen.text());
            let at = screen.find("alice-").unwrap();
            screen.tap(at);
            assert!(ui::question_words(&screen.app).is_some());
            assert!(screen.find(&screen.asks("logs out")).is_some());
            then(&mut screen, bar);
            let what = format!("{what}, key bar: {bar}\n{}", screen.text());
            assert!(shows_a_setting(&screen), "{what}");
            assert_eq!(ui::question_words(&screen.app), None, "{what}");
            assert!(screen.find(&screen.asks("logs out")).is_none(), "{what}");
            // The next Enter only brings the row back.
            screen.app.clicks_apart();
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(!sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
            assert!(screen.find("› Log out").is_some(), "{}", screen.text());
        }
    }
}

/// From a window with room for all settings into a low one, and from a narrow one into one that
/// is wider and lower, where the address takes fewer lines.
#[test]
fn log_out_is_followed_with_its_question_into_a_lower_window() {
    for (address, before, after) in [
        (1, (80, 40), (80, 10)),
        (1, (80, 40), (80, 8)),
        (1, (80, 60), (80, 10)),
        (8, (22, 12), (26, 6)),
        (20, (22, 12), (26, 6)),
    ] {
        let mut screen = at_log_out(before, false, address, 0);
        screen.key(KeyCode::Enter);
        let what = format!("{before:?}\n{}", screen.text());
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        turn_to(&mut screen, after, false);
        let what = format!("{before:?}, then {after:?}\n{}", screen.text());
        assert!(screen.find("› Log out").is_some(), "{what}");
    }
}

/// However the settings are scrolled and wherever "Log out" was tapped: the question never
/// stands over all rows, and while it is open its first words are on the screen.
#[test]
fn the_question_of_log_out_leaves_a_row_in_every_window_that_changes() {
    const FIRST: [(u16, u16); 6] = [(60, 8), (41, 8), (41, 12), (22, 12), (80, 24), (36, 23)];
    const THEN: [(u16, u16); 7] = [
        (41, 8),
        (26, 6),
        (22, 8),
        (60, 8),
        (100, 8),
        (80, 9),
        (41, 23),
    ];
    let mut asked = 0;
    for before in FIRST {
        for after in THEN {
            for (address, down) in [(1, 0), (8, 1), (20, 0), (20, 2), (40, 1), (40, 4)] {
                for bar in [false, true] {
                    let mut screen = at_log_out(before, bar, address, down);
                    // The lowest line of its row that is on the screen.
                    let row = (0..before.1).rev().find_map(|y| {
                        let at = (before.0 / 2, y);
                        let target = screen.app.hits.at(at.0, at.1);
                        matches!(target, Some(HitId::Setting(..))).then_some(at)
                    });
                    let Some(at) = row else {
                        continue;
                    };
                    screen.tap(at);
                    asked += usize::from(ui::question_words(&screen.app).is_some());
                    for size in [after, before] {
                        turn_to(&mut screen, size, bar);
                        if screen.app.hits.last_rect_of(HitId::PopupEscape).is_none() {
                            // Too low for the settings.
                            continue;
                        }
                        let what = format!(
                            "{before:?}, then {size:?}, address {address}, {down} down, \
                             key bar: {bar}\n{}",
                            screen.text()
                        );
                        assert!(shows_a_setting(&screen), "{what}");
                        if let Some(words) = ui::question_words(&screen.app) {
                            let (first, _) = words.split_once(" logs").unwrap();
                            assert!(screen.find(first).is_some(), "{what}");
                        }
                    }
                }
            }
        }
    }
    assert!(asked >= 200, "{asked}");
}

/// Asked in a wide window, which then gets narrow and low (a phone is turned, its keyboard
/// comes up): the settings above take more lines now, and "Log out" is in sight with its
/// question all the same. Where the question has no room, it is over.
#[test]
fn log_out_stays_in_sight_with_its_question_when_the_window_gets_low() {
    let mut asked = 0;
    for before in [(88, 12), (100, 14), (80, 24), (60, 20), (41, 40)] {
        for after in [
            (41, 8),
            (41, 9),
            (41, 12),
            (36, 8),
            (36, 23),
            (22, 8),
            (80, 9),
        ] {
            let mut screen = Screen::new(before);
            let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
            screen.app.modal = Some(Modal::Settings(menu));
            screen.draw();
            screen.key(KeyCode::Enter);
            let question = screen.asks("logs out");
            assert!(screen.find(&question).is_some(), "{}", screen.text());
            screen.resize(after);
            let what = format!("{before:?}, then {after:?}\n{}", screen.text());
            let row = screen.find("› Log out");
            assert!(row.is_some(), "{what}");
            let Some(words) = ui::question_words(&screen.app) else {
                continue;
            };
            asked += 1;
            assert!(words_in_window(&screen).contains(&words), "{what}");
            screen.sent();
            screen.app.clicks_apart();
            screen.tap(row.unwrap());
            let sent = screen.sent();
            assert!(matches!(sent.as_slice(), [MatrixCmd::Logout]), "{what}");
        }
    }
    assert!(asked >= 25, "{asked}");
}

/// What a logout loses: messages that wait to be sent, drafts, the keys without a backup, and
/// the stores of earlier logins.
#[derive(Clone, Copy, Debug)]
struct Loses {
    unsent: Queued,
    drafts: usize,
    keys: bool,
    stores: usize,
}

const LOSES: [Loses; 11] = {
    let nothing = Loses {
        unsent: Queued::Nothing,
        drafts: 0,
        keys: false,
        stores: 0,
    };
    [
        Loses {
            unsent: Queued::Something(0),
            ..nothing
        },
        Loses {
            keys: true,
            ..nothing
        },
        Loses {
            stores: 1,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(0),
            keys: true,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(0),
            keys: true,
            stores: 2,
            ..nothing
        },
        Loses {
            unsent: Queued::Unknown,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(12),
            ..nothing
        },
        Loses {
            unsent: Queued::Unknown,
            keys: true,
            stores: 2,
            ..nothing
        },
        Loses {
            drafts: 12,
            ..nothing
        },
        Loses {
            unsent: Queued::Something(12),
            drafts: 12,
            keys: true,
            stores: 2,
        },
        Loses {
            unsent: Queued::Unknown,
            drafts: 2,
            keys: true,
            stores: 2,
        },
    ]
};

/// The settings at `setting` in a window of this size, for an account that has all that to lose.
fn with_losses(size: (u16, u16), bar: bool, setting: Setting, loses: Loses) -> Screen {
    let mut screen = Screen::new(size);
    match loses.unsent {
        // (The app sees it in the open room, and nobody has counted.)
        Queued::Something(0) => {
            let room = screen.app.active;
            screen.app.rooms[room].messages[0].state = SendState::Sending;
            if loses.drafts > 0 {
                hears(&mut screen.app, Queued::Nothing, loses.drafts);
            }
        }
        queued => hears(&mut screen.app, queued, loses.drafts),
    }
    screen.app.on_matrix(MatrixEvent::Security(Security {
        backup: match loses.keys {
            true => BackupStatus::Inactive,
            false => BackupStatus::Enabled,
        },
        recovery: RecoveryStatus::Ready,
        ..Security::default()
    }));
    screen
        .app
        .on_matrix(MatrixEvent::EarlierStores(loses.stores));
    let menu = SettingsMenu::select_on(setting, false, Platform::Browser);
    screen.app.modal = Some(Modal::Settings(menu));
    turn_to(&mut screen, size, bar);
    screen.sent();
    screen
}

/// Where the open window has its rows. `None` where the screen has no room for one.
fn inner_window(screen: &Screen) -> Option<Rect> {
    let last_row = screen.app.hits.last_rect_of(HitId::PopupEscape)?;
    // (The key bar has such a target, too.)
    let is_window = |(at, target): &&(Rect, HitId)| {
        *target == HitId::Overlay && at.bottom() == last_row.bottom()
    };
    let (window, _) = screen.app.hits.entries().iter().find(is_window)?;
    Some(window.inner(Margin::new(2, 1)))
}

/// The first row of the open window: its frame, with the title.
fn title_of_window(screen: &Screen) -> String {
    let buffer = screen.terminal.backend().buffer();
    let window = inner_window(screen).unwrap_or_default();
    let columns = window.left()..window.right();
    let above = window.y.saturating_sub(1);
    columns.map(|x| buffer[(x, above)].symbol()).collect()
}

/// The words in the open window, one space between them.
fn words_in_window(screen: &Screen) -> String {
    let buffer = screen.terminal.backend().buffer();
    let window = inner_window(screen).unwrap_or_default();
    let mut words = String::new();
    for y in window.top()..window.bottom() {
        for x in window.left()..window.right() {
            words.push_str(buffer[(x, y)].symbol());
        }
        words.push(' ');
    }
    // (Without the marks at the edges beyond which there are more rows.)
    let words = words.split(|c: char| c.is_whitespace() || "▲▼".contains(c));
    let words = words.filter(|word| !word.is_empty()).collect::<Vec<_>>();
    words.join(" ")
}

/// The question before a logout stands in the window, with what is lost: in full or in short,
/// which is returned. Nothing covers a part of it.
fn reads_all_that_is_lost(screen: &Screen, what: &str) -> bool {
    let words = words_in_window(screen);
    let question = screen.asks("logs out");
    assert!(words.contains(&question), "{what}");
    let whole = words.contains(&format!("{question} · Esc stays"));
    assert_eq!(whole, words.contains("· Esc"), "{what}");
    let in_full = words.contains(&screen.app.logout_losses().unwrap());
    let short = screen.app.logout_losses_in_short().unwrap();
    assert_ne!(in_full, words.contains(&short), "{what}");
    in_full
}

/// How many rows the settings have for a question before the logout and what is lost, where all
/// other rows give way, and how many they need: in full, and in short.
fn rows_for_losses(screen: &Screen) -> (usize, [usize; 2]) {
    let Some(window) = inner_window(screen) else {
        return (0, [1, 1]);
    };
    let is_its = |y: &u16| match screen.app.hits.at(window.x, *y) {
        Some(HitId::Setting(index, _)) => Setting::ALL[index] == Setting::Logout,
        _ => false,
    };
    let others = (window.top()..window.bottom()).filter(|y| !is_its(y));
    let rows = |text: &str| crate::text::wrap_at_spaces(text, usize::from(window.width)).len();
    // The question itself is in its row, or needs rows, too.
    let question = screen.asks("logs out");
    let in_row = screen.find(&question[..9]).is_some_and(|(_, y)| is_its(&y));
    let whole = format!("{question} · Esc stays");
    let question = match in_row {
        true => 0,
        false if crate::text::width(&whole) <= usize::from(window.width) => 1,
        false => rows(&question),
    };
    let app = &screen.app;
    let losses = [app.logout_losses(), app.logout_losses_in_short()];
    let needed = losses.map(|losses| question + rows(&losses.unwrap()));
    (others.count(), needed)
}

/// A yes counts only to what can be read, all of it. And no frame says that the next press logs
/// out where it does not. It asks wherever there is room, in full if there is room for that.
#[test]
fn log_out_asks_only_where_all_that_is_lost_can_be_read() {
    let mut asked = [0; LOSES.len()];
    for (width, height) in [22, 30, 41, 60, 80, 100]
        .into_iter()
        .flat_map(|width| (5..=16).map(move |height| (width, height)))
    {
        for (at, loses) in LOSES.into_iter().enumerate() {
            for bar in [false, true] {
                let mut screen = with_losses((width, height), bar, Setting::Logout, loses);
                screen.key(KeyCode::Enter);
                let what = format!(
                    "{width}x{height}, key bar: {bar}, {loses:?}\n{}",
                    screen.text()
                );
                let asks = ui::question_words(&screen.app).is_some();
                let (rows, [in_full, in_short]) = rows_for_losses(&screen);
                if asks {
                    asked[at] += 1;
                    let reads_in_full = reads_all_that_is_lost(&screen, &what);
                    assert_eq!(reads_in_full, in_full <= rows, "{what}");
                } else {
                    let words = words_in_window(&screen);
                    assert!(!words.contains("logs out"), "{what}");
                    assert!(in_short > rows, "{what}");
                }
                screen.key(KeyCode::Enter);
                let sent = screen.sent();
                let logs_out = sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout));
                assert_eq!(logs_out, asks, "{what}");
            }
        }
    }
    assert!(asked.iter().all(|asked| *asked >= 80), "{asked:?}");
}

/// "Log out", highlighted for Enter or `tapped` at the end of the settings, asks with all that is
/// lost, and logs out.
fn asks_and_logs_out(size: (u16, u16), bar: bool, loses: Loses, tapped: bool) {
    let mut screen = match tapped {
        true => scrolled_to_log_out(size, bar, loses),
        false => with_losses(size, bar, Setting::Logout, loses),
    };
    let at = screen.find("Log out");
    let press = |screen: &mut Screen| match tapped {
        true => screen.tap(at.unwrap()),
        false => screen.key(KeyCode::Enter),
    };
    press(&mut screen);
    let what = format!("{size:?}, {loses:?}, tapped: {tapped}\n{}", screen.text());
    assert!(ui::question_words(&screen.app).is_some(), "{what}");
    match screen.app.logout_losses() {
        Some(_) => drop(reads_all_that_is_lost(&screen, &what)),
        None => assert!(
            words_in_window(&screen).contains(&screen.asks("logs out")),
            "{what}"
        ),
    }
    screen.sent();
    screen.app.clicks_apart();
    press(&mut screen);
    let sent = screen.sent();
    let logs_out = sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout));
    assert!(logs_out, "{what}");
}

/// The question on the uppermost row, beside the label, and more rows above that: the mark for
/// them stands beside the question.
#[test]
fn the_mark_for_more_settings_covers_no_word_of_the_question() {
    let mut seen = 0;
    for (width, height) in (56..=64).flat_map(|width| (8..=16).map(move |height| (width, height))) {
        for loses in LOSES {
            for bar in [false, true] {
                let mut screen = with_losses((width, height), bar, Setting::Logout, loses);
                screen.key(KeyCode::Enter);
                let what = format!("{width}x{height}\n{}", screen.text());
                let Some(window) = inner_window(&screen) else {
                    continue;
                };
                let buffer = screen.terminal.backend().buffer();
                let mark = buffer[(window.right() - 1, window.y)].symbol();
                let row = screen.find("› Log out").unwrap().1;
                if ui::question_words(&screen.app).is_some() && row == window.y && mark == "▲" {
                    seen += 1;
                    reads_all_that_is_lost(&screen, &what);
                }
            }
        }
    }
    assert!(seen > 0);
}

/// A phone with its keyboard open, held sideways and upright: whatever is lost.
#[test]
fn log_out_can_be_answered_over_a_phones_keyboard_whatever_is_lost() {
    for size in [(100, 8), (100, 14), (41, 12)] {
        for tapped in [false, true] {
            for (stores, drafts) in (0..3).flat_map(|n| [(n, 0), (n, 1), (n, 12)]) {
                for (unsent, keys) in [
                    Queued::Nothing,
                    Queued::Something(0),
                    Queued::Something(12),
                    Queued::Unknown,
                ]
                .into_iter()
                .flat_map(|unsent| [(unsent, false), (unsent, true)])
                {
                    let loses = Loses {
                        unsent,
                        drafts,
                        keys,
                        stores,
                    };
                    asks_and_logs_out(size, true, loses, tapped);
                }
            }
        }
    }
}

/// Where the settings have three rows on such a phone, "Log out" has two of them. There is one
/// for the question and one for what is lost, if that is one thing.
#[test]
fn log_out_can_be_answered_in_three_rows_where_one_thing_is_lost() {
    let nothing = Loses {
        unsent: Queued::Nothing,
        drafts: 0,
        keys: false,
        stores: 0,
    };
    let one_thing = [0, 1, 2, 5, 6, 8].map(|at| LOSES[at]);
    for loses in [nothing].into_iter().chain(one_thing) {
        for width in [34, 36, 38, 40, 41] {
            for height in [8, 11, 13, 14, 15] {
                for tapped in [false, true] {
                    asks_and_logs_out((width, height), true, loses, tapped);
                }
            }
        }
    }
}

#[test]
fn what_a_logout_loses_is_said_in_few_words_too() {
    let words = |unsent, keys, stores| {
        let loses = Loses {
            unsent,
            drafts: 0,
            keys,
            stores,
        };
        let screen = with_losses((80, 24), false, Setting::Logout, loses);
        screen.app.logout_losses_in_short()
    };
    let (none, some) = (Queued::Nothing, Queued::Something(0));
    assert_eq!(words(none, false, 0), None);
    for (loses, says) in [
        (words(some, false, 0), "Lost: unsent messages"),
        (words(none, true, 0), "Lost: keys (no backup)"),
        (words(none, false, 1), "Lost: 1 old store"),
        (
            words(some, true, 0),
            "Lost: unsent messages, keys (no backup)",
        ),
        (
            words(Queued::Something(3), true, 2),
            "Lost: 3 unsent messages, keys (no backup), 2 old stores",
        ),
        (
            words(Queued::Unknown, true, 2),
            "Lost: maybe unsent messages, keys (no backup), 2 old stores",
        ),
    ] {
        assert_eq!(loses.as_deref(), Some(says));
    }
}

/// The settings at their end, with the rows as they are for another setting.
fn scrolled_to_log_out(size: (u16, u16), bar: bool, loses: Loses) -> Screen {
    let mut screen = with_losses(size, bar, Setting::Theme, loses);
    for _ in 0..80 {
        screen.app.on_event(InputEvent::Scroll {
            column: size.0 / 2,
            row: 2,
            lines: 1,
        });
        screen.draw();
    }
    screen
}

/// A tap on "Log out" asks wherever Enter on it does. The row keeps its place under the finger
/// if the question has room there. Where it has to move, nothing else is hit at its old place.
#[test]
fn log_out_asks_by_a_tap_wherever_it_asks_by_enter() {
    let (mut asked, mut moved, mut covered) = (0, 0, 0);
    for (width, height) in [22, 30, 35, 37, 41, 60, 80]
        .into_iter()
        .flat_map(|width| (6..=16).map(move |height| (width, height)))
    {
        for loses in LOSES {
            for bar in [false, true] {
                let mut entered = with_losses((width, height), bar, Setting::Logout, loses);
                entered.key(KeyCode::Enter);
                let mut tapped = scrolled_to_log_out((width, height), bar, loses);
                let Some(at) = tapped.find("Log out") else {
                    continue;
                };
                tapped.tap(at);
                let what = format!("{width}x{height}, {bar}, {loses:?}\n{}", tapped.text());
                let asks = ui::question_words(&tapped.app).is_some();
                let enter_asks = ui::question_words(&entered.app).is_some();
                assert_eq!(asks, enter_asks, "{what}");
                if !asks {
                    continue;
                }
                asked += 1;
                reads_all_that_is_lost(&tapped, &what);
                if tapped.find("Log out") != Some(at) {
                    moved += 1;
                    covered += usize::from(tap_where_log_out_was(&mut tapped, at, &what));
                }
            }
        }
    }
    let what = format!("{asked}, {moved} moved, {covered} of them away");
    assert!(asked >= 300 && moved < asked / 4 && covered > 0, "{what}");
}

/// The question has room in the row, which stays, and another tap there answers it.
#[test]
fn log_out_stays_under_the_finger_where_its_question_has_room() {
    for (size, bar) in [((35, 10), false), ((37, 11), false)] {
        let mut screen = scrolled_to_log_out(size, bar, LOSES[3]);
        let at = screen.find("Log out").unwrap();
        screen.tap(at);
        let what = format!("{size:?}\n{}", screen.text());
        assert_eq!(screen.find("Log out"), Some(at), "{what}");
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        reads_all_that_is_lost(&screen, &what);
        screen.sent();
        screen.app.clicks_apart();
        screen.tap(at);
        assert!(logs_out(&screen.sent()), "{what}");
    }
}

/// Where the row had to move for the question, words stand at its old place, or a line of the
/// row does. Another tap there does nothing, or answers.
fn tap_where_log_out_was(screen: &mut Screen, before: (u16, u16), what: &str) -> bool {
    let after = screen.find("Log out").unwrap();
    let its = screen.app.hits.at(after.0, after.1);
    let there = screen.app.hits.at(before.0, before.1);
    if there == its {
        return false;
    }
    assert_eq!(there, Some(HitId::Overlay), "{what}");
    screen.sent();
    let text = screen.text();
    for _ in 0..2 {
        screen.app.clicks_apart();
        screen.tap(before);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{what}: {sent:?}");
        assert_eq!(screen.text(), text);
    }
    // The question is still there, and the row answers it.
    screen.app.clicks_apart();
    screen.tap(after);
    assert!(logs_out(&screen.sent()), "{what}");
    true
}

fn logs_out(sent: &[MatrixCmd]) -> bool {
    sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout))
}

/// In a window of another size what is lost may stand there in short, or in full again: it is
/// the same, so the answer to it counts at once.
#[test]
fn what_a_logout_loses_is_no_news_in_fewer_words() {
    let (large, low) = ((100, 40), (100, 8));
    // (One loss alone has room in both.)
    let several = LOSES[3..].iter().filter(|loses| loses.keys);
    for (before, after) in [(large, low), (low, large)] {
        for loses in several.clone() {
            let mut screen = with_losses(before, true, Setting::Logout, *loses);
            screen.key(KeyCode::Enter);
            let in_full = reads_all_that_is_lost(&screen, &screen.text());
            assert_eq!(in_full, before == large, "{}", screen.text());
            turn_to(&mut screen, after, true);
            let in_full = reads_all_that_is_lost(&screen, &screen.text());
            assert_eq!(in_full, after == large, "{}", screen.text());
            screen.sent();
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
        }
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

/// Another button than the one that asks is no answer: the question about an address goes,
/// and is not there again when the change is through.
#[test]
fn a_question_about_an_address_goes_when_something_else_is_pressed() {
    let mut screen = Screen::open(
        (41, 23),
        "extra: room info addresses confirm populated",
        |_| (),
    );
    assert!(ui::question_words(&screen.app).is_some());
    let other = HitId::Do(Action::Manage(Click::AddressPublishAlt(3)));
    let rect = screen.app.hits.rect_of(other);
    let Some(rect) = rect else {
        panic!("{}", screen.text());
    };
    screen.tap((rect.x, rect.y));
    assert_eq!(screen.sent().len(), 1);
    let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
        panic!("room info");
    };
    assert!(info.busy.take().is_some());
    screen.draw();
    assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
}

/// The entry of the open menu that is selected.
fn open_at(screen: &Screen) -> usize {
    match &screen.app.modal {
        Some(Modal::Menu(menu)) => menu.selected,
        _ => panic!("menu"),
    }
}

/// The menu of a message stands where it was opened; when the window gets lower, its
/// entries scroll.
#[test]
fn a_second_tap_on_delete_deletes_also_when_the_window_got_lower() {
    for (before, after) in [
        ((41, 31), (41, 12)),
        ((80, 24), (80, 9)),
        ((80, 24), (80, 24)),
    ] {
        let mut screen = Screen::new(before);
        let own = screen
            .app
            .messages()
            .iter()
            .rposition(|message| message.own)
            .unwrap();
        let room = screen.app.active;
        screen.app.rooms[room].messages[own].item = Some(ItemRef::Event("$own".into()));
        screen.app.timeline.selected = Some(own);
        screen.app.set_focus(super::Pane::Timeline);
        screen.draw();
        screen.app.open_menu_by_key();
        screen.draw();
        screen.resize(after);
        // From the end up until it is in sight ("Delete with a reason…" stands below it).
        screen.key(KeyCode::End);
        while screen.find("Delete  ").is_none() {
            screen.key(KeyCode::Up);
            assert_ne!(open_at(&screen), 0, "{after:?}\n{}", screen.text());
        }
        let sent = screen
            .tap_twice("Delete  ", "Again to delete", |_| ())
            .unwrap();
        assert!(
            matches!(sent.as_slice(), [MatrixCmd::Redact { .. }]),
            "{after:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// The last admin is asked before they give it up. The question takes the heading's row, so
/// that the options stay where they are.
#[test]
fn a_second_tap_on_the_same_role_gives_up_the_last_admins() {
    for size in SIZES {
        let mut screen = Screen::open(size, "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(InfoRow::Member(0));
            let me = &mut info.details.as_mut().unwrap().members[0];
            me.role_editable = true;
            let me = me.clone();
            info.on_top = OnTop::Roles(RoleChooser::new(
                &Person::from_member(&me, true),
                Own {
                    creator: true,
                    level: 100,
                    admins: 1,
                },
            ));
        });
        for _ in 0..2 {
            screen.key(KeyCode::Down);
        }
        let last_admin = match screen.app.key_bar {
            true => "Last admin! Tap again",
            false => "Last admin! Press Enter again",
        };
        let sent = screen.tap_twice("Default (0)", last_admin, |_| ());
        let sent = sent.unwrap_or_else(|| panic!("{size:?}\n{}", screen.text()));
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Manage(ManageCmd::SetRole { .. })]
            ),
            "{size:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// An entry of a message's menu that opens a window with a question.
const ASKS_IN_A_WINDOW: &str = "Delete with a reason";

/// Selects an own message.
fn select_own(screen: &mut Screen) {
    let room = screen.app.active;
    let messages = &mut screen.app.rooms[room].messages;
    let own = messages.iter().rposition(|message| message.own).unwrap();
    messages[own].item = Some(ItemRef::Event("$own".into()));
    screen.app.timeline.selected = Some(own);
    screen.app.set_focus(super::Pane::Timeline);
    screen.draw();
}

/// The menu of an own message, with [`ASKS_IN_A_WINDOW`] selected.
fn with_a_menu(size: (u16, u16)) -> Screen {
    let mut screen = Screen::new(size);
    select_own(&mut screen);
    screen.app.open_menu_by_key();
    screen.draw();
    screen.key(KeyCode::End);
    loop {
        let Some(Modal::Menu(menu)) = &screen.app.modal else {
            panic!("{size:?}\n{}", screen.text());
        };
        if menu.items[menu.selected]
            .label
            .starts_with(ASKS_IN_A_WINDOW)
        {
            return screen;
        }
        assert_ne!(menu.selected, 0, "{size:?}\n{}", screen.text());
        screen.key(KeyCode::Up);
    }
}

/// A window that asks, opened with a click on an entry of a menu: the second one of a double
/// click neither answers it nor puts it away, wherever its buttons are.
#[test]
fn the_second_tap_of_a_double_one_settles_nothing_in_the_window_it_opened() {
    for size in SIZES {
        let mut screen = with_a_menu(size);
        let at = screen.find(ASKS_IN_A_WINDOW).unwrap();
        screen.tap(at);
        let asks = |screen: &Screen| matches!(screen.app.modal, Some(Modal::ReasonConfirm(_)));
        assert!(asks(&screen), "{size:?}\n{}", screen.text());
        screen.sent();
        for (column, row) in [at, (at.0 + 1, at.1), (at.0, at.1.saturating_sub(1))] {
            screen.app.click_right_after();
            screen.tap((column, row));
            let sent = screen.sent();
            assert!(sent.is_empty(), "{size:?}: {sent:?}");
            assert!(asks(&screen), "{size:?}\n{}", screen.text());
        }
    }
}

/// It is the second one of a double click only where the first one was: whoever goes on
/// elsewhere means that, however quickly. And a question that is long there has another click
/// answer it, also after one that was too quick.
#[test]
fn a_quick_tap_elsewhere_counts_and_a_later_one_answers() {
    let clock = GivenClock::start();
    let opened = || {
        Screen::open((80, 24), "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(InfoRow::Leave);
            info.reveal = true;
        })
    };
    let leaves = |sent: &[MatrixCmd]| {
        let leaves = |sent: &MatrixCmd| matches!(sent, MatrixCmd::Manage(ManageCmd::Leave { .. }));
        sent.iter().any(leaves)
    };
    let asks = |screen: &Screen| screen.app.asks_again().is_some();

    let mut screen = opened();
    let at = screen.find("Leave room").unwrap();
    screen.tap(at);
    assert!(asks(&screen), "{}", screen.text());
    let esc = screen.app.hits.rect_of(HitId::PopupEscape).unwrap();
    screen.tap((esc.x, esc.y));
    assert!(!asks(&screen), "{}", screen.text());

    let mut screen = opened();
    let at = screen.find("Leave room").unwrap();
    screen.tap(at);
    let quick = GUARD / 4;
    for _ in 0..3 {
        clock.pass(quick);
        screen.tap(at);
        let sent = screen.sent();
        assert!(!leaves(&sent), "{sent:?}");
        assert!(asks(&screen), "{}", screen.text());
    }
    // (Counted from the one that asked, not from the last.)
    clock.pass(quick);
    screen.tap(at);
    let sent = screen.sent();
    assert!(leaves(&sent), "{sent:?}\n{}", screen.text());
}

/// "Log out" on the form of an account that has to sign in again: what is kept here goes with
/// it, and the second one of a double tap does not do that.
#[test]
fn a_second_tap_on_log_out_at_the_login_logs_out_but_not_right_after_the_first() {
    let mut seen = 0;
    for size in SIZES {
        let mut screen = Screen::open(size, "extra: login reauth password", |app| {
            app.set_window_asks(None);
        });
        // (What is said there moves the button: it is looked for anew.)
        let button = |screen: &Screen| {
            let at = screen.app.hits.rect_of(HitId::Do(Action::LoginLogout))?;
            Some((at.x, at.y))
        };
        let Some(at) = button(&screen) else { continue };
        screen.tap(at);
        let Some(at) = button(&screen) else { continue };
        seen += 1;
        let out = |screen: &mut Screen| {
            let sent = screen.sent();
            sent.iter().any(|sent| matches!(sent, MatrixCmd::Logout))
        };
        assert!(screen.app.asks_again().is_some(), "{}", screen.text());
        screen.app.click_right_after();
        screen.tap(at);
        assert!(!out(&mut screen), "{size:?}");
        assert!(screen.app.asks_again().is_some(), "{}", screen.text());
        screen.app.clicks_apart();
        screen.tap(at);
        assert!(out(&mut screen), "{size:?}\n{}", screen.text());
    }
    assert!(seen > SIZES.len() / 2, "{seen}");
}

/// On the key bar the key beside is another key, which counts at once, also after one that
/// opened a window with a question. The same key right after that answers nothing.
#[test]
fn the_key_beside_the_one_that_asked_counts_at_once() {
    use crate::keybar::{BarKey, LatchState};

    let mut screen = with_a_menu((41, 23));
    let bar = |screen: &Screen, key: BarKey| {
        let at = screen.app.hits.rect_of(HitId::KeyBar(key));
        let at = at.unwrap_or_else(|| panic!("{key:?}\n{}", screen.text()));
        (at.x, at.y)
    };
    let asks = |screen: &Screen| matches!(screen.app.modal, Some(Modal::ReasonConfirm(_)));
    screen.tap(bar(&screen, BarKey::Enter));
    assert!(asks(&screen), "{}", screen.text());
    screen.sent();
    screen.app.click_right_after();
    let enter = bar(&screen, BarKey::Enter);
    screen.tap(enter);
    let sent = screen.sent();
    assert!(sent.is_empty(), "{sent:?}");
    assert!(asks(&screen), "{}", screen.text());
    let beside = bar(&screen, BarKey::Alt);
    assert!(beside.0.abs_diff(enter.0) <= 4, "{beside:?} {enter:?}");
    assert_eq!(screen.app.key_bar_latch.alt, LatchState::Off);
    screen.app.click_right_after();
    screen.tap(beside);
    assert_eq!(screen.app.key_bar_latch.alt, LatchState::Latched);
    assert!(asks(&screen), "{}", screen.text());
}

/// Nor is a key of the bar the second one of a double click on what stands right above it and
/// opened a window, though its other neighbours are.
#[test]
fn a_key_under_what_opened_a_question_counts_at_once() {
    use crate::keybar::BarKey;

    let mut screen = Screen::new((41, 23));
    let bar = screen.app.hits.rect_of(HitId::KeyBar(BarKey::Alt)).unwrap();
    let above = (bar.x, bar.y - 1);
    screen.tap(above);
    // (Nothing is there to click on: as if that had opened it.)
    assert!(screen.app.modal.is_none(), "{}", screen.text());
    select_own(&mut screen);
    screen.app.perform(Action::DeleteWithReason);
    screen.draw();
    let asks = matches!(screen.app.modal, Some(Modal::ReasonConfirm(_)));
    assert!(asks, "{}", screen.text());
    screen.app.click_right_after();
    assert!(screen.app.is_second_click(&click(above)));
    assert!(
        screen
            .app
            .is_second_click(&click((above.0 + 1, above.1 - 1)))
    );
    let bar = screen.app.hits.rect_of(HitId::KeyBar(BarKey::Alt)).unwrap();
    assert_eq!((bar.x, bar.y - 1), above, "{}", screen.text());
    assert!(!screen.app.is_second_click(&click((bar.x, bar.y))));
}

/// The same for a question in the window that was open already.
#[test]
fn the_key_that_asked_answers_nothing_right_after() {
    use crate::keybar::BarKey;

    let mut screen = Screen::open((41, 23), "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
    });
    let key = |screen: &Screen, key: BarKey| {
        let at = screen.app.hits.rect_of(HitId::KeyBar(key));
        let at = at.unwrap_or_else(|| panic!("{key:?}\n{}", screen.text()));
        (at.x, at.y)
    };
    let asks = |screen: &Screen| screen.app.asks_again().is_some();
    let enter = key(&screen, BarKey::Enter);
    screen.tap(enter);
    assert!(asks(&screen), "{}", screen.text());
    screen.sent();
    screen.app.click_right_after();
    screen.tap(enter);
    let sent = screen.sent();
    assert!(sent.is_empty(), "{sent:?}");
    assert!(asks(&screen), "{}", screen.text());
    screen.app.click_right_after();
    screen.tap(key(&screen, BarKey::Up));
    assert!(!asks(&screen), "{}", screen.text());
}

/// The page does not bring a finger on the key bar as a click, but as the key it stands for. Two
/// quick taps are a double tap all the same; a moment later, or with a key of a keyboard, the
/// question is answered.
#[test]
fn a_finger_on_the_key_bar_that_asked_answers_nothing_right_after() {
    use crate::keybar::BarKey;

    fn finger(screen: &mut Screen, key: BarKey) -> Vec<MatrixCmd> {
        if let Some(event) = screen.app.press_bar_key(key) {
            screen.app.on_event(event);
        }
        screen.draw();
        screen.sent()
    }
    let leaves = |sent: &[MatrixCmd]| !sent.is_empty();
    let asks = |screen: &Screen| screen.app.asks_again().is_some();
    for by_keyboard in [false, true] {
        let mut screen = Screen::open((41, 23), "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(InfoRow::Leave);
            info.reveal = true;
        });
        screen.sent();
        // (An arrow and back: a tap that asked nothing keeps none away.)
        finger(&mut screen, BarKey::Up);
        finger(&mut screen, BarKey::Down);
        for _ in 0..3 {
            let sent = finger(&mut screen, BarKey::Enter);
            assert!(!leaves(&sent), "{sent:?}");
            assert!(asks(&screen), "{}", screen.text());
            screen.app.click_right_after();
        }
        let sent = if by_keyboard {
            screen.key(KeyCode::Enter);
            screen.sent()
        } else {
            screen.app.clicks_apart();
            finger(&mut screen, BarKey::Enter)
        };
        assert!(leaves(&sent), "{}", screen.text());
    }
}

/// A new size keeps the question and brings its row into view: on a phone the first tap may
/// put the keyboard away.
#[test]
fn a_question_stays_open_in_a_window_of_another_size() {
    let mut screen = Screen::open((41, 23), "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
    });
    let at = screen.find("Leave room").unwrap();
    screen.tap(at);
    for size in [(41, 40), (41, 12), (90, 14), (41, 23)] {
        screen.resize(size);
        let asked = Some(About::Row(Confirm::Leave));
        assert_eq!(screen.app.window_asks(), asked, "{size:?}");
        assert!(screen.find("Leave room").is_some(), "{}", screen.text());
        assert!(screen.find(&screen.asks("to leave")).is_some());
    }
    let at = screen.find("Leave room").unwrap();
    screen.sent();
    screen.app.clicks_apart();
    screen.tap(at);
    assert_eq!(screen.sent().len(), 1);
}

/// How a key that stays down comes: the browser says that it does, and so may a terminal. In
/// most of these it looks like the same key pressed again and again.
const HELD: [(Platform, KeyEventKind); 3] = [
    (Platform::Browser, KeyEventKind::Repeat),
    (Platform::Terminal, KeyEventKind::Repeat),
    (Platform::Terminal, KeyEventKind::Press),
];

/// `key` stays down for some seconds after it was pressed: this is what comes of it then,
/// first after a pause.
fn hold(screen: &mut Screen, clock: &GivenClock, key: KeyEvent) {
    clock.pass(Duration::from_millis(500));
    for _ in 0..60 {
        screen.app.on_event(InputEvent::Key(key));
        screen.draw();
        clock.pass(Duration::from_millis(40));
    }
}

/// Enter does, and comes as `kind`.
fn hold_enter(screen: &mut Screen, clock: &GivenClock, kind: KeyEventKind) {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    hold(screen, clock, KeyEvent { kind, ..enter });
}

/// Whether what was sent does something that others see, or writes something.
fn acts(sent: &[MatrixCmd]) -> bool {
    sent.iter().any(|command| {
        matches!(
            command,
            MatrixCmd::IgnoreUser { .. }
                | MatrixCmd::UnignoreUser { .. }
                | MatrixCmd::ReportContent { .. }
                | MatrixCmd::Collect(_)
                | MatrixCmd::SendSticker { .. }
                | MatrixCmd::VotePoll { .. }
                | MatrixCmd::ToggleReaction { .. }
                | MatrixCmd::Forward { .. }
                | MatrixCmd::Manage(
                    ManageCmd::Leave { .. }
                        | ManageCmd::Kick { .. }
                        | ManageCmd::Ban { .. }
                        | ManageCmd::Unban { .. }
                        | ManageCmd::Invite { .. }
                        | ManageCmd::Join { .. }
                        | ManageCmd::Knock { .. }
                )
        )
    })
}

/// A room where the user may do everything, and what the worker answers to the questions
/// of the windows.
fn moderated(size: (u16, u16)) -> Screen {
    moderated_on(Platform::Browser, size)
}

fn moderated_on(platform: Platform, size: (u16, u16)) -> Screen {
    let mut screen = Screen::on(platform, size);
    screen.app.on_matrix(MatrixEvent::RoomPower {
        room_id: screen.app.rooms[screen.app.active].id.clone(),
        power: RoomPower {
            levels_known: true,
            own_level: 100,
            can_ban: true,
            can_unban: true,
            can_kick: true,
            can_invite: true,
            can_set_topic: true,
            ..RoomPower::default()
        },
    });
    screen.app.focus = Pane::Composer;
    screen.draw();
    screen.sent();
    screen
}

/// The worker says what a window has asked it.
fn answer(screen: &mut Screen) {
    for command in screen.sent() {
        if let MatrixCmd::Manage(ManageCmd::Preview { request, .. }) = command {
            let result = Ok(Box::new(preview(PreviewMembership::None)));
            let event = ManageEvent::Preview { request, result };
            screen.app.on_matrix(MatrixEvent::Manage(event));
        } else if let MatrixCmd::Manage(ManageCmd::PastMessages { request, .. }) = command {
            let past = PastMessages::FromJoin;
            let event = ManageEvent::PastMessages { request, past };
            screen.app.on_matrix(MatrixEvent::Manage(event));
        }
    }
    screen.draw();
}

/// A slash command that asks is run by an Enter, which is still down when the question
/// stands. It is answered by the next one, after a moment.
#[test]
fn an_enter_that_is_held_down_does_not_answer_what_its_command_asks() {
    for command in [
        "/leave",
        "/kick @bob:example.org",
        "/ban @bob:example.org spam",
        "/unban @bob:example.org",
        "/ignore @bob:example.org",
        "/invite @bob:example.org",
        "/join #party:example.org",
        "/archive",
    ] {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            screen.app.composer.set_text(command);
            screen.key(KeyCode::Enter);
            answer(&mut screen);
            hold_enter(&mut screen, &clock, kind);
            let sent = screen.sent();
            assert!(!acts(&sent), "{command}, {platform:?} {kind:?}: {sent:?}");
            assert!(
                screen.app.modal.is_some(),
                "{command}, {platform:?} {kind:?}"
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(
                acts(&sent),
                "{command}, {platform:?} {kind:?}: {sent:?}\n{}",
                screen.text()
            );
        }
    }
}

/// The same for an on-screen keyboard, whose Enter comes as a command of the page.
#[test]
fn a_second_enter_of_an_on_screen_keyboard_does_not_answer_what_the_first_asked() {
    let clock = GivenClock::start();
    let mut screen = moderated((41, 31));
    screen.app.composer.set_text("/ban @bob:example.org spam");
    let enter = InputEvent::Shell(ShellCommand::Submit);
    screen.app.on_event(enter.clone());
    screen.draw();
    screen.app.on_event(enter.clone());
    screen.draw();
    let sent = screen.sent();
    assert!(!acts(&sent), "{sent:?}");
    clock.pass(GUARD);
    screen.app.on_event(enter);
    let sent = screen.sent();
    assert!(acts(&sent), "{sent:?}\n{}", screen.text());
}

/// An Enter in the palette or a menu opens a window, and asks there while it stays down.
#[test]
fn an_enter_that_is_held_down_in_the_palette_or_a_menu_answers_nothing() {
    for (platform, kind) in HELD {
        let clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.perform(Action::OpenPalette);
        for c in "Leave ".chars() {
            screen.key(KeyCode::Char(c));
        }
        screen.key(KeyCode::Enter);
        assert!(matches!(screen.app.modal, Some(Modal::RoomInfo(_))));
        hold_enter(&mut screen, &clock, kind);
        let sent = screen.sent();
        assert!(
            !acts(&sent),
            "{platform:?} {kind:?}: {sent:?}\n{}",
            screen.text()
        );

        let mut screen = moderated_on(platform, (80, 24));
        let room = screen.app.active;
        let messages = &mut screen.app.rooms[room].messages;
        let theirs = messages
            .iter()
            .rposition(|message| !message.own && message.kind == MsgKind::Text)
            .unwrap();
        messages[theirs].item = Some(ItemRef::Event("$1:example.org".into()));
        messages[theirs].sender_id = Some("@bob:example.org".into());
        screen.app.open_message_menu(theirs, Anchor::at(10, 10));
        let Some(Modal::Menu(menu)) = &mut screen.app.modal else {
            panic!("{}", screen.text());
        };
        menu.selected = menu
            .items
            .iter()
            .position(|item| item.label.starts_with("Report"))
            .unwrap();
        screen.draw();
        screen.key(KeyCode::Enter);
        assert!(matches!(screen.app.modal, Some(Modal::Report(_))));
        hold_enter(&mut screen, &clock, kind);
        let sent = screen.sent();
        assert!(
            !acts(&sent),
            "{platform:?} {kind:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// A question asked in the window itself is answered at once by another press, but never by
/// a key that is said to be held.
#[test]
fn an_enter_that_is_held_down_on_a_row_asks_and_does_not_answer() {
    let clock = GivenClock::start();
    let mut screen = Screen::open((80, 24), "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
    });
    screen.key(KeyCode::Enter);
    hold_enter(&mut screen, &clock, KeyEventKind::Repeat);
    let sent = screen.sent();
    assert!(!acts(&sent), "{sent:?}");
    let question = screen.asks("to leave, Esc to stay");
    assert_eq!(ui::question_words(&screen.app), Some(question));
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(acts(&sent), "{sent:?}\n{}", screen.text());
}

/// Who goes on with something else in the window means it: the next Enter counts at once.
#[test]
fn enter_answers_at_once_after_another_key() {
    let _clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    screen.app.composer.set_text("/ban @bob:example.org");
    screen.key(KeyCode::Enter);
    screen.key(KeyCode::Char('x'));
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Ban { reason: Some(reason), .. })] if reason == "x"
        ),
        "{sent:?}"
    );
}

/// So does who types into the page's own field, pastes, or presses a button of the mouse. That
/// the page says once more what is in its field is nothing that was done.
#[test]
fn enter_answers_at_once_after_something_was_typed_pasted_or_clicked() {
    let edit = |text: &str| InputEvent::Edit {
        text: text.to_owned(),
        cursor: text.len(),
    };
    for (what, event, reason) in [
        ("typed", edit("spam"), Some("spam")),
        ("pasted", InputEvent::Paste("spam".into()), Some("spam")),
        ("nothing", edit(""), None),
    ] {
        let _clock = GivenClock::start();
        let mut screen = moderated((80, 24));
        screen.app.composer.set_text("/ban @bob:example.org");
        screen.key(KeyCode::Enter);
        screen.app.on_event(event);
        screen.draw();
        screen.key(KeyCode::Enter);
        let sent = screen.sent();
        match (reason, sent.as_slice()) {
            (Some(typed), [MatrixCmd::Manage(ManageCmd::Ban { reason, .. })]) => {
                assert_eq!(reason.as_deref(), Some(typed), "{what}");
            }
            (None, []) => assert!(screen.app.modal.is_some(), "{what}"),
            _ => panic!("{what}: {sent:?}\n{}", screen.text()),
        }
    }
    // The window goes with a click beside it, and another one comes by the mouse.
    let _clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    screen.app.composer.set_text("/ban @bob:example.org spam");
    screen.key(KeyCode::Enter);
    let asked = screen.app.modal.clone();
    screen.tap((0, 0));
    assert!(screen.app.modal.is_none(), "{}", screen.text());
    screen.app.modal = asked;
    screen.draw();
    screen.sent();
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(acts(&sent), "{sent:?}\n{}", screen.text());
}

/// "Log out" on the form of an account that has to sign in again asks first: Enter that stays
/// down there does not log out.
#[test]
fn an_enter_that_is_held_down_on_log_out_at_the_login_only_asks() {
    let clock = GivenClock::start();
    let mut screen = Screen::open((80, 24), "extra: login reauth password", |app| {
        let Some(Modal::Login(form)) = &mut app.modal else {
            panic!("login");
        };
        form.focus = LoginForm::LOGOUT_BUTTON;
        app.set_window_asks(None);
    });
    let offered = |screen: &Screen| screen.app.window_asks() == Some(About::LogoutAtLogin);
    let logs_out = |sent: &[MatrixCmd]| sent.iter().any(|sent| matches!(sent, MatrixCmd::Logout));
    screen.key(KeyCode::Enter);
    hold_enter(&mut screen, &clock, KeyEventKind::Repeat);
    let sent = screen.sent();
    assert!(!logs_out(&sent), "{sent:?}");
    assert!(offered(&screen), "{}", screen.text());
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(logs_out(&sent), "{sent:?}\n{}", screen.text());
}

/// Every window there is, opened by an Enter that stays down: the window stands there as it
/// opened, and nothing was sent.
#[test]
fn an_enter_that_is_held_down_does_nothing_in_the_window_it_opened() {
    // Where the terminal does not say of a key that it is held, it goes on in these, which
    // show something then.
    const GOES_ON: [&str; 2] = ["details facts", "threads"];
    let mut moved: Vec<String> = Vec::new();
    let mut windows = 0;
    for fixture in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let open = || Screen::on(platform, (80, 24)).with(fixture.name, |_| ());
            let mut screen = open();
            // (Whether a message goes is asked by Esc, and any other key says no.)
            if screen.app.window_open().is_none() || screen.app.asks_to_drop() {
                continue;
            }
            windows += 1;
            screen.sent();
            screen.app.note_enter(Place::Pane(screen.app.focus));
            // The same window, where nothing is held.
            let mut still = open();
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            clock.pass(Duration::from_millis(500));
            for _ in 0..12 {
                screen
                    .app
                    .on_event(InputEvent::Key(KeyEvent { kind, ..enter }));
                clock.pass(Duration::from_millis(40));
            }
            screen.draw();
            still.draw();
            let sent = screen.sent();
            let same = screen.text() == still.text() && sent.is_empty();
            let goes_on = kind == KeyEventKind::Press && GOES_ON.contains(&fixture.name);
            if same == goes_on {
                moved.extend([format!(
                    "{} ({platform:?} {kind:?}): {sent:?}",
                    fixture.name
                )]);
            }
        }
    }
    assert!(windows > 225, "{windows}");
    assert!(moved.is_empty(), "{}", moved.join("\n"));
}

/// The windows where Del, or another key of a row, asks before it does something, and what
/// it is asked with there.
fn asking_rows() -> Vec<(&'static str, Screen, KeyEvent)> {
    const SIZE: (u16, u16) = (80, 24);
    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let ignore = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT);
    let row = |details: fn(&mut RoomDetails), row: InfoRow| {
        Screen::open(SIZE, "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            let mut changed = info.details.clone().unwrap();
            details(&mut changed);
            info.set_details(changed);
            info.select(row);
            info.reveal = true;
        })
    };
    let as_it_is: fn(&mut RoomDetails) = |_| {};
    let asked: fn(&mut RoomDetails) = |details| {
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@dave:example.org".into(),
            name: "Dave".into(),
            reason: None,
            acceptable: true,
            declinable: true,
            bannable: true,
        }];
    };
    let space: fn(&mut RoomDetails) = |details| {
        details.space = Some(SpaceDetails {
            children: vec![SpaceChild {
                room_id: "!inside:example.org".into(),
                name: "inside".into(),
                ..SpaceChild::default()
            }],
            more: false,
            can_edit: true,
        });
    };
    let mut addresses = Screen::open(SIZE, "extra: room info addresses populated", |_| {});
    addresses.key(KeyCode::Tab);
    for _ in 0..3 {
        addresses.key(KeyCode::Down);
    }
    vec![
        ("a member", row(as_it_is, InfoRow::Member(1)), del),
        ("a banned one", row(as_it_is, InfoRow::Member(3)), del),
        ("ignored", row(as_it_is, InfoRow::Member(1)), ignore),
        ("a request", row(asked, InfoRow::KnockRequest(0)), del),
        ("a room of a space", row(space, InfoRow::Child(0)), del),
        ("an address", addresses, del),
        ("a keyword", Screen::open(SIZE, "keywords", |_| {}), del),
    ]
}

/// Del, and whatever else asks at a row, answers as another press, and never as a key that is
/// said to be held.
#[test]
fn a_key_that_is_held_down_on_a_row_asks_and_does_not_answer() {
    for (what, mut screen, key) in everything_that_asks() {
        // (To Enter it does not come at all: see the tests of that.)
        if key.code == KeyCode::Enter {
            continue;
        }
        let clock = GivenClock::start();
        screen.sent();
        screen.app.on_event(InputEvent::Key(key));
        screen.draw();
        let kind = KeyEventKind::Repeat;
        hold(&mut screen, &clock, KeyEvent { kind, ..key });
        let sent = screen.sent();
        assert!(
            sent.is_empty(),
            "{what}: the key that asked goes on to answer while it is held. Name it in \
             `key_answers` in engine/src/app/held.rs. {sent:?}"
        );
        screen.app.on_event(InputEvent::Key(key));
        let sent = screen.sent();
        assert_eq!(sent.len(), 1, "{what}: {sent:?}\n{}", screen.text());
    }
}

/// All that asks first in Room info and in user info, highlighted there, with the key that asks
/// and answers.
fn asking_about_people() -> Vec<(&'static str, Screen, KeyEvent)> {
    const SIZE: (u16, u16) = (80, 24);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let me = || RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        power_level: 100,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    };
    let gives_it_up = || {
        let mut chooser = RoleChooser::new(
            &Person::from_member(&me(), true),
            Own {
                creator: true,
                level: 100,
                admins: 1,
            },
        );
        assert!(chooser.select(1));
        Some(chooser)
    };
    let bob = || RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        role_editable: true,
        ..RoomMember::default()
    };
    let raises_him = || {
        let own = Own {
            creator: false,
            level: 100,
            admins: 1,
        };
        let mut chooser = RoleChooser::new(&Person::from_member(&bob(), true), own);
        assert!(chooser.select(0));
        Some(chooser)
    };
    let room_info = |row: InfoRow, chooser: Option<RoleChooser>| {
        Screen::open(SIZE, "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(row);
            if let Some(chooser) = &chooser {
                let details = info.details.as_mut().unwrap();
                details.members[0] = me();
                details.members[1] = bob();
                details.own_is_creator = chooser.own.creator;
                details.own_power_level = chooser.own.level;
            }
            info.on_top = chooser.map_or(OnTop::Nothing, OnTop::Roles);
            info.reveal = true;
        })
    };
    let user_info = |action: UserAction, chooser: Option<RoleChooser>| {
        Screen::open(SIZE, "user info idle", |app| {
            // (Our own window, for what we would give up.)
            let member = chooser
                .as_ref()
                .map(|it| if it.is_self { me() } else { bob() });
            let whom = match &chooser {
                Some(chooser) => chooser.user_id.as_str(),
                None => "@bob:example.org",
            };
            let ctx = app.user_info_ctx(whom);
            let Some(Modal::UserInfo(popup)) = &mut app.modal else {
                panic!("user info");
            };
            popup.user_id = whom.to_owned();
            popup.initial_member = member;
            if let Some(chooser) = &chooser {
                popup.own_is_creator = chooser.own.creator;
                popup.own_power_level = chooser.own.level;
            }
            let is_it = |row: &UserInfoRow| *row == UserInfoRow::Action(action);
            let at = popup.rows(&ctx).iter().position(is_it);
            popup.select(at.unwrap(), &ctx);
            popup.on_top = chooser.map_or(OnTop::Nothing, OnTop::Roles);
            popup.reveal = true;
        })
    };
    let out_of_its_space = Screen::open(SIZE, "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.set_space_context(
            Some(SpaceRef {
                id: "!work:example.org".into(),
                name: "Work".into(),
                can_edit: true,
            }),
            false,
        );
        info.select(InfoRow::RemoveFromSpace);
        info.reveal = true;
    });
    let mut not_ignored_any_more = user_info(UserAction::IgnoreToggle, None);
    let bob = "@bob:example.org".to_owned();
    let is_ignored = MatrixEvent::IgnoredUsers(vec![bob]);
    not_ignored_any_more.app.on_matrix(is_ignored);
    not_ignored_any_more.draw();
    let mut all = asking_rows();
    all.retain(|(what, ..)| *what != "a keyword");
    all.extend([
        ("a room out of its space", out_of_its_space, enter),
        ("not ignored any more, in user info", not_ignored_any_more, enter),
        ("leaving", room_info(InfoRow::Leave, None), enter),
        (
            "the last admin",
            room_info(InfoRow::Member(0), gives_it_up()),
            enter,
        ),
        (
            "ignored in user info",
            user_info(UserAction::IgnoreToggle, None),
            enter,
        ),
        (
            "the last admin in user info",
            user_info(UserAction::Role, gives_it_up()),
            enter,
        ),
        (
            "an admin to be",
            room_info(InfoRow::Member(1), raises_him()),
            enter,
        ),
        (
            "an admin to be in user info",
            user_info(UserAction::Role, raises_him()),
            enter,
        ),
    ]);
    all
}

/// Presses `key`, and no frame is drawn.
fn press(screen: &mut Screen, key: KeyEvent) {
    screen.app.on_event(InputEvent::Key(key));
}

fn press_and_see(screen: &mut Screen, key: KeyEvent) {
    press(screen, key);
    screen.draw();
}

/// Two presses in one go, before the app comes to draw anything.
#[test]
fn presses_before_the_next_frame_only_ask() {
    // (The settings also ask what a logout would lose.)
    let asks = |it: &MatrixCmd| {
        matches!(
            it,
            MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { .. }) | MatrixCmd::AskQueued { .. }
        )
    };
    let done = |screen: &mut Screen| {
        let mut sent = screen.sent();
        sent.retain(|it| !asks(it));
        sent
    };
    for (what, mut screen, key) in everything_that_asks() {
        screen.sent();
        for _ in 0..3 {
            press(&mut screen, key);
        }
        let sent = done(&mut screen);
        assert!(sent.is_empty(), "{what}: {sent:?}");
        screen.draw();
        assert!(
            ui::question_words(&screen.app).is_some(),
            "{what}\n{}",
            screen.text()
        );
        press(&mut screen, key);
        let sent = done(&mut screen);
        assert_eq!(sent.len(), 1, "{what}: {sent:?}");
        assert_eq!(ui::question_words(&screen.app), None, "{what}");
    }
}

/// Neither is anything done there, nor is it kept from the user why.
#[test]
fn a_question_about_people_without_room_for_its_words_is_over() {
    for (what, mut screen, key) in asking_about_people() {
        let small = (18, 6);
        screen.resize(small);
        for _ in 0..2 {
            screen.sent();
            screen.app.toast = None;
            press(&mut screen, key);
            screen.draw();
            assert_eq!(
                ui::question_words(&screen.app),
                None,
                "{what}\n{}",
                screen.text()
            );
            let told = screen.app.toast.as_ref().map(|(words, _)| words.as_str());
            assert_eq!(told, Some(NO_ROOM), "{what}\n{}", screen.text());
            let sent = screen.sent();
            assert!(sent.is_empty(), "{what}: {sent:?}");
        }
        // It was open when the room for it went: over, too.
        screen.resize((80, 24));
        press(&mut screen, key);
        screen.draw();
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        screen.resize(small);
        screen.resize((80, 24));
        assert_eq!(ui::question_words(&screen.app), None, "{what}");
        press(&mut screen, key);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{what}: {sent:?}");
    }
}

/// There and back, with no frame in between: the next press asks.
#[test]
fn a_question_about_people_is_over_once_something_else_is_highlighted() {
    let code = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for (there, back) in [
        (KeyCode::Up, KeyCode::Down),
        (KeyCode::PageDown, KeyCode::PageUp),
    ] {
        for (what, mut screen, key) in asking_about_people() {
            press(&mut screen, key);
            screen.draw();
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            screen.sent();
            press(&mut screen, code(there));
            assert_eq!(
                ui::question_words(&screen.app),
                None,
                "{what}: {there:?}\n{}",
                screen.text()
            );
            press(&mut screen, code(back));
            screen.draw();
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {there:?}");
        }
    }
}

/// A list key at the end of a list goes nowhere; somebody looks around, and answers nothing.
#[test]
fn a_list_key_takes_a_question_about_people_back_also_where_the_list_ends() {
    let mut seen = 0;
    for code in [KeyCode::End, KeyCode::PageDown] {
        for (what, mut screen, key) in asking_about_people() {
            let end = KeyEvent::new(KeyCode::End, KeyModifiers::NONE);
            // (The last of these lists that asks.)
            press(&mut screen, end);
            screen.draw();
            screen.sent();
            press(&mut screen, key);
            screen.draw();
            if ui::question_words(&screen.app).is_none() {
                continue;
            }
            seen += 1;
            press(&mut screen, KeyEvent::new(code, KeyModifiers::NONE));
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {code:?}");
            screen.draw();
            press(&mut screen, key);
            let sent = screen.sent();
            assert!(sent.is_empty(), "{what}: {code:?}: {sent:?}");
        }
    }
    assert_eq!(seen, 20);
}

/// There is one question: what else is pressed at the same row asks its own, or opens a page.
#[test]
fn a_question_about_somebody_gives_way_to_what_else_is_pressed_there() {
    let alt = |letter| KeyEvent::new(KeyCode::Char(letter), KeyModifiers::ALT);
    let of = |name: &str| {
        let all = asking_about_people().into_iter();
        let (_, screen, key) = all.into_iter().find(|(what, ..)| *what == name).unwrap();
        (screen, key)
    };
    for with in ['i', 'b', 'r'] {
        let (mut screen, key) = of("a member");
        let ask = |screen: &mut Screen, key: KeyEvent| {
            press(screen, key);
            screen.draw();
            ui::question_words(&screen.app)
        };
        let to_remove = ask(&mut screen, key);
        assert!(to_remove.is_some());
        let other = ask(&mut screen, alt(with));
        assert_ne!(other, to_remove, "{with}");
        assert_eq!(other.is_some(), with == 'i', "{with}");
        // It is not there again when the other is taken back.
        screen.key(KeyCode::Esc);
        assert_eq!(ui::question_words(&screen.app), None, "{with}");
        assert_eq!(ask(&mut screen, key), to_remove, "{with}");
        let sent = screen.sent();
        assert!(sent.is_empty(), "{with}: {sent:?}");
    }
}

/// Clicks `target`, wherever it is on the screen now, a while after the last click.
fn click_on(screen: &mut Screen, target: HitId) {
    let at = screen.app.hits.rect_of(target);
    let at = at.unwrap_or_else(|| panic!("{target:?}\n{}", screen.text()));
    screen.app.clicks_apart();
    screen.tap((at.x + 1, at.y));
}

/// A ban or another role was begun at a member's row, and something is pressed there that asks
/// first: the form or the list closes.
#[test]
fn a_question_about_a_member_closes_what_was_begun_at_their_row() {
    let begun = |screen: &Screen| match &screen.app.modal {
        Some(Modal::RoomInfo(info)) => {
            info.on_top.reason().is_some() || info.on_top.roles().is_some()
        }
        _ => panic!("room info"),
    };
    let button = |click| HitId::Do(Action::Manage(click));
    for begin in [Click::MemberBan, Click::MemberRole] {
        for then in [Click::MemberIgnore, Click::MemberRemove, Click::MemberChat] {
            let mut screen = Screen::open((120, 40), "extra: room info member selected", |_| ());
            click_on(&mut screen, button(begin));
            assert!(begun(&screen), "{begin:?}\n{}", screen.text());
            click_on(&mut screen, button(then));
            if then == Click::MemberChat {
                there_is_no_chat(&mut screen);
            }
            let what = format!("{begin:?}, {then:?}\n{}", screen.text());
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            assert!(!begun(&screen), "{what}");
        }
    }
}

/// While a window asks, Enter counts for more than elsewhere in it: one that may still be down
/// from before is no answer.
#[test]
fn enter_settles_something_while_a_window_asks() {
    for (what, mut screen, key) in everything_that_asks() {
        assert!(!screen.app.enter_settles(), "{what}");
        press_and_see(&mut screen, key);
        assert!(screen.app.enter_settles(), "{what}");
    }
}

/// Something else is pressed at the row or the address that asks, and the window stays: it is
/// no answer, and the question is over.
#[test]
fn a_question_about_people_goes_when_something_else_is_pressed_there() {
    let slot = |slot| HitId::Do(Action::Manage(Click::SettingSlot(slot)));
    let row = |at| HitId::Do(Action::Manage(Click::AddressRow(at)));
    type Press = Box<dyn Fn(&mut Screen)>;
    let click = |target: HitId| -> Press { Box::new(move |screen| click_on(screen, target)) };
    let press = |code, mods| -> Press {
        let key = InputEvent::Key(KeyEvent::new(code, mods));
        Box::new(move |screen| screen.app.on_event(key.clone()))
    };
    let not_to_ban = |screen: &mut Screen| {
        let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
            panic!("room info");
        };
        info.details.as_mut().unwrap().members[1].bannable = false;
    };
    let ways: [(&str, &str, Press); 5] = [
        ("an address", "the address itself", click(row(3))),
        ("an address", "to add one, with none typed", click(slot(1))),
        (
            "a member",
            "the filter",
            click(HitId::InputLabel(InputTarget::InfoFilter)),
        ),
        (
            "a member",
            "to ban who may not be banned",
            press(KeyCode::Char('b'), KeyModifiers::ALT),
        ),
        (
            "a room of a space",
            "to suggest it",
            press(KeyCode::Char(' '), KeyModifiers::NONE),
        ),
    ];
    for (what, other, way) in ways {
        let asking = asking_about_people().into_iter();
        let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
        if what == "a member" {
            not_to_ban(&mut screen);
        }
        if what == "an address" {
            let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
                panic!("room info");
            };
            if let Some(SettingSubview::Addresses { input, .. }) = info.on_top.page_mut() {
                input.clear();
            }
        }
        press_and_see(&mut screen, key);
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        // (Also where nothing can be sent: else the window waits for the answer.)
        screen.app.session_restarting = true;
        let window = screen.app.window_open();
        way(&mut screen);
        assert!(screen.app.window_open() == window, "{what}, {other}");
        let left = ui::question_words(&screen.app);
        assert_eq!(left, None, "{what}, {other}\n{}", screen.text());
    }
}

/// What a row does on Enter opens another window, or is under way at once.
#[test]
fn enter_at_a_row_that_del_asks_about_leaves_no_question() {
    for (what, mut screen, key) in asking_about_people() {
        if !["a member", "a banned one", "a request", "a room of a space"].contains(&what) {
            continue;
        }
        press_and_see(&mut screen, key);
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        press(
            &mut screen,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(screen.app.question().is_none(), "{what}\n{}", screen.text());
        screen.draw();
        screen.key(KeyCode::Esc);
        assert!(screen.app.question().is_none(), "{what}\n{}", screen.text());
    }
}

/// A question stays at its row. One that is asked at another row while it is open leaves that
/// row where it is, under the finger: for the clicks, and for keys that come in one go.
#[test]
fn a_question_at_another_row_leaves_that_row_where_it_is() {
    let bob = |app: &mut App| {
        let Some(Modal::UserInfo(popup)) = &mut app.modal else {
            panic!("user info");
        };
        popup.initial_member = Some(RoomMember {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            removable: true,
            ..RoomMember::default()
        });
    };
    let mut seen = 0;
    for size in SIZES {
        for other in ["Remove from room", "Direct chat"] {
            let mut screen = Screen::open(size, "user info idle", bob);
            let Some(at) = screen.find("Ignore user") else {
                continue;
            };
            screen.tap(at);
            assert!(ui::question_words(&screen.app).is_some(), "{size:?}");
            let Some(at) = screen.find(other) else {
                continue;
            };
            seen += 1;
            screen.sent();
            screen.app.clicks_apart();
            // (Before the next frame, if the server is that fast.)
            screen.app.on_event(InputEvent::Mouse(click(at)));
            match other {
                "Direct chat" => there_is_no_chat(&mut screen),
                _ => screen.draw(),
            }
            let what = format!("{size:?}, {other}\n{}", screen.text());
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            assert_eq!(screen.find(other), Some(at), "{what}");
        }
    }
    assert!(seen >= 12, "{seen}");

    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let mut screen = Screen::open((80, 24), "extra: room info member selected", |_| ());
    press_and_see(&mut screen, del);
    let at = screen.find("Carol").unwrap();
    press(
        &mut screen,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    );
    press_and_see(&mut screen, del);
    assert!(ui::question_words(&screen.app).is_some());
    // (The question names her, too.)
    let row = screen.find("› Carol").unwrap().1;
    assert_eq!(row, at.1, "{}", screen.text());
}

/// What the server says while something is asked may take a line above the row that asks: the
/// row stays where it was pressed.
#[test]
fn the_row_that_asks_stays_where_it_is_when_a_line_comes_above_it() {
    let bob = || RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        ..RoomMember::default()
    };
    // (In a window that shows not all of it, so that there is something to scroll.)
    for (window, row, key) in [
        ("user info idle", "Ignore user", KeyCode::Enter),
        // (The question names him, too.)
        ("extra: room info member selected", "› Bob", KeyCode::Delete),
    ] {
        let mut screen = Screen::open((60, 14), window, |app| {
            let ctx = app.user_info_ctx("@bob:example.org");
            if let Some(Modal::UserInfo(popup)) = &mut app.modal {
                let ignore = UserInfoRow::Action(UserAction::IgnoreToggle);
                let at = popup.rows(&ctx).iter().position(|row| *row == ignore);
                popup.select(at.unwrap(), &ctx);
            }
        });
        if matches!(screen.app.modal, Some(Modal::RoomInfo(_))) {
            // (Not on the last row, where the list ends either way.)
            for code in [KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Up] {
                screen.key(code);
            }
        }
        screen.key(key);
        assert!(ui::question_words(&screen.app).is_some(), "{window}");
        let at = screen.find(row).unwrap();
        match &mut screen.app.modal {
            // ("In room")
            Some(Modal::UserInfo(popup)) => popup.initial_member = Some(bob()),
            Some(Modal::RoomInfo(info)) => {
                let mut details = info.details.clone().unwrap();
                details.members.insert(0, bob());
                details.members[0].user_id = "@aaron:example.org".into();
                details.members[0].name = "Aaron".into();
                info.set_details(details);
            }
            _ => panic!("{window}"),
        }
        for _ in 0..2 {
            screen.draw();
            let what = format!("{window}\n{}", screen.text());
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            assert_eq!(screen.find(row), Some(at), "{what}");
        }
    }
}

/// Whatever asks by a row, a button or an entry: highlighted in its window, with the key that
/// asks and answers.
fn everything_that_asks() -> Vec<(&'static str, Screen, KeyEvent)> {
    const SIZE: (u16, u16) = (80, 24);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    // The rows of a request with its reason and its buttons fill a low window.
    let (_, mut request, del) = asking_rows()
        .into_iter()
        .find(|(what, ..)| *what == "a request")
        .unwrap();
    let Some(Modal::RoomInfo(info)) = &mut request.app.modal else {
        panic!("room info");
    };
    let mut details = info.details.clone().unwrap();
    details.knock_requests[0].reason = Some("I would like to come in, please. ".repeat(6));
    info.set_details(details);
    request.draw();
    let mut menu = with_a_menu(SIZE);
    let Some(Modal::Menu(entries)) = &mut menu.app.modal else {
        panic!("a menu");
    };
    let asks = |item: &crate::menu::Item| item.confirm.is_some();
    entries.select(entries.items.iter().position(asks).unwrap());
    menu.draw();
    let mut all = asking_about_people();
    let keyword = |it: &(&str, Screen, KeyEvent)| it.0 == "a keyword";
    all.extend(asking_rows().into_iter().filter(keyword));
    all.push(("a request with its reason", request, del));
    all.push(("an entry of a menu", menu, enter));
    let log_out = |loses| with_losses(SIZE, false, Setting::Logout, loses);
    all.push(("log out, with one loss", log_out(LOSES[0]), enter));
    all.push(("log out, with all losses", log_out(LOSES[4]), enter));
    let again = |window, stores| {
        let mut screen = login_again(window, stores);
        let Some(Modal::Login(form)) = &mut screen.app.modal else {
            panic!("the login");
        };
        form.focus = LoginForm::LOGOUT_BUTTON;
        screen.draw();
        screen
    };
    all.push(("log out at the login", again(LOGIN_AGAIN[0], 0), enter));
    all.push(("log out, old stores too", again(LOGIN_AGAIN[1], 2), enter));
    let mut unsent = again(LOGIN_AGAIN[0], 2);
    hears(&mut unsent.app, Queued::Something(1), 1);
    unsent.draw();
    all.push(("log out, unsent messages too", unsent, enter));
    all
}

/// The windows to log in to a session again: with its password, or in the browser.
const LOGIN_AGAIN: [&str; 2] = [
    "extra: login reauth password",
    "extra: login reauth browser",
];

/// One of them, where so many stores of earlier logins go with a logout.
fn login_again(window: &str, stores: usize) -> Screen {
    login_again_on(Platform::Browser, window, stores)
}

fn login_again_on(platform: Platform, window: &str, stores: usize) -> Screen {
    let mut screen = Screen::on(platform, (80, 24)).with(window, |_| {});
    screen.app.on_matrix(MatrixEvent::EarlierStores(stores));
    screen.draw();
    screen.sent();
    screen
}

/// The words in the open menu: it has no last line to go back by.
fn words_where_it_asks(screen: &Screen) -> String {
    if !matches!(screen.app.modal, Some(Modal::Menu(_))) {
        return words_in_window(screen);
    }
    let rows = screen.text();
    let words: Vec<&str> = rows.split_whitespace().collect();
    words.join(" ")
}

/// In a window of any size it is asked with all of its words, or not at all: whether it was
/// asked there, or in a larger one. Whoever is to choose the same role again sees it.
#[test]
fn a_question_is_open_only_where_it_can_be_read() {
    let mut asked = std::collections::BTreeMap::new();
    let mut named = std::collections::BTreeSet::new();
    let mut look = |what: &'static str, screen: &Screen, size: (u16, u16)| {
        let text = format!("{what}, {size:?}\n{}", screen.text());
        let words = words_where_it_asks(screen);
        let (yes, no) = asked.entry(what).or_insert((0, 0));
        let Some(question) = ui::question_words(&screen.app) else {
            *no += 1;
            for of_one in [
                "again to",
                "Again to",
                "again logs out",
                "again removes",
                "Log out here?",
            ] {
                assert!(!words.contains(of_one), "{text}");
            }
            return;
        };
        *yes += 1;
        assert!(words.contains(&question), "{question}: {text}");
        // Nobody gets a role for good, is removed or not let in without being named.
        if let Some(
            About::Raise { user_id, .. }
            | About::Row(Confirm::Remove(user_id) | Confirm::DeclineKnock(user_id)),
        ) = screen.app.question()
        {
            let name = match user_id.starts_with("@dave:") {
                true => "Dave",
                false => "Bob",
            };
            let title = title_of_window(screen);
            assert!(title.contains(name), "{title}: {text}");
            named.insert(what);
        }
        let chooser = match &screen.app.modal {
            Some(Modal::RoomInfo(info)) => info.on_top.roles(),
            Some(Modal::UserInfo(popup)) => popup.on_top.roles(),
            _ => None,
        };
        if let Some((level, role)) = chooser.and_then(RoleChooser::chosen) {
            let role = format!("{role} ({level})");
            assert!(words.contains(&role), "{role}: {text}");
        }
    };
    for size in [18, 22, 26, 30, 36, 41, 60, 80]
        .into_iter()
        .flat_map(|width| (5..=16).map(move |height| (width, height)))
    {
        for (what, mut screen, key) in everything_that_asks() {
            screen.resize(size);
            press_and_see(&mut screen, key);
            look(what, &screen, size);
            screen.resize((80, 24));
            if ui::question_words(&screen.app).is_none() {
                press_and_see(&mut screen, key);
            }
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            screen.resize(size);
            look(what, &screen, size);
        }
    }
    let both = |(yes, no): &(i32, i32)| *yes > 0 && *no > 0;
    assert!(asked.values().all(both), "{asked:?}");
    assert!(named.contains("an admin to be"), "{named:?}");
    assert!(named.contains("an admin to be in user info"), "{named:?}");
    assert!(named.contains("a request with its reason"), "{named:?}");
}

/// At the login it is asked by Esc, which leaves the focus where it is, by going on to "Log
/// out" or by pressing it. Everywhere the words are there in full or in short, never cut, and
/// "Log out" with them; one press on it is the answer then, and nowhere else.
#[test]
fn the_login_asks_with_all_that_is_lost_and_with_log_out_beside_it() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum By {
        Esc,
        Tab,
        Press,
    }
    let button = HitId::Do(Action::LoginLogout);
    let named = [((100, 8), false), ((100, 14), false), ((41, 12), true)];
    let sizes = [22, 30, 41, 60, 80, 100]
        .into_iter()
        .flat_map(|width| (5..=16).map(move |height| (width, height)));
    let (mut in_full, mut in_short, mut not) = (0, 0, 0);
    let none = Queued::Nothing;
    for size in sizes {
        for bar in [false, true] {
            // (In the browser it has a "Paste text", too.)
            for (platform, window) in [Platform::Browser, Platform::Terminal]
                .into_iter()
                .flat_map(|platform| LOGIN_AGAIN.map(|window| (platform, window)))
            {
                for (stores, drafts, queued) in [
                    Queued::Nothing,
                    Queued::Something(1),
                    Queued::Something(12),
                    Queued::Unknown,
                ]
                .into_iter()
                .flat_map(|queued| {
                    [
                        (0, 0, queued),
                        (2, 0, queued),
                        (0, 12, queued),
                        (2, 12, queued),
                    ]
                }) {
                    for by in [By::Esc, By::Tab, By::Press] {
                        let mut screen = login_again_on(platform, window, stores);
                        hears(&mut screen.app, queued, drafts);
                        turn_to(&mut screen, size, bar);
                        match by {
                            By::Esc => screen.key(KeyCode::Esc),
                            By::Tab => screen.key(KeyCode::BackTab),
                            By::Press => {
                                screen.app.perform(Action::LoginLogout);
                                screen.draw();
                            }
                        }
                        let what = format!(
                            "{size:?}, key bar: {bar}, {platform:?}, {window}, {stores}, \
                             {:?}, {by:?}\n{}",
                            screen.app.logout_offer_in_short(),
                            screen.text()
                        );
                        let Some(Modal::Login(form)) = &screen.app.modal else {
                            panic!("{what}");
                        };
                        let on_it = form.focus == LoginForm::LOGOUT_BUTTON;
                        assert_eq!(on_it, by != By::Esc, "{what}");
                        assert!(!logs_out(&screen.sent()), "{what}");
                        let words = words_in_window(&screen);
                        if screen.app.question().is_none() {
                            not += 1;
                            assert!(!words.contains("Log out here?"), "{what}");
                            // (Asked by Esc, the focus stays where it was, in a row of its own.
                            // The low window then has no room for a message or a draft and the
                            // stores, nor for the one or the other alone below a password.)
                            let too_much = size == (41, 12)
                                && (queued != none || drafts > 0)
                                && (stores > 0 || window.ends_with("password"))
                                && by == By::Esc;
                            assert!(too_much || !named.contains(&(size, bar)), "{what}");
                            screen.key(KeyCode::Enter);
                            assert!(!logs_out(&screen.sent()), "{what}");
                            continue;
                        }
                        let says = [
                            screen.app.logout_offer(),
                            screen.app.logout_offer_in_short(),
                        ]
                        .map(|offer| words.contains(&offer));
                        match says {
                            [true, false] => in_full += 1,
                            [false, true] => in_short += 1,
                            _ => panic!("{says:?} {what}"),
                        }
                        let old = words.contains("2 stores") || words.contains("2 old stores");
                        assert_eq!(old, stores == 2, "{what}");
                        assert_eq!(words.contains("12 drafts"), drafts > 0, "{what}");
                        let waits = ["sent yet", " unsent", "maybe more"];
                        let waits = waits.iter().any(|it| words.contains(it));
                        // (In full, drafts are "not sent yet" as well.)
                        assert!(waits == (queued != none) || drafts > 0, "{what}");
                        let at = screen.app.hits.rect_of(button);
                        let at = at.unwrap_or_else(|| panic!("no button: {what}"));
                        let label: String = (at.left()..at.right())
                            .map(|x| screen.terminal.backend().buffer()[(x, at.y)].symbol())
                            .collect();
                        assert_eq!(label, " Log out ", "{what}");
                        match by {
                            By::Esc => screen.tap((at.x + 1, at.y)),
                            By::Tab | By::Press => screen.key(KeyCode::Enter),
                        }
                        assert!(logs_out(&screen.sent()), "{what}");
                    }
                }
            }
        }
    }
    let counted = [in_full, in_short, not];
    assert!(counted.iter().all(|count| *count > 50), "{counted:?}");
}

/// Esc asks and takes it back; going on from "Log out", or to a field by a click, ends it, too.
/// What nobody has seen yet is not answered.
#[test]
fn the_login_s_question_goes_with_the_focus_and_waits_to_be_seen() {
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let on = KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);
    let off = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let asks = |screen: &Screen| screen.app.question().is_some();
    let mut screen = login_again(LOGIN_AGAIN[0], 0);
    press_and_see(&mut screen, esc);
    assert!(asks(&screen));
    press_and_see(&mut screen, esc);
    assert!(!asks(&screen));
    // Asked by Esc, it stays as the focus comes to the button.
    press_and_see(&mut screen, esc);
    press_and_see(&mut screen, on);
    assert!(asks(&screen));
    press_and_see(&mut screen, off);
    assert!(!asks(&screen));
    press_and_see(&mut screen, on);
    assert!(asks(&screen));
    click_on(&mut screen, HitId::Input(InputTarget::Login(2)));
    assert!(!asks(&screen), "{}", screen.text());
    // Three presses before the next frame.
    press(&mut screen, on);
    press(&mut screen, enter);
    press(&mut screen, enter);
    assert!(asks(&screen) && !logs_out(&screen.sent()));
    // Another form for the same session: nobody asked anything there.
    screen.draw();
    let target = crate::matrix::ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: crate::matrix::ReauthKind::Password,
        client_id: None,
    };
    screen.app.on_matrix(MatrixEvent::NeedReauth {
        target,
        reason: "Log in again.".into(),
    });
    screen.draw();
    assert!(!asks(&screen), "{}", screen.text());
    assert!(!logs_out(&screen.sent()));
}

/// Esc asked whether to log out, and whoever turns to the form then, to log in after all, has
/// answered that: one press on "Log out" asks again. Tried is every kind of input, every key that
/// a field may know, and a click on everything on the screen. What counts is what became of the
/// form, not which way it came about.
#[test]
fn whatever_turns_to_the_form_takes_the_question_of_the_login_back() {
    #[derive(Clone, Debug)]
    enum Way {
        Input(InputEvent),
        /// The page's own field over the password, which gets no other input of the tap.
        PageField,
        /// A key, while all that is typed is selected in the page's own field.
        Selected(InputEvent),
        /// The page's clipboard was asked for before Esc, and answers after it.
        LatePaste(&'static str),
        /// A notification, of the desktop or the phone.
        Notice,
    }
    /// An input that is new is to be tried below.
    fn is_tried(input: &InputEvent) -> bool {
        match input {
            InputEvent::Key(_)
            | InputEvent::Mouse(_)
            | InputEvent::Paste(_)
            | InputEvent::Edit { .. }
            | InputEvent::Scroll { .. }
            | InputEvent::Resize(..)
            | InputEvent::FocusGained
            | InputEvent::FocusLost => true,
            InputEvent::Shell(command) => match command {
                ShellCommand::Submit
                | ShellCommand::FocusText
                | ShellCommand::Palette
                | ShellCommand::Paste
                | ShellCommand::SendComposer
                | ShellCommand::Enter
                | ShellCommand::RecordVoice
                | ShellCommand::ViewerStep(_) => true,
            },
        }
    }
    let button = HitId::Do(Action::LoginLogout);
    let form = |screen: &Screen| match &screen.app.modal {
        Some(Modal::Login(form)) => Some((
            form.password.as_str().to_owned(),
            form.password.cursor(),
            form.focus,
        )),
        _ => None,
    };
    let clock = GivenClock::start();
    // Something is typed in the field, with the caret in it, and Esc has asked.
    let asked = |platform, window, (size, bar)| {
        let mut screen = login_again_on(platform, window, 0);
        turn_to(&mut screen, size, bar);
        for letter in "abc".chars() {
            screen.key(KeyCode::Char(letter));
        }
        screen.key(KeyCode::Left);
        screen.key(KeyCode::Esc);
        clock.pass(GUARD);
        assert!(screen.app.question().is_some(), "{}", screen.text());
        screen.sent();
        screen
    };
    let codes = [
        KeyCode::Backspace,
        KeyCode::Enter,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Esc,
    ];
    let codes = codes
        .into_iter()
        .chain("abdefhkuvwyz !?".chars().map(KeyCode::Char));
    let mut inputs: Vec<InputEvent> = Vec::new();
    for code in codes {
        for mods in [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
        ] {
            inputs.push(InputEvent::Key(KeyEvent::new(code, mods)));
        }
        let kind = KeyEventKind::Repeat;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        inputs.push(InputEvent::Key(KeyEvent { kind, ..key }));
    }
    // (That the caret of the page's field is elsewhere is no input here: a page may say so by
    // itself, and a tap that puts it there is told apart.)
    inputs.extend(["", "abcd", "abc secret"].map(|text| InputEvent::Edit {
        text: text.to_owned(),
        cursor: text.len(),
    }));
    inputs.extend(["", "x", "two words"].map(|text| InputEvent::Paste(text.to_owned())));
    inputs.extend(
        [
            ShellCommand::Submit,
            ShellCommand::FocusText,
            ShellCommand::Palette,
            ShellCommand::Paste,
            ShellCommand::SendComposer,
            ShellCommand::Enter,
            ShellCommand::RecordVoice,
            ShellCommand::ViewerStep(true),
        ]
        .map(InputEvent::Shell),
    );
    inputs.extend([InputEvent::FocusLost, InputEvent::FocusGained]);
    assert!(inputs.iter().all(is_tried));

    let (mut turned, mut stayed, mut in_a_field) = (0, 0, 0);
    for (platform, size) in [
        (Platform::Terminal, ((80, 24), false)),
        (Platform::Browser, ((80, 24), false)),
        (Platform::Browser, ((41, 23), true)),
    ] {
        for window in LOGIN_AGAIN {
            let screen = asked(platform, window, size);
            let ((width, height), _) = size;
            let mut ways: Vec<Way> = inputs.iter().cloned().map(Way::Input).collect();
            ways.push(Way::Input(InputEvent::Resize(width, height)));
            ways.push(Way::Notice);
            if platform == Platform::Browser {
                ways.push(Way::PageField);
            }
            // (The browser's login has no field, for a paste or for something selected.)
            if platform == Platform::Browser && screen.app.text_focus().is_some() {
                in_a_field += 1;
                ways.extend(["", "x", "two words"].map(Way::LatePaste));
                let keys = inputs.iter().filter(|it| matches!(it, InputEvent::Key(_)));
                ways.extend(keys.cloned().map(Way::Selected));
            }
            // Everything there is on the screen, once.
            let mut seen: Vec<Option<HitId>> = vec![Some(button)];
            for (column, row) in (0..height).flat_map(|row| (0..width).map(move |x| (x, row))) {
                let target = screen.app.hits.at(column, row);
                if seen.contains(&target) {
                    continue;
                }
                seen.push(target);
                for kind in [
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::Down(MouseButton::Right),
                    MouseEventKind::Down(MouseButton::Middle),
                    MouseEventKind::Drag(MouseButton::Left),
                    MouseEventKind::Up(MouseButton::Left),
                    MouseEventKind::Moved,
                ] {
                    ways.push(Way::Input(InputEvent::Mouse(MouseEvent {
                        kind,
                        ..click((column, row))
                    })));
                }
                let lines = 1;
                ways.push(Way::Input(InputEvent::Scroll { column, row, lines }));
            }
            assert!(seen.len() > 4, "{seen:?}\n{}", screen.text());
            for way in ways {
                let mut screen = asked(platform, window, size);
                let paste = matches!(way, Way::LatePaste(_)).then(|| {
                    screen.app.on_event(InputEvent::Shell(ShellCommand::Paste));
                    let asked_for = screen.app.take_os_requests();
                    let [OsRequest::ReadClipboard { id }] = asked_for.as_slice() else {
                        panic!("the clipboard was not asked for: {asked_for:?}");
                    };
                    screen.key(KeyCode::Esc);
                    clock.pass(GUARD);
                    assert!(screen.app.question().is_some(), "{}", screen.text());
                    *id
                });
                screen.app.take_dirty();
                let before = form(&screen);
                let clicked = match &way {
                    Way::Input(InputEvent::Mouse(mouse)) => {
                        let on = screen.app.hits.at(mouse.column, mouse.row);
                        matches!(mouse.kind, MouseEventKind::Down(_))
                            && !matches!(on, Some(HitId::KeyBar(_)))
                    }
                    Way::PageField | Way::Notice => true,
                    Way::Input(_) | Way::Selected(_) | Way::LatePaste(_) => false,
                };
                match way.clone() {
                    Way::Input(input) => screen.app.on_event(input),
                    Way::PageField => screen.app.field_tapped(),
                    Way::Selected(key) => {
                        let selected = SelectedText {
                            text: "abc",
                            start: 0,
                            end: 3,
                        };
                        screen.app.on_event_selected(key, selected);
                    }
                    Way::LatePaste(text) => {
                        let id = paste.expect("it was asked for");
                        screen.app.on_clipboard_paste(id, text.to_owned());
                    }
                    Way::Notice => screen.app.on_matrix(MatrixEvent::NoticeClicked {
                        room_id: "!cats:example.org".into(),
                        event: None,
                    }),
                }
                let is_drawn = screen.app.take_dirty();
                let goes = screen.app.question().is_none();
                screen.draw();
                let what = format!("{platform:?}, {window}, {way:?}\n{}", screen.text());
                assert!(
                    is_drawn || !goes,
                    "the question is still on the screen: {what}"
                );
                assert!(!logs_out(&screen.sent()), "{what}");
                let after = form(&screen);
                let there = matches!(after, Some((.., LoginForm::LOGOUT_BUTTON)));
                if !there && (clicked || after != before) {
                    turned += 1;
                    assert_eq!(screen.app.question(), None, "{what}");
                }
                if screen.app.question().is_some() {
                    stayed += 1;
                    continue;
                }
                // (Where a login is under way there is none.)
                let at = screen.app.hits.rect_of(button);
                let Some(at) = at.filter(|_| screen.app.login_has_logout()) else {
                    continue;
                };
                let at = (at.x + 1, at.y);
                clock.pass(GUARD);
                screen.tap(at);
                assert!(!logs_out(&screen.sent()), "{what}");
                assert!(screen.app.question().is_some(), "{what}");
                clock.pass(GUARD);
                click_on(&mut screen, button);
                assert!(logs_out(&screen.sent()), "{what}\n{}", screen.text());
            }
        }
    }
    assert!(turned > 300 && stayed > 50, "{turned}, {stayed}");
    assert_eq!(in_a_field, 2, "on both sizes of the browser");
}

/// It broke off while Esc asked: Enter in the field, or on the button of the browser's login,
/// says that, and the question is not in its way.
#[test]
fn a_login_that_cannot_be_sent_says_why_in_place_of_the_question() {
    for window in LOGIN_AGAIN {
        let mut screen = login_again(window, 0);
        screen.key(KeyCode::Esc);
        assert!(screen.app.question().is_some(), "{}", screen.text());
        screen.app.session_restarting = true;
        let why = screen.app.offline_or_demo_reason();
        screen.key(KeyCode::Enter);
        assert_eq!(screen.app.question(), None, "{window}");
        let words = words_in_window(&screen);
        assert!(words.contains(why), "{window}\n{}", screen.text());
        assert!(!words.contains("Log out here?"), "{window}\n{words}");
        assert!(screen.sent().is_empty(), "{window}");
    }
}

/// "Decline", "Withdraw request" and "Leave" are three questions: what the room has become while
/// one was asked has another. One room or another, it is left in the same way.
#[test]
fn a_question_whether_to_leave_goes_when_leaving_is_something_else() {
    let kinds = [
        (RoomKind::Room, RoomKind::Favourite, true),
        (RoomKind::Room, RoomKind::Invite, false),
        (RoomKind::Invite, RoomKind::Knock, false),
        (RoomKind::Invite, RoomKind::Room, false),
        (RoomKind::Knock, RoomKind::Knock, true),
    ];
    let set = |screen: &mut Screen, kind: RoomKind| {
        let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
            panic!("room info");
        };
        info.set_kind(kind);
        info.select(InfoRow::Leave);
        info.reveal = true;
        screen.draw();
    };
    for (before, after, stays) in kinds {
        let mut screen = Screen::open((80, 24), "extra: room info populated", |_| {});
        set(&mut screen, before);
        screen.key(KeyCode::Enter);
        let what = format!("{before:?} to {after:?}\n{}", screen.text());
        assert_eq!(screen.app.row_question(), Some(&Confirm::Leave), "{what}");
        set(&mut screen, after);
        assert_eq!(screen.app.question().is_some(), stays, "{what}");
    }
}

/// Enter in the field logs in, whatever Esc has asked: how that goes is said then, not what a
/// logout loses.
#[test]
fn a_login_that_is_under_way_ends_the_login_s_question() {
    let mut screen = login_again(LOGIN_AGAIN[0], 0);
    screen.key(KeyCode::Esc);
    assert!(screen.app.question().is_some(), "{}", screen.text());
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    let logs_in = |sent: &MatrixCmd| matches!(sent, MatrixCmd::ReauthPassword { .. });
    assert!(sent.iter().any(logs_in), "{sent:?}");
    for (news, says) in [
        (None, "Re-authenticating"),
        (Some("Wrong password"), "Wrong password"),
    ] {
        if let Some(error) = news {
            screen
                .app
                .on_matrix(MatrixEvent::LoginFailed(error.to_owned()));
            screen.draw();
        }
        let text = screen.text();
        assert_eq!(screen.app.question(), None, "{text}");
        assert!(text.contains(says), "{says}\n{text}");
        assert!(!text.contains("Log out here?"), "{text}");
    }
}

/// The stores of earlier logins are counted while it is asked: what is lost now has to be read
/// for a moment. Where nothing more is lost than it says, the next press is the answer.
#[test]
fn the_login_s_logout_that_comes_to_lose_more_has_to_be_read_again() {
    let clock = GivenClock::start();
    for (before, after, at_once) in [(0, 2, false), (1, 2, false), (2, 0, true), (2, 2, true)] {
        let mut screen = login_again(LOGIN_AGAIN[0], before);
        screen.key(KeyCode::BackTab);
        clock.pass(GUARD);
        screen.app.on_matrix(MatrixEvent::EarlierStores(after));
        screen.draw();
        let what = format!("{before} to {after}\n{}", screen.text());
        assert!(screen.app.question().is_some(), "{what}");
        screen.key(KeyCode::Enter);
        assert_eq!(logs_out(&screen.sent()), at_once, "{what}");
        if !at_once {
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(logs_out(&screen.sent()), "{what}");
        }
    }
}

/// So it is with the messages that wait, also where nobody knew whether some do, and where it
/// turns out that there are more; and with drafts.
#[test]
fn the_login_s_logout_that_comes_to_lose_messages_has_to_be_read_again() {
    let clock = GivenClock::start();
    let none = (Queued::Nothing, 0);
    for (before, after, at_once) in [
        (none, (Queued::Something(1), 0), false),
        ((Queued::Unknown, 0), (Queued::Something(1), 0), false),
        ((Queued::Something(1), 0), (Queued::Something(2), 0), false),
        ((Queued::Something(2), 0), (Queued::Something(1), 0), false),
        ((Queued::Something(1), 0), none, true),
        (none, (Queued::Nothing, 1), false),
        ((Queued::Nothing, 1), (Queued::Nothing, 2), false),
        ((Queued::Nothing, 2), (Queued::Nothing, 1), false),
        ((Queued::Something(1), 1), (Queued::Nothing, 1), false),
        ((Queued::Nothing, 2), none, true),
    ] {
        let mut screen = login_again(LOGIN_AGAIN[0], 0);
        hears(&mut screen.app, before.0, before.1);
        screen.key(KeyCode::BackTab);
        clock.pass(GUARD);
        hears(&mut screen.app, after.0, after.1);
        screen.draw();
        let what = format!("{before:?} to {after:?}\n{}", screen.text());
        let says = words_in_window(&screen).contains("not sent yet");
        assert_eq!(says, after != none, "{what}");
        screen.key(KeyCode::Enter);
        assert_eq!(logs_out(&screen.sent()), at_once, "{what}");
        if !at_once {
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(logs_out(&screen.sent()), "{what}");
        }
    }
}

/// It could not be done: that is said at once, and nothing is asked.
#[test]
fn the_login_does_not_ask_to_log_out_while_nothing_can_be_sent() {
    type Tries = fn(&mut Screen);
    let tries: [(&str, Tries); 2] = [
        ("Esc", |screen| screen.key(KeyCode::Esc)),
        ("the button", |screen| {
            click_on(screen, HitId::Do(Action::LoginLogout));
        }),
    ];
    for (what, tries) in tries {
        let mut screen = login_again(LOGIN_AGAIN[0], 0);
        screen.app.session_restarting = true;
        for _ in 0..2 {
            tries(&mut screen);
            let text = screen.text();
            assert!(!text.contains("Log out here?"), "{what}\n{text}");
            let Some(Modal::Login(form)) = &screen.app.modal else {
                panic!("the login");
            };
            assert!(form.error.is_some(), "{what}\n{text}");
            assert_eq!(screen.app.question(), None, "{what}");
        }
        // Going on to the button says nothing yet, and does not ask either.
        let on_it = |screen: &Screen| match &screen.app.modal {
            Some(Modal::Login(form)) => form.focus == LoginForm::LOGOUT_BUTTON,
            _ => panic!("the login"),
        };
        while !on_it(&screen) {
            screen.key(KeyCode::Tab);
        }
        assert_eq!(screen.app.question(), None, "{what}");
        screen.key(KeyCode::Tab);
        // It broke off while it was asked: the press says so, too.
        screen.app.session_restarting = false;
        screen.key(KeyCode::Esc);
        assert!(screen.app.question().is_some(), "{what}");
        screen.app.session_restarting = true;
        click_on(&mut screen, HitId::Do(Action::LoginLogout));
        assert_eq!(screen.app.question(), None, "{what}");
        screen.app.session_restarting = false;
        assert!(!logs_out(&screen.sent()), "{what}");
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

/// What the server says of the person takes away what is asked: they are ignored now, or not
/// any more, or a direct chat has come, which may be the one with them.
#[test]
fn news_of_somebody_end_what_is_asked_about_them() {
    let ignored =
        |ids: &[&str]| MatrixEvent::IgnoredUsers(ids.iter().map(|id| (*id).to_owned()).collect());
    let bob: &[&str] = &["@bob:example.org"];
    let eve: &[&str] = &["@eve:example.org"];
    for (what, was, is) in [
        ("ignored", eve, bob),
        ("ignored in user info", eve, bob),
        ("ignored", bob, eve),
        ("ignored in user info", bob, eve),
    ] {
        let asking = asking_about_people().into_iter();
        let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
        screen.app.on_matrix(ignored(was));
        screen.draw();
        press_and_see(&mut screen, key);
        let asked = ui::question_words(&screen.app);
        assert!(asked.is_some(), "{what}");
        // The same list once more is no news.
        screen.app.on_matrix(ignored(was));
        screen.draw();
        assert_eq!(ui::question_words(&screen.app), asked, "{what}");
        screen.app.on_matrix(ignored(is));
        screen.draw();
        assert_eq!(ui::question_words(&screen.app), None, "{what}");
        screen.sent();
        press_and_see(&mut screen, key);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{what}: {sent:?}");
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
    }
    for (window, mut screen, ask, _) in no_chat_yet() {
        let room = |id: &str, direct| RoomSummary {
            id: id.into(),
            name: id.into(),
            category: RoomCategory::Person,
            direct,
            encrypted: true,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        };
        let listed = |rooms: &[(&str, bool)]| {
            let rooms = rooms.iter().map(|(id, direct)| room(id, *direct));
            MatrixEvent::Rooms(rooms.collect())
        };
        let info = match &screen.app.modal {
            Some(Modal::RoomInfo(info)) => info.room_id.clone(),
            _ => "!cats:example.org".to_owned(),
        };
        let info = info.as_str();
        let known = [(info, false), ("!carol:example.org", true)];
        screen.app.on_matrix(listed(&known));
        for (rooms, stays) in [
            // One that was there, and one that is not a direct chat.
            (vec![known[0], known[1]], true),
            (vec![known[0], known[1], ("!new:example.org", false)], true),
            (vec![known[0], known[1], ("!new:example.org", true)], false),
        ] {
            screen.draw();
            if ui::question_words(&screen.app).is_none() {
                screen.sent();
                ask(&mut screen);
                there_is_no_chat(&mut screen);
            }
            assert!(ui::question_words(&screen.app).is_some(), "{window}");
            screen.app.on_matrix(listed(&rooms));
            screen.draw();
            let asks = ui::question_words(&screen.app).is_some();
            assert_eq!(asks, stays, "{window}: {}", screen.text());
        }
    }
}

/// Somebody else has become an admin meanwhile: whoever gives it up is not the last one.
#[test]
fn the_last_admin_is_not_asked_any_more_once_there_is_another_one() {
    for what in ["the last admin", "the last admin in user info"] {
        for admins in [1, 2] {
            let asking = asking_about_people().into_iter();
            let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
            press_and_see(&mut screen, key);
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            let news = match &mut screen.app.modal {
                Some(Modal::RoomInfo(info)) => {
                    let mut details = info.details.clone().unwrap();
                    details.admin_count = admins;
                    for member in &mut details.members {
                        member.role_editable = true;
                    }
                    MatrixEvent::Manage(ManageEvent::Info {
                        room_id: info.room_id.clone(),
                        result: Ok(Box::new(details)),
                    })
                }
                Some(Modal::UserInfo(popup)) => {
                    popup.request = 7;
                    let member = popup.initial_member.clone().unwrap();
                    MatrixEvent::UserProfile {
                        request: 7,
                        result: Ok(Box::new(UserProfile {
                            user_id: popup.user_id.clone(),
                            room_member: Membership::Member(member),
                            own_power_level: 100,
                            admin_count: admins,
                            ..UserProfile::default()
                        })),
                    }
                }
                _ => panic!("{what}"),
            };
            screen.app.on_matrix(news);
            screen.draw();
            let asks = ui::question_words(&screen.app).is_some();
            assert_eq!(asks, admins == 1, "{what}: {admins}\n{}", screen.text());
        }
    }
}

/// Something is under way in the window: the role that is chosen is not taken until it is done.
#[test]
fn a_role_is_not_chosen_while_something_is_under_way() {
    for what in ["the last admin", "the last admin in user info"] {
        for admins in [1, 2] {
            let asking = asking_about_people().into_iter();
            let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
            let has = |screen: &mut Screen, busy| match &mut screen.app.modal {
                Some(Modal::RoomInfo(info)) => {
                    info.busy = busy;
                    info.on_top.roles_mut().unwrap().own.admins = admins;
                }
                Some(Modal::UserInfo(popup)) => {
                    popup.busy = busy;
                    popup.on_top.roles_mut().unwrap().own.admins = admins;
                }
                _ => panic!("{what}"),
            };
            has(&mut screen, Some("Saving…"));
            screen.draw();
            screen.sent();
            let option = |index| match what {
                "the last admin" => HitId::Do(Action::Manage(Click::RoleOption(index))),
                _ => HitId::UserInfoRoleOption(index),
            };
            let chosen = |screen: &Screen| match &screen.app.modal {
                Some(Modal::RoomInfo(info)) => info.on_top.roles().map(|it| it.selected),
                Some(Modal::UserInfo(popup)) => popup.on_top.roles().map(|it| it.selected),
                _ => panic!("{what}"),
            };
            let before = chosen(&screen);
            assert!(before.is_some(), "{what}");
            // Nor does the highlight move meanwhile.
            for arrow in [KeyCode::Down, KeyCode::Up] {
                press_and_see(&mut screen, KeyEvent::new(arrow, KeyModifiers::NONE));
                assert_eq!(chosen(&screen), before, "{what}: {arrow:?}");
            }
            // (The first one is the role they have.)
            for clicked in [None, None, Some(1), Some(1), Some(2), Some(0)] {
                match clicked {
                    Some(index) => click_on(&mut screen, option(index)),
                    None => press_and_see(&mut screen, key),
                }
                let sent = screen.sent();
                assert!(sent.is_empty(), "{what}: {sent:?}");
                assert_eq!(ui::question_words(&screen.app), None, "{what}");
                assert_eq!(chosen(&screen), before, "{what}: {clicked:?}");
            }
            has(&mut screen, None);
            screen.draw();
            press_and_see(&mut screen, key);
            let asks = ui::question_words(&screen.app).is_some();
            assert_eq!(asks, admins == 1, "{what}");
            assert_eq!(screen.sent().is_empty(), asks, "{what}");
        }
    }
}

/// The focus goes on to the field or another button: what comes next is not about the address.
#[test]
fn a_question_about_an_address_goes_with_the_focus() {
    for (code, back) in [
        (KeyCode::Tab, KeyCode::BackTab),
        (KeyCode::BackTab, KeyCode::Tab),
        (KeyCode::Right, KeyCode::Left),
    ] {
        let asking = asking_about_people().into_iter();
        let (_, mut screen, del) = asking.into_iter().find(|it| it.0 == "an address").unwrap();
        press_and_see(&mut screen, del);
        assert!(ui::question_words(&screen.app).is_some(), "{code:?}");
        screen.key(code);
        assert_eq!(ui::question_words(&screen.app), None, "{code:?}");
        screen.key(back);
        assert_eq!(ui::question_words(&screen.app), None, "{code:?}");
        screen.sent();
        press_and_see(&mut screen, del);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{code:?}: {sent:?}");
        press_and_see(&mut screen, del);
        assert_eq!(screen.sent().len(), 1, "{code:?}");
    }
}

/// Only the address that is highlighted is asked about, and not where another one stood a
/// moment ago.
#[test]
fn an_address_is_asked_about_where_it_is_highlighted_and_was_seen() {
    let clock = GivenClock::start();
    let asking = asking_about_people().into_iter();
    let (_, mut screen, _) = asking.into_iter().find(|it| it.0 == "an address").unwrap();
    let delete = |at| Action::Manage(Click::AddressDeleteLocal(at));
    let addresses = |screen: &mut Screen, change: fn(&mut RoomDetails)| {
        let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
            panic!("room info");
        };
        let mut details = info.details.clone().unwrap();
        change(&mut details);
        info.set_details(details);
    };
    addresses(&mut screen, |it| {
        it.local_aliases.push("#z:example.org".into());
        it.own_homeserver = None;
    });
    screen.draw();
    clock.pass(GUARD);
    let list = match &screen.app.modal {
        Some(Modal::RoomInfo(info)) => {
            crate::manage::address_entries(info.details.as_ref().unwrap())
        }
        _ => panic!("room info"),
    };
    let z = list.iter().position(|it| it.alias == "#z:example.org");
    assert_ne!(z, Some(3));
    screen.app.perform(delete(z.unwrap()));
    screen.draw();
    assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
    screen.app.perform(delete(3));
    screen.draw();
    assert!(
        ui::question_words(&screen.app).is_some(),
        "{}",
        screen.text()
    );
    // The list has changed under the finger.
    screen.app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    addresses(&mut screen, |it| {
        it.local_aliases.insert(0, "#a:example.org".into());
    });
    let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
        panic!("room info");
    };
    let Some(SettingSubview::Addresses { selected, .. }) = info.on_top.page() else {
        panic!("addresses");
    };
    let at = *selected;
    screen.app.perform(delete(at));
    screen.draw();
    assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
}

/// "c" copies who it is about: that is no answer, and what it says can be read.
#[test]
fn copying_an_id_takes_the_question_back() {
    let asking = asking_about_people().into_iter();
    let (_, mut screen, enter) = asking
        .into_iter()
        .find(|it| it.0 == "ignored in user info")
        .unwrap();
    press_and_see(&mut screen, enter);
    assert!(ui::question_words(&screen.app).is_some());
    screen.key(KeyCode::Char('c'));
    assert_eq!(ui::question_words(&screen.app), None);
    let words = words_in_window(&screen);
    assert!(words.contains("Copied Matrix ID"), "{words}");
    screen.sent();
    press_and_see(&mut screen, enter);
    let sent = screen.sent();
    assert!(sent.is_empty(), "{sent:?}");
}

/// It is about somebody, not about a line of the list. News from the server that leave them
/// there leave the question, too; it goes with them, and with the right to do it.
#[test]
fn a_question_about_somebody_stays_with_them_when_the_list_changes() {
    type News = fn(&mut Vec<RoomMember>);
    let news: [(&str, bool, News); 4] = [
        ("somebody came before them", true, |members| {
            let new = RoomMember {
                user_id: "@bea:example.org".into(),
                name: "Bea".into(),
                removable: true,
                ..RoomMember::default()
            };
            members.insert(1, new);
        }),
        ("somebody went before them", true, |members| {
            members.remove(0);
        }),
        ("they went", false, |members| {
            members.remove(1);
        }),
        ("they are above us now", false, |members| {
            members[1].removable = false;
        }),
    ];
    for (what, stays, change) in news {
        let mut screen = Screen::open((80, 24), "extra: room info member selected", |_| ());
        let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
            panic!("room info");
        };
        let (room_id, mut details) = (info.room_id.clone(), info.details.clone().unwrap());
        screen.key(KeyCode::Delete);
        let asked = ui::question_words(&screen.app);
        assert!(asked.is_some());
        screen.sent();
        change(&mut details.members);
        let event = ManageEvent::Info {
            room_id,
            result: Ok(Box::new(details)),
        };
        screen.app.on_matrix(MatrixEvent::Manage(event));
        screen.draw();
        let asks = ui::question_words(&screen.app);
        assert_eq!(asks, asked.filter(|_| stays), "{what}");
        screen.key(KeyCode::Delete);
        let sent = screen.sent();
        if stays {
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::Kick { user_id, .. })]
                        if user_id == "@bob:example.org"
                ),
                "{what}: {sent:?}"
            );
        } else {
            assert!(sent.is_empty(), "{what}: {sent:?}");
        }
    }
}

/// Typing narrows the list, or goes on with an address or a keyword: that is something else than
/// an answer, also when the same is there again. (For "New chat" and the login:
/// `whatever_else_is_done_takes_the_question_back` in [`super::begun`], and
/// [`whatever_turns_to_the_form_takes_the_question_of_the_login_back`].)
#[test]
fn typing_takes_a_question_beside_a_field_back() {
    let letter = InputEvent::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    // The page's own field.
    let edit = InputEvent::Edit {
        text: "b".into(),
        cursor: 1,
    };
    let mut fields = std::collections::BTreeSet::new();
    for typed in [letter, InputEvent::Paste("b".into()), edit] {
        let keyword = asking_rows().into_iter();
        let keyword = keyword.filter(|(what, ..)| *what == "a keyword");
        for (what, mut screen, key) in asking_about_people().into_iter().chain(keyword) {
            // (There is no field in user info and in a list of roles.)
            if what.contains("user info") || what.contains("admin") {
                continue;
            }
            // (The page has a field of its own where the app draws one; a list that is scrolled
            // to a request has its filter out of sight.)
            let shown = ["a member", "an address", "a keyword"].contains(&what);
            if matches!(typed, InputEvent::Edit { .. }) && !shown {
                continue;
            }
            fields.insert(what);
            if what == "an address" {
                // Del in the field for an address is for what is typed: the button asks there.
                for _ in 0..8 {
                    let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
                        panic!("room info");
                    };
                    let view = info.on_top.page();
                    if matches!(view, Some(SettingSubview::Addresses { focus: 0, .. })) {
                        break;
                    }
                    screen.key(KeyCode::Tab);
                }
                let delete = Action::Manage(Click::AddressDeleteLocal(3));
                click_on(&mut screen, HitId::Do(delete));
            } else {
                press(&mut screen, key);
            }
            screen.draw();
            assert!(
                ui::question_words(&screen.app).is_some(),
                "{what}\n{}",
                screen.text()
            );
            screen.app.on_event(typed.clone());
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {typed:?}");
            screen.key(KeyCode::Backspace);
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {typed:?}");
        }
    }
    for what in ["a member", "an address", "a keyword"] {
        assert!(fields.contains(what), "{what}");
    }
}

/// A saved message with a reminder goes with a second press, from its list and from the room.
#[test]
fn a_key_that_is_held_down_takes_no_reminder_away() {
    let saved = |screen: &Screen| screen.app.bookmarks.store.items().len();
    for list in [true, false] {
        let clock = GivenClock::start();
        let mut screen = Screen::new((80, 24));
        screen.app.focus = Pane::Timeline;
        let room = screen.app.active;
        screen.app.rooms[room].messages[0].item = Some(ItemRef::Event("$1:example.org".into()));
        screen.app.timeline.selected = Some(0);
        screen.key(KeyCode::Char('b'));
        assert_eq!(saved(&screen), 1);
        let item = screen.app.bookmarks.store.items()[0].clone();
        let tomorrow = screen.app.bookmarks.clock.now_secs() + 86_400;
        let store = &mut screen.app.bookmarks.store;
        store.set_reminder(&item.room_id, &item.event_id, Some(tomorrow));
        let code = if list {
            screen.app.perform(Action::OpenSaved);
            screen.draw();
            clock.pass(GUARD);
            KeyCode::Delete
        } else {
            KeyCode::Char('b')
        };
        screen.key(code);
        let kind = KeyEventKind::Repeat;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        hold(&mut screen, &clock, KeyEvent { kind, ..key });
        let kept = screen.app.bookmarks.store.items();
        assert_eq!(kept.len(), 1, "list: {list}");
        assert_eq!(kept[0].remind_at, Some(tomorrow), "list: {list}");
        screen.key(code);
        assert_eq!(saved(&screen), 0, "list: {list}\n{}", screen.text());
    }
}

/// Text is still deleted by a key that is held.
#[test]
fn del_that_is_held_down_in_a_field_deletes_on() {
    let clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    screen.app.composer.set_text("/ban @bob:example.org spam");
    screen.key(KeyCode::Enter);
    screen.key(KeyCode::Home);
    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let kind = KeyEventKind::Repeat;
    hold(&mut screen, &clock, KeyEvent { kind, ..del });
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Ban { reason: None, .. })]
        ),
        "{sent:?}"
    );
}

/// The Enter of `/help`, or of its row in the palette, closes the help only when it comes
/// again.
#[test]
fn an_enter_that_is_held_down_leaves_the_help_open() {
    for palette in [false, true] {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            if palette {
                screen.app.perform(Action::OpenPalette);
                for c in "This help".chars() {
                    screen.key(KeyCode::Char(c));
                }
            } else {
                screen.app.composer.set_text("/help");
            }
            screen.key(KeyCode::Enter);
            assert!(screen.app.help_open, "{}", screen.text());
            hold_enter(&mut screen, &clock, kind);
            assert!(
                screen.app.help_open,
                "palette: {palette}, {platform:?} {kind:?}"
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(
                !screen.app.help_open,
                "palette: {palette}, {platform:?} {kind:?}"
            );
        }
    }
}

/// Whoever presses Enter again within a moment in a window that opened with the first one.
const SOON: Duration = Duration::from_millis(150);

/// Runs the entry of the palette that begins so.
fn from_palette(screen: &mut Screen, entry: &str) {
    screen.app.perform(Action::OpenPalette);
    for c in entry.chars() {
        screen.key(KeyCode::Char(c));
    }
    screen.key(KeyCode::Enter);
}

/// Runs the entry of the first message's menu that begins so.
fn from_menu(screen: &mut Screen, entry: &str) {
    let room = screen.app.active;
    let message = &mut screen.app.rooms[room].messages[0];
    message.item = Some(ItemRef::Event("$1:example.org".into()));
    screen.app.open_message_menu(0, Anchor::at(10, 10));
    let Some(Modal::Menu(menu)) = &mut screen.app.modal else {
        panic!("{}", screen.text());
    };
    let wanted = |item: &crate::menu::Item| item.label.starts_with(entry);
    menu.selected = menu.items.iter().position(wanted).unwrap();
    screen.draw();
    screen.key(KeyCode::Enter);
}

type Open = fn(&mut Screen);

/// The windows where Enter at once sends what others see, or takes something back: what each
/// is opened with, always by an Enter.
fn sending_windows() -> [(&'static str, Open); 6] {
    [
        ("stickers", |screen| {
            screen.app.composer.set_text("/sticker");
            screen.key(KeyCode::Enter);
            let room_id = Some(screen.app.rooms[screen.app.active].id.clone());
            let catalog = EmoteCatalog {
                packs: vec![EmotePack {
                    id: "pack".into(),
                    name: "Pack".into(),
                    stickers: vec![StickerItem {
                        shortcode: "cat".into(),
                        name: "cat".into(),
                        url: "mxc://example.org/cat".into(),
                        pack_name: "Pack".into(),
                        dimensions: None,
                        size: None,
                        mime: None,
                    }],
                    ..EmotePack::default()
                }],
            };
            let packs = MatrixEvent::EmotePacks { room_id, catalog };
            screen.app.on_matrix(packs);
            assert!(matches!(screen.app.modal, Some(Modal::Stickers(_))));
        }),
        ("a vote", |screen| {
            let room = screen.app.active;
            screen.app.rooms[room].messages[0].poll = Some(PollInfo {
                question: "Lunch?".into(),
                max_selections: 1,
                answers: vec![PollAnswer {
                    id: "a".into(),
                    text: "Pizza".into(),
                    votes: 0,
                    own: false,
                }],
                ..PollInfo::default()
            });
            from_menu(screen, "Vote in poll");
            assert!(matches!(screen.app.modal, Some(Modal::PollVote(_))));
        }),
        ("an emoji as a reaction", |screen| {
            from_menu(screen, "React");
            assert!(matches!(screen.app.modal, Some(Modal::Emoji(_))));
        }),
        ("the quick reactions", |screen| {
            let room = screen.app.active;
            let message = &mut screen.app.rooms[room].messages[0];
            message.item = Some(ItemRef::Event("$1:example.org".into()));
            screen.app.focus = Pane::Timeline;
            screen.app.timeline.selected = Some(0);
            from_palette(screen, "React with an emoji");
            let text = screen.text();
            assert!(
                matches!(screen.app.modal, Some(Modal::QuickReact(_))),
                "{text}"
            );
        }),
        ("the ignored users", |screen| {
            let bob = vec!["@bob:example.org".to_owned()];
            screen.app.on_matrix(MatrixEvent::IgnoredUsers(bob));
            from_palette(screen, "Ignored users");
            let text = screen.text();
            assert!(
                matches!(screen.app.modal, Some(Modal::IgnoredUsers(_))),
                "{text}"
            );
        }),
        ("a room to forward to", |screen| {
            from_menu(screen, "Forward");
            let picks = matches!(&screen.app.modal, Some(Modal::Palette(p)) if p.pick.is_some());
            assert!(picks, "{}", screen.text());
        }),
    ]
}

/// The Enter that opened one of them sends nothing while it stays down.
#[test]
fn an_enter_that_is_held_down_sends_no_sticker_and_no_vote() {
    for (window, open) in sending_windows() {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            open(&mut screen);
            screen.sent();
            hold_enter(&mut screen, &clock, kind);
            let sent = screen.sent();
            assert!(!acts(&sent), "{window}, {platform:?} {kind:?}: {sent:?}");
            assert!(
                screen.app.modal.is_some(),
                "{window}, {platform:?} {kind:?}"
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(acts(&sent), "{window}, {platform:?} {kind:?}: {sent:?}");
        }
    }
}

/// Enter and at once Enter again, in a menu, the settings, the palette and the room info: where
/// a held key is said to be held the second one counts, as it was pressed. Where it is not, it
/// does after a moment.
#[test]
fn a_second_enter_counts_at_once_where_a_held_one_is_told_from_it() {
    /// What opens the window with an Enter; whether the next one has done something there.
    type Case = (&'static str, Open, fn(&mut Screen) -> bool);
    let cases: [Case; 4] = [
        (
            "menu",
            |screen| {
                screen.app.focus = Pane::Timeline;
                screen.app.timeline.selected = Some(0);
                let room = screen.app.active;
                let message = &mut screen.app.rooms[room].messages[0];
                message.item = Some(ItemRef::Event("$1:example.org".into()));
                from_palette(screen, "Menu for ");
                let Some(Modal::Menu(menu)) = &screen.app.modal else {
                    panic!("{}", screen.text());
                };
                assert_eq!(menu.items[menu.selected].label, "Reply");
            },
            |screen| screen.app.modal.is_none(),
        ),
        (
            "settings",
            |screen| {
                from_palette(screen, "Settings");
                let Some(Modal::Settings(menu)) = &screen.app.modal else {
                    panic!("{}", screen.text());
                };
                assert_eq!(menu.current(), Setting::Theme);
            },
            |screen| screen.app.setting_value(Setting::Theme) != "rat-dark",
        ),
        (
            "palette",
            |screen| {
                screen.app.perform(Action::OpenPalette);
                screen.draw();
                screen.app.note_enter(Place::Pane(screen.app.focus));
            },
            |screen| !matches!(screen.app.modal, Some(Modal::Palette(_))),
        ),
        (
            "room info",
            |screen| {
                from_palette(screen, "Room info");
                let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
                    panic!("{}", screen.text());
                };
                assert_eq!(info.current(), Some(InfoRow::Favourite));
            },
            |screen| {
                screen
                    .sent()
                    .iter()
                    .any(|sent| matches!(sent, MatrixCmd::Manage(ManageCmd::SetFavourite { .. })))
            },
        ),
    ];
    for (window, open, went_on) in cases {
        for platform in [Platform::Browser, Platform::Terminal] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            open(&mut screen);
            assert!(!went_on(&mut screen), "{window}, {platform:?}");
            clock.pass(SOON);
            screen.key(KeyCode::Enter);
            let told = platform == Platform::Browser;
            assert_eq!(
                went_on(&mut screen),
                told,
                "{window}, {platform:?}\n{}",
                screen.text()
            );
            if !told {
                clock.pass(GUARD);
                screen.key(KeyCode::Enter);
                assert!(went_on(&mut screen), "{window}\n{}", screen.text());
            }
        }
    }
}

/// A question is not answered by the second of two quick presses, wherever it is asked, and
/// nothing goes to others by it: nobody has read yet what it is about.
#[test]
fn a_second_enter_settles_nothing_that_nobody_has_read() {
    fn ask(screen: &mut Screen, command: &str) {
        screen.app.composer.set_text(command);
        screen.key(KeyCode::Enter);
        answer(screen);
    }
    let questions: [(&str, Open); 4] = [
        ("ban", |screen| ask(screen, "/ban @bob:example.org spam")),
        ("invite", |screen| ask(screen, "/invite @bob:example.org")),
        ("join", |screen| ask(screen, "/join #party:example.org")),
        ("archive", |screen| ask(screen, "/archive")),
    ];
    for (window, open) in questions.into_iter().chain(sending_windows()) {
        for platform in [Platform::Browser, Platform::Terminal] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            open(&mut screen);
            screen.sent();
            for _ in 0..2 {
                clock.pass(SOON);
                screen.key(KeyCode::Enter);
                let sent = screen.sent();
                assert!(!acts(&sent), "{window}, {platform:?}: {sent:?}");
                assert!(screen.app.modal.is_some(), "{window}, {platform:?}");
            }
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(acts(&sent), "{window}, {platform:?}: {sent:?}");
        }
    }
}

/// An emoji for the draft is seen by nobody yet: there a second press counts at once, too,
/// where it is known to be one.
#[test]
fn a_second_enter_takes_an_emoji_for_the_draft() {
    for platform in [Platform::Browser, Platform::Terminal] {
        let clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.focus = Pane::Composer;
        from_palette(&mut screen, "Emoji picker");
        assert!(
            matches!(screen.app.modal, Some(Modal::Emoji(_))),
            "{}",
            screen.text()
        );
        clock.pass(SOON);
        screen.key(KeyCode::Enter);
        let told = platform == Platform::Browser;
        assert_eq!(!screen.app.composer.is_empty(), told, "{platform:?}");
    }
}

/// "Log out" in the palette, and Enter, Enter, Enter without looking: the settings open, they
/// ask, and that is all.
#[test]
fn three_quick_enters_on_log_out_only_ask() {
    let clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    from_palette(&mut screen, "Log out");
    let asks = |screen: &Screen| screen.app.window_asks() == Some(About::Logout);
    let out = |sent: &[MatrixCmd]| sent.iter().any(|sent| matches!(sent, MatrixCmd::Logout));
    assert!(!asks(&screen), "{}", screen.text());
    for _ in 0..2 {
        clock.pass(SOON);
        screen.key(KeyCode::Enter);
        assert!(asks(&screen), "{}", screen.text());
    }
    let sent = screen.sent();
    assert!(!out(&sent), "{sent:?}");
    clock.pass(GUARD);
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(out(&sent), "{sent:?}");
}

/// A picture that Enter opened from the gallery stays open while it is down, and so does the
/// list when Enter closed the picture.
#[test]
fn an_enter_that_is_held_down_in_the_gallery_opens_one_picture() {
    for (platform, kind) in HELD {
        let clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.images = ImageStore::new(Graphics::halfblocks());
        let room = screen.app.active;
        let picture = crate::gallery::testing::with_picture("$1", 1_796_731_200_000);
        screen.app.rooms[room].messages = vec![picture];
        screen.app.perform(Action::OpenGallery);
        screen.draw();
        assert!(matches!(screen.app.modal, Some(Modal::Gallery(_))));
        clock.pass(GUARD);
        screen.key(KeyCode::Enter);
        assert!(screen.app.images.viewer_open(), "{}", screen.text());
        hold_enter(&mut screen, &clock, kind);
        assert!(screen.app.images.viewer_open(), "{platform:?} {kind:?}");
        clock.pass(GUARD);
        screen.key(KeyCode::Enter);
        assert!(matches!(screen.app.modal, Some(Modal::Gallery(_))));
        hold_enter(&mut screen, &clock, kind);
        assert!(!screen.app.images.viewer_open(), "{platform:?} {kind:?}");
    }
}

/// Before a large file is saved or opened the app asks for the same key again: held down, it
/// asks and does not answer, whichever key it is and wherever it was pressed.
#[test]
fn a_key_that_is_held_down_asks_about_a_large_file_and_saves_none() {
    let saves = |sent: &[MatrixCmd]| {
        let saves = |sent: &&MatrixCmd| matches!(sent, MatrixCmd::SaveFile { .. });
        sent.iter().filter(saves).count()
    };
    let in_chat: Open = |screen| {
        screen.app.focus = Pane::Timeline;
        screen.app.timeline.selected = Some(0);
        // (A key that types nothing asks as well.)
        let f5 = (KeyCode::F(5), KeyModifiers::NONE);
        let timeline = crate::keymap::Context::Timeline;
        let keys = &mut screen.app.keymap;
        keys.apply_rebind(timeline, Action::Save, f5.0, f5.1);
    };
    let in_gallery: Open = |screen| {
        screen.app.perform(Action::OpenGallery);
        let shown = screen.text();
        assert!(
            matches!(screen.app.modal, Some(Modal::Gallery(_))),
            "{shown}"
        );
    };
    for (place, open, code) in [
        ("chat", in_chat, KeyCode::Char('o')),
        ("chat", in_chat, KeyCode::F(5)),
        ("gallery", in_gallery, KeyCode::Char('s')),
        ("gallery", in_gallery, KeyCode::Enter),
    ] {
        for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(Platform::Terminal, (80, 24));
            let room = screen.app.active;
            let film = crate::app::files::tests::file_message("film.bin", 3_000_000_000);
            screen.app.rooms[room].messages = vec![film];
            open(&mut screen);
            screen.draw();
            clock.pass(GUARD);
            screen.sent();
            screen.key(code);
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            hold(&mut screen, &clock, KeyEvent { kind, ..key });
            let sent = screen.sent();
            assert_eq!(saves(&sent), 0, "{place}, {code:?} {kind:?}: {sent:?}");
            clock.pass(GUARD);
            screen.key(code);
            let sent = screen.sent();
            assert_eq!(saves(&sent), 1, "{place}, {code:?} {kind:?}: {sent:?}");
        }
    }
}

/// Presses Ctrl-Q and holds it down for `long`, as `kind` says it.
fn hold_ctrl_q(app: &mut App, clock: &GivenClock, kind: KeyEventKind, long: Duration) {
    const REPEATS: Duration = Duration::from_millis(40);
    let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    app.on_event(InputEvent::Key(quit));
    clock.pass(Duration::from_millis(500));
    for _ in 0..long.as_millis() / REPEATS.as_millis() {
        app.on_event(InputEvent::Key(KeyEvent { kind, ..quit }));
        clock.pass(REPEATS);
    }
}

/// While something would be lost Ctrl-Q asks for another one, and holding it down is none:
/// neither right after it asked, nor once that is too long ago to be an answer. So it is in a
/// window, with `lost` there, and in the chat.
pub(super) fn ctrl_q_that_is_held_down_does_not_quit(lost: impl Fn() -> App) {
    let quit = InputEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
        for seconds in [2, 12] {
            let clock = GivenClock::start();
            let mut app = lost();
            hold_ctrl_q(&mut app, &clock, kind, Duration::from_secs(seconds));
            assert!(!app.should_quit(), "{kind:?}, {seconds} s");
        }
        let clock = GivenClock::start();
        let mut app = lost();
        hold_ctrl_q(&mut app, &clock, kind, Duration::from_secs(2));
        clock.pass(GUARD);
        app.on_event(quit.clone());
        assert!(app.should_quit(), "{kind:?}: pressed again");
    }
}

/// What takes a saved message off the list may be any key.
#[test]
fn any_key_that_is_held_down_takes_no_reminder_away() {
    for code in [KeyCode::F(5), KeyCode::Backspace, KeyCode::Enter] {
        let clock = GivenClock::start();
        let mut screen = Screen::on(Platform::Terminal, (80, 24));
        screen.app.focus = Pane::Timeline;
        let timeline = crate::keymap::Context::Timeline;
        let keys = &mut screen.app.keymap;
        keys.apply_rebind(timeline, Action::SaveForLater, code, KeyModifiers::NONE);
        let room = screen.app.active;
        screen.app.rooms[room].messages[0].item = Some(ItemRef::Event("$1:example.org".into()));
        screen.app.timeline.selected = Some(0);
        screen.key(code);
        let item = screen.app.bookmarks.store.items()[0].clone();
        let tomorrow = screen.app.bookmarks.clock.now_secs() + 86_400;
        let store = &mut screen.app.bookmarks.store;
        store.set_reminder(&item.room_id, &item.event_id, Some(tomorrow));
        screen.key(code);
        let kind = KeyEventKind::Repeat;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        hold(&mut screen, &clock, KeyEvent { kind, ..key });
        // (Taken off and saved again, it would be there without the reminder.)
        let kept = screen.app.bookmarks.store.items();
        assert_eq!(kept.len(), 1, "{code:?}");
        assert_eq!(kept[0].remind_at, Some(tomorrow), "{code:?}");
        screen.key(code);
        assert_eq!(screen.app.bookmarks.store.items().len(), 0, "{code:?}");
    }
}

/// The field for a new address stands above the list, and Del there is for its text, whatever
/// the list asks.
#[test]
fn del_that_is_held_down_in_the_address_field_deletes_on() {
    let mut screen = Screen::open((80, 24), "extra: room info addresses populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        let Some(SettingSubview::Addresses { input, focus, .. }) = info.on_top.page_mut() else {
            panic!("addresses");
        };
        input.set("cats");
        *focus = 0;
        app.set_window_asks(Some(About::Address("#local:example.org".into())));
    });
    screen.key(KeyCode::Home);
    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let kind = KeyEventKind::Repeat;
    for _ in 0..2 {
        screen
            .app
            .on_event(InputEvent::Key(KeyEvent { kind, ..del }));
    }
    let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
        panic!("room info");
    };
    let Some(SettingSubview::Addresses { input, .. }) = info.on_top.page() else {
        panic!("addresses");
    };
    assert_eq!(input.as_str(), "ts");
}

/// The highlight on this row of the settings of a room where the user may change everything.
fn at_setting(screen: &mut Screen, setting: RoomSetting) {
    let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
        panic!("{}", screen.text());
    };
    info.listed.set(Ok(false));
    info.show_settings(true);
    info.select(InfoRow::Setting(setting));
    assert_eq!(info.current(), Some(InfoRow::Setting(setting)));
}

/// The questions of the room settings open on Cancel. The second of two quick presses leaves
/// them on the screen, as nobody has read them yet, and a later one closes them.
#[test]
fn a_second_enter_does_not_put_a_question_of_the_room_settings_away() {
    let asks = |screen: &Screen| matches!(&screen.app.modal, Some(Modal::RoomInfo(info)) if info.on_top.page().is_some());
    for setting in [RoomSetting::Directory, RoomSetting::Upgrade] {
        for platform in [Platform::Browser, Platform::Terminal] {
            let clock = GivenClock::start();
            let mut screen =
                Screen::on(platform, (80, 24)).with("extra: room info populated", |_| ());
            at_setting(&mut screen, setting);
            screen.draw();
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(
                asks(&screen),
                "{setting:?}, {platform:?}\n{}",
                screen.text()
            );
            clock.pass(SOON);
            screen.key(KeyCode::Enter);
            assert!(asks(&screen), "{setting:?}, {platform:?}");
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(!asks(&screen), "{setting:?}, {platform:?}");
        }
    }
}

/// A window with a page on which Enter shows another one, and what is ready for that.
type Page = (&'static str, &'static str, Open);

const PAGES: [Page; 10] = [
    ("listing question", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::Directory);
    }),
    ("upgrade", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::Upgrade);
    }),
    ("join rule", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::JoinRule);
    }),
    ("encryption", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::Encryption);
    }),
    ("set up recovery", "keys status", |screen| {
        screen.app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Verified,
            identity: Identity::Present,
            signing_keys: true,
            master_key: true,
            recovery: RecoveryStatus::NotSetUp,
            ..Security::default()
        }));
        at_button(screen, 0);
    }),
    ("export keys", "keys status", |screen| at_button(screen, 2)),
    ("import keys", "keys status", |screen| at_button(screen, 3)),
    ("next key", "keybinds browse", |_| ()),
    ("from the join rule", "extra: room info join rule", |_| ()),
    ("from the reminder", "saved list", |screen| {
        let room = screen.app.active;
        let message = &mut screen.app.rooms[room].messages[0];
        message.item = Some(ItemRef::Event("$1:example.org".into()));
        let list = screen.app.modal.take();
        screen.app.focus = Pane::Timeline;
        screen.app.timeline.selected = Some(0);
        screen.app.perform(Action::SaveForLater);
        assert_eq!(screen.app.bookmarks.store.items().len(), 1);
        screen.app.modal = list;
        screen.key(KeyCode::Char('r'));
    }),
];

/// This button of the page "Encryption keys" has the focus.
fn at_button(screen: &mut Screen, button: usize) {
    let Some(Modal::Keys(popup)) = &mut screen.app.modal else {
        panic!("{}", screen.text());
    };
    popup.focus = Some(button);
}

/// A page that takes the place of another in the same window is as good as a window of its own:
/// the Enter that led there does nothing on it while it is down, and the next one does.
#[test]
fn an_enter_that_is_held_down_does_nothing_on_the_page_it_led_to() {
    for (page, window, ready) in PAGES {
        for (platform, kind) in HELD {
            let case = format!("{page}, {platform:?} {kind:?}");
            let clock = GivenClock::start();
            let mut screen = Screen::on(platform, (80, 24)).with(window, |_| ());
            ready(&mut screen);
            screen.draw();
            clock.pass(GUARD);
            let before = screen.app.window_open();
            screen.key(KeyCode::Enter);
            screen.sent();
            let led_to = screen.shown();
            if window == "keys status" && page.ends_with("keys") && !platform.has_key_files() {
                let why = "Not available in the browser";
                assert!(led_to.0.contains(why), "{case}\n{}", led_to.0);
                continue;
            }
            let other_page = screen
                .app
                .window_open()
                .is_some_and(|now| Some(now) != before);
            assert!(other_page, "{case}: no page\n{}", led_to.0);
            // Looked at after each: a question that every other one puts away is back at the end.
            clock.pass(Duration::from_millis(500));
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            for press in 1..=20 {
                let held = KeyEvent { kind, ..enter };
                screen.app.on_event(InputEvent::Key(held));
                screen.draw();
                let sent = screen.sent();
                assert!(sent.is_empty(), "{case}, {press}: {sent:?}");
                assert_eq!(screen.shown(), led_to, "{case}, {press}");
                clock.pass(Duration::from_millis(40));
            }
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let goes_on = screen.shown() != led_to || !screen.sent().is_empty();
            assert!(
                goes_on,
                "{case}: nothing came of the next one\n{}",
                led_to.0
            );
        }
    }
}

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

mod every_kind;
