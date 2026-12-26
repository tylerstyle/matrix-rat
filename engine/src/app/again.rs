//! What asks to be pressed again is asked for on the same cell of the screen: a finger that
//! stays where it is presses it again, in a window of any size. ([`super::random`] holds
//! every window to it; here is what a user does in each, and what the second tap does.)

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
use super::inventory::{extra_sweep_fixtures, fixtures};
use crate::action::Action;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::manage::{Click, Confirm, InfoPopup, InfoRow, RoleChooser};
use crate::matrix::{
    BackupStatus, DevicesCmd, DevicesEvent, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent,
    MatrixHandle, RecoveryStatus, RoomMember, Security,
};
use crate::modal::{Modal, Setting, SettingsMenu};
use crate::model::{ItemRef, RoomKind, SendState};
use crate::platform::Platform;
use crate::ui;
use crate::ui::hit::HitId;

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

impl Screen {
    fn new((width, height): (u16, u16)) -> Self {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = super::random::demo();
        app.is_demo = false;
        app.matrix = Some(handle);
        app.user_id = Some("@alice:example.org".into());
        app.set_platform(Platform::Browser);
        app.set_key_bar(width < 60 || height <= 12);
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
        let mut screen = Self::new(size);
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

    fn tap(&mut self, (column, row): (u16, u16)) {
        self.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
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
    /// happens then, the screen holds `question`; what the second tap sent is returned.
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
        let [MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request })] = sent.as_slice()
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
            assert_eq!(
                ui::question_words(&screen.app).as_deref(),
                Some(screen.asks("logs out · Esc stays").as_str())
            );
            let text = screen.text();
            let words: Vec<&str> = text
                .split([' ', '│', '"', '\n', '▲', '▼'])
                .filter(|word| !word.is_empty())
                .collect();
            assert!(
                words
                    .join(" ")
                    .contains(&screen.asks("logs out · Esc stays")),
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
    let mut screen = Screen::new((22, 8));
    let menu = SettingsMenu::select_on(Setting::Logout, false, Platform::Browser);
    screen.app.modal = Some(Modal::Settings(menu));
    screen.draw();
    let at = screen.find("Log out").unwrap();
    for _ in 0..3 {
        screen.tap(at);
        assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
    }
    let sent = screen.sent();
    assert!(!sent.iter().any(|cmd| matches!(cmd, MatrixCmd::Logout)));
    // With more room it is asked as anywhere.
    screen.resize((22, 23));
    let at = screen.find("Log out").unwrap();
    screen.tap(at);
    assert!(ui::question_words(&screen.app).is_some());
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
    let other = HitId::Do(Action::Manage(Click::AddressUnpublish(0)));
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
            let me = RoomMember {
                user_id: "@alice:example.org".into(),
                name: "Alice".into(),
                power_level: 100,
                own: true,
                ..RoomMember::default()
            };
            info.role_chooser = Some(RoleChooser::new(&me, true, 100, 1));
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
        let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
            panic!("room info");
        };
        assert_eq!(info.confirm, Some(Confirm::Leave), "{size:?}");
        assert!(screen.find("Leave room").is_some(), "{}", screen.text());
        assert!(screen.find(&screen.asks("to leave")).is_some());
    }
    let at = screen.find("Leave room").unwrap();
    screen.sent();
    screen.tap(at);
    assert_eq!(screen.sent().len(), 1);
}
