//! What asks to be pressed again is asked for on the same cell of the screen: a finger that
//! stays where it is presses it again, in a window of any size. ([`super::random`] holds
//! every window to it; here is what a user does in each, and what the second tap does.)
//!
//! All of this is tests. In here is what they share: the app on a screen of a given size
//! ([`Screen`]), and pressing things on it. The tests themselves:
//!
//! | File | What asks |
//! |---|---|
//! | `chats.rs` | starting a chat, an invitation, a message that was begun |
//! | `people.rs` | something about a person |
//! | `room_info.rs` | Room info and the settings of a room |
//! | `log_out.rs`, `login.rs` | logging out, in the settings and on the login screen |
//! | `everywhere.rs`, `every_kind.rs` | every question there is, by one rule |
//! | `soon_after.rs`, `held_down.rs`, `message_box.rs` | presses by accident answer nothing |
//! | `bar_went.rs` | a second tap on a key that has gone does nothing to what stands there |

mod bar_went;
mod chats;
mod every_kind;
mod everywhere;
mod held_down;
mod log_out;
mod login;
mod message_box;
mod people;
mod room_info;
mod soon_after;

use std::time::Duration;

use chats::preview;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Margin, Position, Rect};
use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
use super::inventory::{extra_sweep_fixtures, fixtures};
use crate::action::{Action, Pane};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crate::matrix::{
    ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, PastMessages, PreviewMembership,
    Queued,
};
use crate::menu::Anchor;
use crate::modal::Modal;
use crate::model::{ItemRef, RoomPower};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::HitId;

pub(super) use held_down::ctrl_q_that_is_held_down_does_not_quit;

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
        let touched = self.app.platform.is_browser();
        self.app
            .set_key_bar(touched && (width < 60 || height <= 12));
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

/// Presses `key`, and no frame is drawn.
fn press(screen: &mut Screen, key: KeyEvent) {
    screen.app.on_event(InputEvent::Key(key));
}

fn press_and_see(screen: &mut Screen, key: KeyEvent) {
    press(screen, key);
    screen.draw();
}

/// Clicks `target`, wherever it is on the screen now, a while after the last click.
fn click_on(screen: &mut Screen, target: HitId) {
    let at = screen.app.hits.rect_of(target);
    let at = at.unwrap_or_else(|| panic!("{target:?}\n{}", screen.text()));
    screen.app.clicks_apart();
    screen.tap((at.x + 1, at.y));
}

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
