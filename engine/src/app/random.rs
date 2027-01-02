//! Random keys, clicks, window sizes, waits and news from the worker for the demo app, and
//! the rules that hold after every one of them. The fuzz target `app_events` reads its
//! bytes as such a run ([`check`]), and a test here plays a fixed set of runs with every
//! build.
//!
//! The same bytes are always the same run. The app goes by a given clock
//! (`crate::time::given`), keeps its things in memory and finds no programs; what it asks
//! of the machine around it (a link to open, the clipboard, whether a file is there) is
//! dropped unanswered. With a worker it hears everything a worker can say (`app::samples`),
//! as an answer to what it asked last or out of the blue. Now and then what the open window was
//! asked for goes wrong (`errors::put`). A run ends where the app would end.
//!
//! The rules ([`check`] panics where one does not hold, after a line `finding: ...` by
//! which `fuzz/run.sh` tells its cases apart; [`KNOWN`] is what does not hold yet):
//!
//! 1. Nothing panics.
//! 2. Every click target lies on the screen.
//! 3. The targets of an open window lie inside its frame.
//! 4. The field or button with the keyboard focus is on the screen.
//! 5. An open window is drawn, and shows its way out: the `Esc` of its hint line, or
//!    what it has instead ([`way_out`]).
//! 6. `Esc`, pressed often enough, leads back to the main view. Tried where a run ends
//!    (and where it says so): any part of a run is a run too, so this is asked of every
//!    moment.
//! 7. A button that asks to be pressed again stays under the pointer that pressed it.
//! 8. A window with a list shows a row of it: its buttons are for the selected one.
//! 9. The palette opens from the main view and from the find bar, by its button on the key
//!    bar too, except while the bar rests: the app has just taken a text field away.
//! 10. While a button waits to be pressed again, the words that say so can be read whole.
//! 11. A new recovery key can be read whole where its window has the rows for it and for a
//!     button (two, where they do not fit beside each other); in a lower one it says that it
//!     is cut.
//! 12. The text field that has the keys, as it is told to a phone, is the one that a key, a
//!     paste and a click change ([`App::lost_line`]).
//! 13. The rows of the messages that were kept from the frame before are what they would be laid
//!     out as now ([`ui::outdated_row`]).
//! 14. A window that tells what went wrong shows the beginning of it.
//!
//! `STEPS=1` in the environment prints each step of a run as it is taken, and the frame in
//! which a rule was broken or the last one, for a case the fuzzer found. All of it is the demo's and this
//! file's, nothing private.

mod errors;
mod windows;

use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedReceiver;

use super::App;
use super::inventory::{is_bordered_popup, modal_variant, popup_hits_slice, popup_state};
use super::question::{About, NO_ROOM};
use super::samples::{self, Asked as AskedOfWorker};
use super::twice::Question;
use super::typed::Along;
use crate::action::Action;
use crate::devices::{Click as DevicesClick, ExportForm, ImportForm, KeysStage, SessionStage};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    ShellCommand,
};
use crate::keybar::BarKey;
use crate::keymap::{ACTIONS, DEFAULT};
use crate::manage::{Click as ManageClick, NewPopup, PermAction, SettingSubview, Stage};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixHandle, OwnKeys, RecoveryStatus, Security, SpaceSummary,
    SyncStatus, VerifyStage, VerifyUpdate,
};
use crate::modal::{LoginForm, Modal, ReasonConfirmPopup, ReportForm};
use crate::model::demo_rooms;
use crate::people::OwnProfilePopup;
use crate::platform::Platform;
use crate::qr_login::Step;
use crate::recovery::SaveForm;
use crate::storage::MemStorage;
use crate::theme::{DEFAULT_THEME, Theme};
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::{HitId, InputTarget};

/// Bytes in front of the events: the window that is open at the start, the kind of app,
/// its columns and its rows.
const HEAD: usize = 4;
/// Bytes of one event: what it is, and two for its details.
const EVENT: usize = 3;
/// Events of a run; what more bytes would say is not looked at.
const MOST_EVENTS: usize = 80;
/// The longest input that says something.
#[cfg(test)]
pub(crate) const MOST_BYTES: usize = HEAD + EVENT * MOST_EVENTS;

/// `Esc` this often has to be enough, from anywhere: windows over windows, their parts,
/// the filter, a thread, the chat.
const ESCAPES: usize = 16;

/// The window sizes met most: phones (a browser with its key bar, held upright and
/// sideways, with the keyboard up), small and usual terminals, and the ends of the range.
const SIZES: [(u16, u16); 12] = [
    (36, 23),
    (41, 23),
    (41, 12),
    (41, 8),
    (100, 8),
    (100, 14),
    (80, 24),
    (60, 20),
    (120, 40),
    (200, 60),
    (22, 60),
    (20, 6),
];
const NARROWEST: u16 = 20;
const WIDEST: u16 = 200;
const LOWEST: u16 = 6;
const HIGHEST: u16 = 60;

/// How long an event takes to come by itself, and what a wait may be: short of and past
/// the app's own times (a double click, a guard, a notice, a cooldown), and a day.
const MOMENT: Duration = Duration::from_millis(20);
const WAITS: [Duration; 8] = [
    Duration::from_millis(100),
    Duration::from_millis(400),
    Duration::from_millis(900),
    Duration::from_secs(3),
    Duration::from_secs(9),
    Duration::from_secs(61),
    Duration::from_secs(3_700),
    Duration::from_secs(86_500),
];

/// Keys that move, choose, delete and step back, more often than the rest of the keymap.
const MOVES: [KeyCode; 16] = [
    KeyCode::Tab,
    KeyCode::BackTab,
    KeyCode::Enter,
    KeyCode::Esc,
    KeyCode::Up,
    KeyCode::Down,
    KeyCode::Left,
    KeyCode::Right,
    KeyCode::Home,
    KeyCode::End,
    KeyCode::PageUp,
    KeyCode::PageDown,
    KeyCode::Backspace,
    KeyCode::Delete,
    KeyCode::Char(' '),
    KeyCode::F(2),
];

/// Letters for one-key actions and for typing: narrow, wide, joined, from right to left.
const LETTERS: [char; 32] = [
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'm', 'n', 'o', 'p', 'q', 'r', 's', 't',
    'u', 'v', 'x', 'y', '/', '@', ':', '?', '1', 'ü', '漢', '🐀', 'ש',
];

/// What is pasted, or typed into a shell's own field.
const TEXTS: [&str; 16] = [
    "",
    "a",
    "Lunch at one?",
    "one\ntwo\nthree",
    "@al",
    "#rust:example.org",
    "https://example.org/a?b=c",
    "/upload notes.txt",
    "/me waves",
    "/remind in 2 hours",
    "```rust\nfn main() {}\n```",
    "ENCRYPT",
    "שלום 漢字 👩‍👩‍👧‍👦 e\u{301}",
    "\u{202e}\u{1b}[31mred\u{7}",
    "a line that is longer than any field in any window of this app is wide, so that it has \
     to be scrolled or cut, and that has words to wrap at as well as a \
     wordthatislongerthanaphoneiswideandcannotbewrappedanywhereatall",
    "| a | b |\n|---|---|\n| 1 | 2 |",
];

/// The rules, by the panic each ends in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rule {
    OnTheScreen,
    InsideTheWindow,
    FocusShown,
    WindowDrawn,
    WayOutShown,
    EscLeadsHome,
    AskedAgainInPlace,
    ListShown,
    PaletteOpens,
    QuestionShown,
    KeyShown,
    OneField,
    RowsAsNow,
    ErrorShown,
}

/// A rule that did not hold.
#[derive(Debug)]
pub(crate) struct Broken {
    pub rule: Rule,
    /// The window that is open, and its part ([`window_name`]).
    pub window: String,
    /// Which target, field or key it is about.
    pub what: String,
    /// Where things were, for a reader.
    pub detail: String,
    pub size: (u16, u16),
    /// How many events were taken.
    pub steps: usize,
}

/// Something the app does not keep to yet: the rule is off for exactly this, where the
/// screen is lower or narrower than said, and on for everything else. A test plays each
/// `run` and wants to see it break, so an entry leaves the table with its fix.
#[derive(Clone, Copy)]
struct Known {
    rule: Rule,
    window: &'static str,
    /// What [`Broken::what`] starts with.
    what: &'static str,
    below_rows: u16,
    below_columns: u16,
    /// The shortest input that shows it, in hex.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the test of the table"))]
    run: &'static str,
}

impl Known {
    const fn new(
        rule: Rule,
        window: &'static str,
        what: &'static str,
        (below_columns, below_rows): (u16, u16),
        run: &'static str,
    ) -> Self {
        Self {
            rule,
            window,
            what,
            below_rows,
            below_columns,
            run,
        }
    }

    fn is(&self, broken: &Broken) -> bool {
        let (width, height) = broken.size;
        self.rule == broken.rule
            && self.window == broken.window
            && broken.what.starts_with(self.what)
            && (height < self.below_rows || width < self.below_columns)
    }
}

#[rustfmt::skip]
const KNOWN: &[Known] = &{
    use Rule::{FocusShown, InsideTheWindow, OnTheScreen};
    [
        // What has the focus has no room in narrow windows.
        Known::new(FocusShown, "Settings", "the field ", (32, 0), "0e009a000a5d2b"),
        Known::new(FocusShown, "PollForm", "the field Answer", (25, 0), "6d00ee00"),
        Known::new(FocusShown, "RoomInfo", "the field ", (27, 0), "57005e000a3239"),
        // The label in front of a field reaches past the window it is in.
        Known::new(OnTheScreen, "Settings", "InputLabel(", (30, 0), "0e0022000ac803"),
        Known::new(InsideTheWindow, "Settings", "InputLabel(", (30, 0), "0e0016000a7200"),
        Known::new(OnTheScreen, "RoomInfo", "InputLabel(InfoEdit(", (26, 0), "570000000a17d6161600"),
        Known::new(InsideTheWindow, "RoomInfo", "InputLabel(InfoEdit(", (26, 0), "5700fa000a0005"),
    ]
};

/// The check of the fuzz target: plays the run and panics at the first rule that does not
/// hold.
pub(crate) fn check(data: &[u8]) {
    let Err(broken) = play(data, KNOWN) else {
        return;
    };
    let Broken {
        rule,
        window,
        what,
        detail,
        size: (width, height),
        steps,
    } = broken;
    // One rule can be broken in many windows: `fuzz/run.sh` keeps a case for each line
    // like this one.
    eprintln!("finding: {rule:?}, {window}, {what}");
    let at = format!("{what}, {window}; {detail} after {steps} events, {width}x{height}");
    match rule {
        Rule::OnTheScreen => panic!("a click target is off the screen: {at}"),
        Rule::InsideTheWindow => panic!("a click target is outside its window: {at}"),
        Rule::FocusShown => panic!("what has the focus is not on the screen: {at}"),
        Rule::WindowDrawn => panic!("a window is open and not drawn: {at}"),
        Rule::WayOutShown => panic!("a window does not show its way out: {at}"),
        Rule::EscLeadsHome => panic!("Esc does not lead back to the main view: {at}"),
        Rule::AskedAgainInPlace => panic!("a button moved as it asked again: {at}"),
        Rule::ListShown => panic!("a window shows no row of its list: {at}"),
        Rule::PaletteOpens => panic!("the palette did not open: {at}"),
        Rule::QuestionShown => panic!("a question is open and cannot be read: {at}"),
        Rule::KeyShown => panic!("a recovery key is cut: {at}"),
        Rule::OneField => panic!("the field with the keys is not the one that changes: {at}"),
        Rule::RowsAsNow => panic!("the messages are drawn as they were before: {at}"),
        Rule::ErrorShown => panic!("nothing is seen of what went wrong: {at}"),
    }
}

/// Plays the run `data` says, up to the first rule that does not hold and is not `known`
/// not to.
fn play(data: &[u8], known: &[Known]) -> Result<(), Broken> {
    let Some((head, events)) = data.split_first_chunk::<HEAD>() else {
        return Ok(());
    };
    let mut run = Run::new(head, known);
    run.draw();
    run.rules()?;
    for &[kind, a, b] in events.as_chunks::<EVENT>().0.iter().take(MOST_EVENTS) {
        run.event(kind, a, b)?;
        if run.over {
            return Ok(());
        }
    }
    run.show();
    run.home()
}

/// A click that made its button ask to be pressed again.
struct Asked {
    column: u16,
    row: u16,
    button: HitId,
}

struct Run<'a> {
    known: &'a [Known],
    app: App,
    terminal: Terminal<TestBackend>,
    clock: GivenClock,
    /// What the app tells the worker, if it has one.
    commands: Option<UnboundedReceiver<MatrixCmd>>,
    /// What it was told so far, oldest first: the samples answer it.
    told: Vec<MatrixCmd>,
    width: u16,
    height: u16,
    asked: Option<Asked>,
    /// The last thing done was to scroll: what has the focus may be out of sight now, as
    /// the user wished.
    scrolled: bool,
    /// The user has scrolled, and nothing that they have done since was for the field or the button
    /// with the focus: it may be out of sight.
    away: bool,
    /// The last event was typed right after the app moved the keys, for the window before.
    went_nowhere: bool,
    /// An error among words that the user has moved with a key since it came: its beginning may be
    /// out of sight now, until something else is said or it comes anew.
    read_on: Option<String>,
    steps: usize,
    /// The app would have ended.
    over: bool,
    /// Prints every step.
    aloud: bool,
}

impl<'a> Run<'a> {
    fn new(head: &[u8; HEAD], known: &'a [Known]) -> Self {
        let clock = GivenClock::start();
        let &[window, kind, a, b] = head;
        let mut app = demo();
        app.set_async_fs_queries(true);
        app.set_platform(if kind & 1 == 0 {
            Platform::Terminal
        } else {
            Platform::Browser
        });
        app.set_coarse_pointer(kind & 2 != 0);
        let (width, height) = if kind & 4 == 0 {
            size_from_table(a)
        } else {
            size_from(a, b)
        };
        let backend = TestBackend::new(width, height);
        #[cfg_attr(
            not(test),
            expect(
                clippy::expect_used,
                reason = "the backend is a buffer in memory: nothing about it can fail"
            )
        )]
        let terminal = Terminal::new(backend).expect("a terminal in memory");
        let mut run = Self {
            known,
            app,
            terminal,
            clock,
            commands: None,
            told: Vec::new(),
            width,
            height,
            asked: None,
            scrolled: false,
            away: false,
            went_nowhere: false,
            read_on: None,
            steps: 0,
            over: false,
            aloud: std::env::var_os("STEPS").is_some_and(|value| value == "1"),
        };
        if kind & 8 != 0 {
            let (handle, commands) = MatrixHandle::for_test();
            run.app.is_demo = false;
            run.app.matrix = Some(handle);
            // Whose account it is; the settings show it below its label where it is long.
            let account = if kind & 16 == 0 {
                "@alice:example.org"
            } else {
                "@alice.of.the.long.name:matrix.example.org"
            };
            run.app.user_id = Some(account.to_owned());
            run.commands = Some(commands);
        }
        run.fit_key_bar();
        run.say(format_args!(
            "{:?}, {}x{}, {}",
            run.app.platform,
            width,
            height,
            if run.commands.is_some() {
                "with a worker"
            } else {
                "the demo"
            }
        ));
        if let Some(window) = windows::by_number(window) {
            // Drawn once before, as a window opens over a screen that is there: some are
            // placed by what was drawn.
            run.draw();
            run.say(format_args!("open: {}", window.name));
            (window.setup)(&mut run.app);
        }
        run
    }

    fn say(&self, what: std::fmt::Arguments) {
        if self.aloud {
            eprintln!("{:>3} {what}", self.steps);
        }
    }

    /// The frame the last step ended with, for [`Self::aloud`].
    fn show(&self) {
        if !self.aloud {
            return;
        }
        let buffer = self.terminal.backend().buffer();
        for y in 0..self.height {
            let row: String = (0..self.width)
                .filter_map(|x| buffer.cell((x, y)))
                .map(ratatui::buffer::Cell::symbol)
                .collect();
            self.say(format_args!("|{row}|"));
        }
    }

    /// The key bar as the page shows it: on a phone.
    fn fit_key_bar(&mut self) {
        let phone = self.width < 60 || self.height <= 12;
        self.app
            .set_key_bar(self.app.platform.is_browser() && phone);
    }

    /// What the user has in front of them now. Where a frame has found out something that only the
    /// next one tells (a question had no room), the app draws that at once.
    fn draw(&mut self) {
        self.app.take_dirty();
        self.draw_frame();
        if self.app.take_dirty() {
            self.draw_frame();
        }
    }

    fn draw_frame(&mut self) {
        let app = &mut self.app;
        #[cfg_attr(
            not(test),
            expect(
                clippy::expect_used,
                reason = "the backend is a buffer in memory: nothing about it can fail"
            )
        )]
        self.terminal
            .draw(|frame| ui::draw(frame, app))
            .expect("a frame in memory");
    }

    /// What the shell around the app would carry out is dropped; what it asked of files
    /// stays unanswered, as with a disk that hangs.
    fn drop_requests(&mut self) {
        self.app.take_os_requests();
        self.app.take_editor_request();
        self.app.take_paste_request();
        self.app.take_pending_copy();
        self.app.take_fs_queries();
        self.app.take_window_title();
        self.app.take_repaint();
        self.app.suspend_requested = false;
        if let Some(commands) = &mut self.commands {
            while let Ok(command) = commands.try_recv() {
                self.told.push(command);
            }
        }
        if self.app.should_quit {
            self.say(format_args!("the app ends"));
            self.over = true;
        }
    }

    /// One event of the run, the frame after it, and the rules.
    fn event(&mut self, kind: u8, a: u8, b: u8) -> Result<(), Broken> {
        self.steps += 1;
        self.clock.pass(MOMENT);
        let pair = usize::from(u16::from_le_bytes([a, b]));
        // Whatever comes now, only the click below makes a button ask, and only a wait
        // leaves the screen alone.
        let asked = self.asked.take();
        let scrolled = self.scrolled;
        self.scrolled = match kind % 32 {
            19..=21 => true,
            // What comes by itself, a new size, a wait, the focus of the window.
            22..=24 | 28..=31 => scrolled,
            _ => false,
        };
        let away = self.away;
        self.away = match kind % 32 {
            // (A swipe by no row is none.)
            19 => away || wheel_lines(b) != 0,
            20 => true,
            21..=24 | 28..=31 => away,
            _ => false,
        };
        match kind % 32 {
            0..=4 => {
                if let Some(binding) = DEFAULT.get(pair % DEFAULT.len())
                    && !leaves(binding.action)
                {
                    self.key(KeyEvent::new(binding.code, binding.mods))?;
                } else {
                    self.scrolled = scrolled;
                    self.away = away;
                }
            }
            5..=8 => {
                let mods = match b % 8 {
                    0 => KeyModifiers::SHIFT,
                    1 => KeyModifiers::CONTROL,
                    2 => KeyModifiers::ALT,
                    _ => KeyModifiers::NONE,
                };
                self.key(KeyEvent::new(MOVES[usize::from(a) % MOVES.len()], mods))?;
            }
            9 => {
                let letter = LETTERS[usize::from(a) % LETTERS.len()];
                self.key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE))?;
            }
            10..=17 => {
                // What can be clicked: with a window open, that is the window.
                let on_top: Vec<(u16, u16)> = self
                    .app
                    .hits
                    .entries()
                    .iter()
                    .map(|&(rect, target)| (middle(rect), target))
                    .filter(|&((column, row), target)| {
                        self.app.hits.at(column, row) == Some(target)
                    })
                    .map(|(at, _)| at)
                    .collect();
                if let Some(&(column, row)) = on_top.get(pair % on_top.len().max(1)) {
                    let button = if kind % 32 == 17 {
                        MouseButton::Right
                    } else {
                        MouseButton::Left
                    };
                    self.away = away;
                    self.click(column, row, button)?;
                } else {
                    self.scrolled = scrolled;
                    self.away = away;
                }
            }
            18 => {
                let (column, row) = self.cell(a, b);
                self.away = away;
                self.click(column, row, MouseButton::Left)?;
            }
            19 => {
                let (column, row) = self.cell(a, b);
                let lines = wheel_lines(b);
                self.input(InputEvent::Scroll { column, row, lines });
            }
            20 => {
                let (column, row) = self.cell(a, b);
                let kind = if a.is_multiple_of(2) {
                    MouseEventKind::ScrollUp
                } else {
                    MouseEventKind::ScrollDown
                };
                self.input(mouse(kind, column, row));
            }
            21 => {
                let (column, row) = self.cell(a, b);
                self.input(mouse(MouseEventKind::Drag(MouseButton::Left), column, row));
            }
            22 => self.resize(size_from_table(a)),
            23 => self.resize(size_from(a, b)),
            24 => {
                let wait = WAITS[usize::from(a) % WAITS.len()];
                self.say(format_args!("{wait:?} pass"));
                self.clock.pass(wait);
                self.app.on_tick();
                self.asked = asked;
            }
            25 => self.input(InputEvent::Paste(
                TEXTS[usize::from(a) % TEXTS.len()].to_owned(),
            )),
            26 => {
                let text = TEXTS[usize::from(a) % TEXTS.len()].to_owned();
                let cursor = text.floor_char_boundary(usize::from(b).min(text.len()));
                // (The page's field says also what is in it already.)
                let held = self.app.text_focus();
                self.away = away && held.is_none_or(|held| held.text() == text);
                self.input(InputEvent::Edit { text, cursor });
            }
            27 => {
                let command = shell_command(a);
                self.away = away && command == ShellCommand::FocusText;
                self.shell_command(command)?;
            }
            // (Told apart by a bit that no older case has: those say what they always did.)
            28 | 29 if kind >= 128 && self.commands.is_some() => self.sample(a, b),
            28 | 29 => self.news(a, b),
            // (Of a window, what has gone wrong; without one, an action.)
            30 if self.app.modal.is_some() => {
                self.say(format_args!("something goes wrong"));
                let app = &mut self.app;
                let told = match a % 3 {
                    0 => errors::put_on_page(app),
                    1 => errors::pick_too_high(app),
                    _ => false,
                };
                if !told {
                    errors::put(app);
                }
            }
            30 => {
                // What the palette and the menus of the main view run.
                if let Some(spec) = ACTIONS.get(pair % ACTIONS.len())
                    && !leaves(spec.action)
                    && self.at_home()
                {
                    self.say(format_args!("action {}", spec.name));
                    self.scrolled = false;
                    self.away = false;
                    self.app.perform(spec.action);
                }
            }
            _ => match a % 4 {
                0 => self.input(InputEvent::FocusLost),
                1 => self.input(InputEvent::FocusGained),
                _ => return self.home(),
            },
        }
        // (What was typed for the screen before goes nowhere, and is for no field here.)
        self.away |= away && (self.app.has_dropped() || self.went_nowhere);
        self.after()
    }

    /// The frame after an event, and the rules.
    fn after(&mut self) -> Result<(), Broken> {
        self.drop_requests();
        if self.over {
            return Ok(());
        }
        self.draw();
        if errors::of(&self.app) != self.read_on {
            self.read_on = None;
        }
        if let Some(target) = self.app.lost_line() {
            let otherwise = "another field is changed, or none".to_owned();
            self.broken(Rule::OneField, format!("{target:?}"), otherwise)?;
        }
        self.rules()
    }

    fn input(&mut self, event: InputEvent) {
        self.say(format_args!("{event:?}"));
        let said = |app: &App| (errors::of(app), errors::words_at(app));
        let (error, at) = said(&self.app);
        self.went_nowhere = self.app.along(&event) == Along::Nowhere;
        self.app.on_event(event);
        let (error_now, at_now) = said(&self.app);
        if error_now == error && at.is_some() && at_now.is_some() && at_now != at {
            self.read_on = error_now;
        }
    }

    fn key(&mut self, key: KeyEvent) -> Result<(), Broken> {
        // A completion that is open has the keys for up and down first, and the palette's
        // may be one of them. A key that comes right after the app moved the keys goes nowhere.
        // And the user may have given the key another meaning in the pane that has the focus,
        // which goes first there. (The find bar is no pane.)
        let event = InputEvent::Key(key);
        let (code, mods) = crate::keymap::normalize(key);
        let bound = if self.at_home() {
            self.app.bound_key(key)
        } else {
            self.app.find_bar_way_out(code, mods)
        };
        let palette = bound == Some(Action::OpenPalette)
            && !self.app.completion_open()
            && !self.app.meant_for_before(self.app.input_kind(&event))
            && self.palette_can_open();
        self.input(event);
        self.palette_open(palette)
    }

    fn shell_command(&mut self, command: ShellCommand) -> Result<(), Broken> {
        let palette = command == ShellCommand::Palette && self.palette_can_open();
        self.input(InputEvent::Shell(command));
        self.palette_open(palette)
    }

    fn click(&mut self, column: u16, row: u16, button: MouseButton) -> Result<(), Broken> {
        let target = self.app.hits.at(column, row);
        self.say(format_args!("{button:?} click on {target:?}"));
        let palette = button == MouseButton::Left
            && target == Some(HitId::KeyBar(BarKey::Palette))
            && !self.app.key_bar_rests()
            && self.palette_can_open();
        // (One that opens a window with its question, as `/leave` sent with the mouse, is not
        // the button to press again. And "Log out" on the login form does not stay where it is.)
        let open = self.app.modal.is_some();
        let before = self.app.asks_again();
        // (The app does nothing with some: with the second one of a double click, with one on the key
        // bar that has just moved, and with one on a list that has just changed.)
        let down = mouse(MouseEventKind::Down(button), column, row);
        let rests = |key| self.app.key_bar_rests() || self.app.is_second_tap(key);
        let mut refused = matches!(target, Some(HitId::KeyBar(key)) if rests(key))
            || matches!(&down, InputEvent::Mouse(down) if self.app.is_second_click(down));
        self.input(down);
        refused |= self.app.has_refused();
        self.input(mouse(MouseEventKind::Up(button), column, row));
        self.away &= refused || button == MouseButton::Right || is_on_nothing(target);
        let now = self.app.asks_again();
        if button == MouseButton::Left
            && open
            && now.is_some()
            && now != before
            && now != Some(Question::Row(About::LogoutAtLogin))
            && let Some(button) = target
        {
            self.asked = Some(Asked {
                column,
                row,
                button,
            });
        }
        self.palette_open(palette)
    }

    fn cell(&self, a: u8, b: u8) -> (u16, u16) {
        (u16::from(a) % self.width, u16::from(b) % self.height)
    }

    fn resize(&mut self, (width, height): (u16, u16)) {
        self.width = width;
        self.height = height;
        self.terminal.backend_mut().resize(width, height);
        self.fit_key_bar();
        self.input(InputEvent::Resize(width, height));
    }

    /// News from the worker, as they may come at any moment.
    fn news(&mut self, which: u8, detail: u8) {
        let generation = self.app.generation;
        let stage = |detail: u8| match detail % 9 {
            0 => VerifyStage::Requested,
            1 => VerifyStage::Invited,
            2 => VerifyStage::Waiting,
            3 => VerifyStage::Ready,
            4 => VerifyStage::Starting,
            5 => VerifyStage::Compare {
                emoji: Vec::new(),
                decimals: (1_234, 5_678, 9_012),
            },
            6 => VerifyStage::Confirmed,
            7 => VerifyStage::Done,
            _ => VerifyStage::Cancelled {
                reason: "The other device said no".to_owned(),
            },
        };
        let recovery = |detail: u8| match detail % 4 {
            0 => RecoveryStatus::Unknown,
            1 => RecoveryStatus::Ready,
            2 => RecoveryStatus::NotSetUp,
            _ => RecoveryStatus::NeedsKey,
        };
        let text = TEXTS[usize::from(detail) % TEXTS.len()].to_owned();
        let news = match which % 14 {
            0 => MatrixEvent::Sync(match detail % 6 {
                0 => SyncStatus::Connecting,
                1 => SyncStatus::Synced,
                2 => SyncStatus::Offline,
                3 => SyncStatus::Error(text),
                4 => SyncStatus::NoAnswer,
                _ => SyncStatus::Stopped,
            }),
            1 => MatrixEvent::Typing {
                generation,
                names: (0..detail % 5).map(|n| format!("Person {n}")).collect(),
            },
            2 => MatrixEvent::ActionFailed(text),
            3 => MatrixEvent::Error(text),
            4 | 5 => MatrixEvent::Verification(VerifyUpdate {
                flow: 1,
                peer: "phone".to_owned(),
                own: detail & 16 == 0,
                one_device: detail & 128 == 0,
                this_device: detail & 32 == 0,
                peer_verified: detail & 64 == 0,
                stage: stage(detail),
            }),
            6 => MatrixEvent::Security(Security {
                other_devices: detail & 16 == 0,
                signing_keys: detail & 32 == 0,
                recovery: recovery(detail),
                own_keys: match detail % 7 {
                    0 => OwnKeys::Gone,
                    1 => OwnKeys::Lost,
                    2 => OwnKeys::SentAgain,
                    _ => OwnKeys::There,
                },
                ..Security::default()
            }),
            7 => MatrixEvent::Recovery(recovery(detail)),
            8 => MatrixEvent::IgnoredUsers(
                (0..detail % 4)
                    .map(|n| format!("@person{n}:example.org"))
                    .collect(),
            ),
            9 => MatrixEvent::SessionSaved(detail.is_multiple_of(2)),
            10 => MatrixEvent::Paginated {
                generation,
                reached_start: detail.is_multiple_of(2),
            },
            11 => MatrixEvent::Spaces(vec![SpaceSummary {
                id: "!space:example.org".to_owned(),
                name: "A space".to_owned(),
                level: 0,
                rooms: self
                    .app
                    .rooms
                    .iter()
                    .take(usize::from(detail % 4))
                    .map(|room| room.id.clone())
                    .collect(),
                children: Vec::new(),
                can_edit: detail.is_multiple_of(2),
            }]),
            12 => MatrixEvent::RecoverResult(if detail.is_multiple_of(2) {
                Ok(crate::matrix::Recovered::All)
            } else {
                Err(text)
            }),
            _ => MatrixEvent::NeedLogin {
                reason: detail.is_multiple_of(2).then_some(text),
            },
        };
        self.say(format_args!("{news:?}"));
        self.app.on_matrix(news);
    }

    /// Whatever else a worker says (`app::samples`), as an answer to what the app asked it
    /// last: everything there is of a kind, or one thing of it.
    fn sample(&mut self, which: u8, detail: u8) {
        let kinds = samples::EVENTS;
        let Some((name, make)) = kinds.get(usize::from(which) % kinds.len()) else {
            return;
        };
        let mut made = make(&AskedOfWorker {
            app: &self.app,
            commands: &self.told,
        });
        if detail.is_multiple_of(2) && !made.is_empty() {
            made = vec![made.swap_remove(usize::from(detail / 2) % made.len())];
        }
        self.say(format_args!("the worker says {}: {name}", made.len()));
        for event in made {
            self.app.on_matrix(event);
        }
    }

    // ----- the rules ------------------------------------------------------------------

    /// A rule that does not hold, unless that is known.
    fn broken(&self, rule: Rule, what: String, detail: String) -> Result<(), Broken> {
        let broken = Broken {
            rule,
            window: window_name(&self.app),
            what,
            detail,
            size: (self.width, self.height),
            steps: self.steps,
        };
        if self.known.iter().any(|known| known.is(&broken)) {
            return Ok(());
        }
        self.show();
        Err(broken)
    }

    /// Nothing lies over the chat and the room list.
    fn at_home(&self) -> bool {
        self.app.modal.is_none()
            && !self.app.help_open
            && !self.app.images.viewer_open()
            && !self.app.video_open()
    }

    /// The main view, also under the find bar, which gives way to other windows.
    fn palette_can_open(&self) -> bool {
        self.at_home()
            || matches!(self.app.modal, Some(Modal::Search(_)))
                && !self.app.help_open
                && !self.app.images.viewer_open()
                && !self.app.video_open()
    }

    fn palette_open(&self, asked: bool) -> Result<(), Broken> {
        if asked && !matches!(self.app.modal, Some(Modal::Palette(_))) {
            let what = "its key or button".to_owned();
            return self.broken(Rule::PaletteOpens, what, String::new());
        }
        Ok(())
    }

    /// `Esc` until the main view is there. A message that is begun does not go from a window
    /// that has no room to ask, and says so: it waits for a larger one.
    fn home(&mut self) -> Result<(), Broken> {
        if self.escapes()? {
            return Ok(());
        }
        let told = self.app.toast.as_ref().map(|(words, _)| words.as_str());
        if self.app.message_written() && told == Some(NO_ROOM) {
            self.resize((80, 24));
            self.after()?;
            if self.escapes()? {
                return Ok(());
            }
        }
        self.broken(
            Rule::EscLeadsHome,
            format!("{ESCAPES} times Esc"),
            String::new(),
        )
    }

    /// `Esc` a few times: whether the main view is there then.
    fn escapes(&mut self) -> Result<bool, Broken> {
        self.say(format_args!("home by Esc"));
        self.asked = None;
        for _ in 0..ESCAPES {
            if self.at_home() || stays_open(&self.app) {
                return Ok(true);
            }
            self.clock.pass(Duration::from_secs(1));
            self.app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )));
            // What the event before left out of sight comes back with it, if the app takes it.
            self.scrolled = false;
            self.away &= self.app.has_dropped();
            self.app.on_tick();
            self.after()?;
            if self.over {
                return Ok(true);
            }
        }
        Ok(self.at_home() || stays_open(&self.app))
    }

    /// The rules for the frame just drawn.
    fn rules(&self) -> Result<(), Broken> {
        let targets = self.app.hits.entries();
        let screen = Rect::new(0, 0, self.width, self.height);
        for &(rect, target) in targets {
            if !contains(screen, rect) {
                let at = format!("at {rect:?}");
                self.broken(Rule::OnTheScreen, format!("{target:?}"), at)?;
            }
        }
        if let Some(asked) = &self.asked
            && self.app.asks_again().is_some()
        {
            let now = self.app.hits.at(asked.column, asked.row);
            if now != Some(asked.button) {
                self.broken(
                    Rule::AskedAgainInPlace,
                    format!("{:?}", asked.button),
                    format!("{now:?} is there now"),
                )?;
            }
        }
        if let Some(row) = ui::outdated_row(&self.app) {
            let what = "the messages".to_owned();
            self.broken(Rule::RowsAsNow, what, format!("row {row}"))?;
        }
        if !self.at_home() && self.window_fits() {
            if self.app.modal.is_some() || self.app.help_open {
                self.window_rules(popup_hits_slice(targets, self.width, self.height))?;
            }
            if !self.away {
                self.focus_rule(targets)?;
            }
        }
        Ok(())
    }

    /// Whether there is room for a window: 20 columns and 5 rows, with a margin
    /// (`ui::modal::centered`), above the key bar. Without it none is drawn.
    fn window_fits(&self) -> bool {
        self.width >= 22 && self.height.saturating_sub(self.app.video_bottom_rows) >= 6
    }

    /// The rules for the topmost window, whose targets are the last ones of `targets`.
    fn window_rules(&self, targets: &[(Rect, HitId)]) -> Result<(), Broken> {
        // The page draws these itself, over the app.
        let on_the_page = self.app.platform.is_browser()
            && matches!(self.app.modal, Some(Modal::Emoji(_) | Modal::QuickReact(_)));
        if on_the_page {
            return Ok(());
        }
        // A menu may have the reactions beside it, in a frame of their own: from its frame
        // on, every target belongs to the frame before it.
        let menu = matches!(self.app.modal, Some(Modal::Menu(_) | Modal::QuickReact(_)));
        let own = if menu {
            targets
                .iter()
                .position(|(_, id)| matches!(id, HitId::Menu(_) | HitId::QuickReact(_)))
        } else {
            Some(targets.len())
        };
        let Some(frame) = own.and_then(|own| {
            targets[..own]
                .iter()
                .rposition(|(_, id)| *id == HitId::Overlay)
        }) else {
            return self.broken(Rule::WindowDrawn, "its frame".to_owned(), String::new());
        };
        let mut window = Rect::default();
        let mut within = window;
        for &(rect, target) in &targets[frame..] {
            if target == HitId::Overlay {
                window = rect;
                within = if is_bordered_popup(&self.terminal, window) {
                    Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2)
                } else {
                    window
                };
                continue;
            }
            // What brings the app back to work stays beside every window, on the status line: the
            // last rows of the screen, two where a notice stands under the connection.
            if matches!(target, HitId::WorkerRestart | HitId::UpdateReload)
                && !rect.intersects(window)
                && self.height.saturating_sub(rect.y)
                    <= ui::status_height(&self.app, self.width, self.height)
            {
                continue;
            }
            // The way out is on the frame's lower border.
            let fits = if target == HitId::PopupEscape {
                contains(window, rect)
            } else {
                contains(within, rect)
            };
            if !fits {
                let at = format!("at {rect:?}, the window at {window:?}");
                self.broken(Rule::InsideTheWindow, format!("{target:?}"), at)?;
            }
        }
        if !way_out(&self.app, &targets[frame..]) {
            let at = format!("the window at {window:?}");
            self.broken(Rule::WayOutShown, "Esc or its button".to_owned(), at)?;
        }
        if !self.scrolled && list_shown(&self.app, &targets[frame..]) == Some(false) {
            let at = format!("the window at {window:?}");
            self.broken(Rule::ListShown, "a row".to_owned(), at)?;
        }
        let frame = targets[frame].0;
        if let Some(words) = ui::question_words(&self.app)
            && !self.text_in(frame).contains(&words)
        {
            let at = format!("the window at {frame:?}");
            self.broken(Rule::QuestionShown, words, at)?;
        }
        self.key_rule(frame)?;
        self.error_rule(frame)
    }

    /// What stands in the window `frame`, line after line, without its lines and signs.
    fn text_in(&self, frame: Rect) -> String {
        let buffer = self.terminal.backend().buffer();
        let mut text = String::new();
        for y in frame.top()..frame.bottom() {
            let cells = (frame.left()..frame.right()).filter_map(|x| buffer.cell((x, y)));
            text.extend(cells.map(ratatui::buffer::Cell::symbol));
            text.push(' ');
        }
        let words = text
            .split([' ', '│', '▲', '▼'])
            .filter(|word| !word.is_empty());
        words.collect::<Vec<_>>().join(" ")
    }

    /// The rule for a new recovery key, in its window `frame`.
    fn key_rule(&self, frame: Rect) -> Result<(), Broken> {
        let Some(Modal::Keys(popup)) = &self.app.modal else {
            return Ok(());
        };
        let KeysStage::Key(shown) = &popup.stage else {
            return Ok(());
        };
        let text = self.text_in(frame);
        let key = shown.key().as_str();
        if text.contains(key) {
            return Ok(());
        }
        // The window's border and margin, and those of the key.
        let width = usize::from(frame.width).saturating_sub(4 + 2);
        let parts = crate::recovery::key_rows(key, width);
        let rows = usize::from(frame.height).saturating_sub(2);
        // The button with the focus and the way out may stand below each other.
        let on = |id: HitId| matches!(id, HitId::Do(Action::Devices(_)));
        let buttons = self.app.hits.entries().iter().filter(|(_, id)| on(*id));
        let mut buttons: Vec<u16> = buttons.map(|(rect, _)| rect.y).collect();
        buttons.dedup();
        let least = parts.len() + buttons.len().clamp(1, 2);
        // What stands there of it, up to the sign that it goes on.
        let start = key.split(' ').next().unwrap_or(key);
        let cut = text.find(start).and_then(|at| text[at..].split_once('…'));
        if rows < least && cut.is_some_and(|(part, _)| key.starts_with(part)) {
            return Ok(());
        }
        let at = format!("the window at {frame:?}");
        self.broken(Rule::KeyShown, "the key".to_owned(), at)
    }

    /// The rule for what went wrong, in the window `frame`. An error among words that scroll may be
    /// out of sight where the user has just scrolled, or has moved these words with a key.
    fn error_rule(&self, frame: Rect) -> Result<(), Broken> {
        let error = errors::of(&self.app).filter(|_| !self.scrolled);
        let read_on = self.read_on.as_ref().filter(|_| errors::moved(&self.app));
        let Some(error) = error.filter(|error| read_on != Some(error)) else {
            return Ok(());
        };
        let buffer = self.terminal.backend().buffer();
        let mut text = String::new();
        for y in frame.top()..frame.bottom() {
            let mut x = frame.left();
            while let Some(cell) = buffer.cell((x, y)).filter(|_| x < frame.right()) {
                let letter = cell.symbol();
                text.push_str(letter);
                // The cell behind a wide letter still has what stood there before.
                x += crate::text::width(letter).max(1) as u16;
            }
        }
        if errors::begins_in(&text, &error) {
            return Ok(());
        }
        let at = format!("the window at {frame:?}");
        self.broken(Rule::ErrorShown, "the error".to_owned(), at)
    }

    /// The rule for what has the focus: it is in sight, unless the user has scrolled it out of a low
    /// window and done nothing for it since ([`Run::away`]).
    ///
    /// (What the app itself says of that is not asked here: an app that forgets to bring it back
    /// says so there, too.)
    fn focus_rule(&self, targets: &[(Rect, HitId)]) -> Result<(), Broken> {
        if let Some(focused) = focused_button(&self.app)
            && !targets.iter().any(|(_, id)| *id == focused)
        {
            self.broken(Rule::FocusShown, format!("{focused:?}"), String::new())?;
        }
        if self.app.modal.is_some()
            && !waits(&self.app)
            && let Some(field) = self.app.text_focus()
            && self.app.text_focus_rect().is_none()
        {
            let what = format!("the field {}", field.label());
            self.broken(Rule::FocusShown, what, String::new())?;
        }
        Ok(())
    }
}

/// How many rows a swipe is for: some up, some down, or none.
fn wheel_lines(which: u8) -> i16 {
    i16::from(which % 7) - 3
}

/// What the page around the app can ask of it.
fn shell_command(which: u8) -> ShellCommand {
    const COMMANDS: [ShellCommand; 9] = [
        ShellCommand::Palette,
        ShellCommand::Submit,
        ShellCommand::FocusText,
        ShellCommand::Paste,
        ShellCommand::SendComposer,
        ShellCommand::Enter,
        ShellCommand::RecordVoice,
        ShellCommand::ViewerStep(true),
        ShellCommand::ViewerStep(false),
    ];
    COMMANDS[usize::from(which) % COMMANDS.len()]
}

/// Whether a click there is for nothing that has the focus or gets it: the × of an answer takes that
/// answer away, and the focus stays where it is. `Ctrl` and `Alt` are for the next key.
fn is_on_nothing(target: Option<HitId>) -> bool {
    matches!(
        target,
        None | Some(
            HitId::Overlay
                | HitId::Backdrop
                | HitId::PollFormRemove(_)
                | HitId::KeyBar(BarKey::Ctrl | BarKey::Alt)
        )
    )
}

/// An app with a worker after the run `number`, for the test of what a session leaves
/// (`app::fresh`); not `filled`: as that run starts. `None` where the run ends the app.
#[cfg(test)]
pub(super) fn played(
    number: u64,
    filled: bool,
) -> Option<(GivenClock, App, UnboundedReceiver<MatrixCmd>)> {
    let mut data = tests::bytes(number);
    data[1] |= 8;
    let (head, events) = data.split_first_chunk::<HEAD>()?;
    let mut head = *head;
    if !filled {
        head[0] = 0;
    }
    let mut run = Run::new(&head, KNOWN);
    run.draw();
    for &[kind, a, b] in events.as_chunks::<EVENT>().0 {
        if !filled {
            break;
        }
        run.event(kind, a, b).ok()?;
        if run.over {
            return None;
        }
    }
    let Run {
        clock,
        app,
        commands,
        ..
    } = run;
    Some((clock, app, commands?))
}

/// The app as `--demo` starts it, with nothing of this machine: no programs, no files.
pub(super) fn demo() -> App {
    thread_local! {
        /// Read once: a fuzzer starts hundreds of apps a second.
        static THEME: Option<Theme> = Theme::builtin(DEFAULT_THEME);
    }
    #[expect(
        clippy::expect_used,
        reason = "DEFAULT_THEME names a built-in theme (`theme::tests` load it)"
    )]
    let theme = THEME.with(|theme| theme.clone().expect("default theme"));
    let mut app = App::with_theme(
        theme,
        demo_rooms(),
        &App::demo_config(),
        Box::new(crate::probes::NothingHere),
        Box::new(MemStorage::default()),
    );
    app.caught_up = true;
    app
}

/// Actions that end the app or put it away: no part of a run.
fn leaves(action: Action) -> bool {
    matches!(action, Action::Quit | Action::Suspend)
}

fn size_from_table(at: u8) -> (u16, u16) {
    SIZES[usize::from(at) % SIZES.len()]
}

fn size_from(a: u8, b: u8) -> (u16, u16) {
    (
        NARROWEST + u16::from(a) % (WIDEST - NARROWEST + 1),
        LOWEST + u16::from(b) % (HIGHEST - LOWEST + 1),
    )
}

fn middle(rect: Rect) -> (u16, u16) {
    (rect.x + rect.width / 2, rect.y + rect.height / 2)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// What the table of what is known calls the open window: its kind, and which part of it
/// is shown.
fn window_name(app: &App) -> String {
    let Some(modal) = &app.modal else {
        return if app.help_open { "Help" } else { "no window" }.to_owned();
    };
    let kind = modal_variant(modal);
    if let Modal::RoomInfo(info) = modal
        && let Some(view) = info.on_top.page()
    {
        let view = match view {
            SettingSubview::JoinRule { .. } => "JoinRule",
            SettingSubview::JoinSpaces { .. } => "JoinSpaces",
            SettingSubview::GuestAccess { .. } => "GuestAccess",
            SettingSubview::ListConfirm { .. } => "ListConfirm",
            SettingSubview::History { .. } => "History",
            SettingSubview::EncryptConfirm { .. } => "EncryptConfirm",
            SettingSubview::Picture { .. } => "Picture",
            SettingSubview::Addresses { .. } => "Addresses",
            SettingSubview::Permissions { .. } => "Permissions",
            SettingSubview::UpgradeConfirm { .. } => "UpgradeConfirm",
        };
        return format!("{kind} {view}");
    }
    let state = popup_state(app);
    let stage = state
        .split_once(":stage=")
        .and_then(|(_, stage)| stage.split([',', ')']).next());
    match stage {
        Some(stage) => format!("{kind} {stage}"),
        None => kind.to_owned(),
    }
}

/// A form whose answer is on its way, or a window whose content is: it shows that, not
/// its fields, though one of them keeps the focus.
fn waits(app: &App) -> bool {
    match &app.modal {
        Some(Modal::RoomInfo(info)) => info.details.is_none(),
        Some(Modal::Keys(popup)) => match &popup.stage {
            KeysStage::Export(form) => form.request.is_some() || app.keys_fs_checking_export(),
            KeysStage::Import(form) => form.request.is_some() || app.keys_fs_checking_import(),
            _ => false,
        },
        _ => false,
    }
}

/// Windows `Esc` leaves open on purpose: without a login there is no main view, a new
/// recovery key goes only once it is said to be saved, and a change to the own profile
/// that is on its way is waited for.
fn stays_open(app: &App) -> bool {
    match &app.modal {
        Some(Modal::Login(_)) => true,
        Some(Modal::Keys(popup)) => matches!(popup.stage, KeysStage::Key(_)),
        Some(Modal::OwnProfile(popup)) => popup.busy.is_some(),
        _ => false,
    }
}

/// Whether the topmost window, its frame and targets `inside`, shows a way out.
fn way_out(app: &App, inside: &[(Rect, HitId)]) -> bool {
    let shows = |target: HitId| inside.iter().any(|(_, id)| *id == target);
    if shows(HitId::PopupEscape) {
        return true;
    }
    match &app.modal {
        // Closed by a click beside them, which is how menus are.
        Some(Modal::Menu(_) | Modal::QuickReact(_)) => true,
        // The way on is the only way: its buttons and fields.
        // Opening the saved session again and undoing a login take their time.
        Some(Modal::Login(form)) => {
            form.cannot_stop()
                || matches!(&form.code, Some(login) if matches!(login.step, Step::Stopping { .. }))
                || form.busy.is_none() && inside.len() > 1
        }
        Some(Modal::Keys(popup)) => {
            matches!(popup.stage, KeysStage::Key(_)) && shows(devices(DevicesClick::KeySaved))
        }
        _ => false,
    }
}

/// Whether one of `inside` is a row of the open window's list. `None` where it has none,
/// or nothing in it.
fn list_shown(app: &App, inside: &[(Rect, HitId)]) -> Option<bool> {
    let (rows, is_row): (usize, fn(HitId) -> bool) = match app.modal.as_ref()? {
        Modal::Sessions(popup) if matches!(popup.stage, SessionStage::List) => {
            let sessions = match &app.devices.list {
                Some(Ok(list)) => list.sessions.len(),
                _ => 0,
            };
            (sessions, |id| {
                matches!(id, HitId::Do(Action::Devices(DevicesClick::Row(_))))
            })
        }
        // A setting that is being typed is a field.
        Modal::Settings(_) => (1, |id| matches!(id, HitId::Setting(..) | HitId::Input(_))),
        Modal::Palette(palette) => (palette.filtered.len(), |id| matches!(id, HitId::Palette(_))),
        Modal::GlobalSearch(search) => {
            (search.hits.len(), |id| matches!(id, HitId::GlobalSearch(_)))
        }
        Modal::Pinned(popup) => (popup.items.len(), |id| matches!(id, HitId::PinnedRow(_))),
        Modal::Threads(popup) => (popup.shown.len(), |id| matches!(id, HitId::ThreadRow(_))),
        Modal::IgnoredUsers(popup) => (popup.filtered.len(), |id| {
            matches!(id, HitId::IgnoredRow(_))
        }),
        Modal::Stickers(picker) => (picker.filtered.len(), |id| {
            matches!(id, HitId::StickerRow(_))
        }),
        Modal::Keywords(popup) => (popup.list.as_ref().map_or(0, Vec::len), |id| {
            matches!(id, HitId::KeywordRow(_))
        }),
        Modal::Keybinds(_) => (1, |id| matches!(id, HitId::KeybindRow(_))),
        Modal::Saved(popup) if matches!(popup.stage, crate::saved::Stage::List) => {
            (app.bookmarks.store.items().len(), |id| {
                matches!(id, HitId::SavedRow(_))
            })
        }
        _ => return None,
    };
    (rows > 0).then(|| inside.iter().any(|(_, id)| is_row(*id)))
}

fn devices(click: DevicesClick) -> HitId {
    HitId::Do(Action::Devices(click))
}

fn manage(click: ManageClick) -> HitId {
    HitId::Do(Action::Manage(click))
}

/// The target of the button (or the choice, or the switch) of the open window that has the
/// keyboard focus. Not for a field, which `App::text_focus_rect` finds, and not for the
/// selected row of a list, which may be scrolled out of sight with the wheel.
fn focused_button(app: &App) -> Option<HitId> {
    match app.modal.as_ref()? {
        Modal::Login(form) => {
            if form.busy.is_some() || form.code.is_some() {
                return None;
            }
            Some(HitId::Do(match form.focus {
                LoginForm::PASSWORD_BUTTON => Action::LoginSubmit,
                LoginForm::BROWSER_BUTTON => Action::LoginBrowser,
                // The browser's form is made without it.
                LoginForm::CODE_BUTTON if Action::LoginQr.available_on(app.platform) => {
                    Action::LoginQr
                }
                LoginForm::LOGOUT_BUTTON => Action::LoginLogout,
                LoginForm::TRY_AGAIN_BUTTON => Action::LoginRetry,
                _ => return None,
            }))
        }
        Modal::Verify(popup) => popup
            .focused(&app.verify)
            .map(|button| HitId::Do(Action::Verify(button))),
        Modal::New(form) => {
            if form.busy.is_some() || form.field_at(form.focus).is_some() {
                return None;
            }
            match form.stage {
                Stage::Choose => Stage::CHOICES
                    .get(form.choice)
                    .map(|stage| manage(ManageClick::Stage(*stage))),
                Stage::Create | Stage::CreateSpace => Some(manage(match form.focus {
                    NewPopup::BUTTON => ManageClick::Submit,
                    slot => ManageClick::Flip(slot),
                })),
                Stage::Invite => Some(manage(ManageClick::Flip(form.focus))),
                Stage::Preview => {
                    let first = usize::from(form.preview_has_reason());
                    let button = form.focus.checked_sub(first)?;
                    (button < form.preview_buttons().len())
                        .then(|| manage(ManageClick::PreviewBtn(button)))
                }
                Stage::Browse | Stage::Direct => None,
            }
        }
        Modal::RoomInfo(info) => {
            if info.busy.is_some() {
                return None;
            }
            if let Some(chooser) = info.on_top.roles() {
                return Some(manage(ManageClick::RoleOption(chooser.selected)));
            }
            let button = |slot: usize| Some(manage(ManageClick::SettingSlot(slot)));
            match info.on_top.page()? {
                SettingSubview::JoinRule { selected }
                | SettingSubview::GuestAccess { selected }
                | SettingSubview::History { selected } => {
                    Some(manage(ManageClick::SettingChoice(*selected)))
                }
                SettingSubview::JoinSpaces { focus: 0, .. }
                | SettingSubview::EncryptConfirm { focus: 0, .. }
                | SettingSubview::Picture { focus: 0, .. }
                | SettingSubview::Addresses { .. } => None,
                SettingSubview::JoinSpaces { focus, .. }
                | SettingSubview::ListConfirm { focus, .. }
                | SettingSubview::EncryptConfirm { focus, .. }
                | SettingSubview::Picture { focus, .. }
                | SettingSubview::UpgradeConfirm { focus, .. } => button(*focus),
                SettingSubview::Permissions { selected, .. } => {
                    button(selected.checked_sub(PermAction::ALL.len())?)
                }
            }
        }
        Modal::UserInfo(info) => {
            let chooser = info.on_top.roles()?;
            info.busy
                .is_none()
                .then_some(HitId::UserInfoRoleOption(chooser.selected))
        }
        Modal::OwnProfile(form) => {
            if form.busy.is_some() {
                return None;
            }
            Some(match form.focus {
                OwnProfilePopup::NAME_INPUT => HitId::Input(InputTarget::OwnProfileName),
                OwnProfilePopup::AVATAR_PATH => HitId::Input(InputTarget::OwnProfileAvatar),
                slot => HitId::OwnProfileSlot(slot),
            })
        }
        Modal::Report(form) => Some(match form.focus {
            ReportForm::REASON => HitId::Input(InputTarget::ReportReason),
            slot if form.toggle_slot() == Some(slot) => HitId::ReportIgnoreToggle,
            _ => HitId::ReportSubmit,
        }),
        Modal::ReasonConfirm(form) => match form.focus {
            ReasonConfirmPopup::REASON => None,
            slot => Some(HitId::ReasonConfirmBtn(slot == ReasonConfirmPopup::CONFIRM)),
        },
        Modal::Sessions(popup) => match &popup.stage {
            SessionStage::SignOut(form) => {
                (form.request.is_none() && form.on_confirm).then(|| devices(DevicesClick::Confirm))
            }
            SessionStage::List | SessionStage::Rename(_) | SessionStage::Grant(_) => None,
        },
        Modal::Keys(popup) => match &popup.stage {
            KeysStage::Status => Some(devices(popup.focused(app.verify.security))),
            KeysStage::Export(form) => {
                if form.request.is_some() || app.keys_fs_checking_export() {
                    return None;
                }
                match form.focus {
                    ExportForm::CONFIRM => Some(devices(DevicesClick::Confirm)),
                    ExportForm::CANCEL => Some(devices(DevicesClick::Cancel)),
                    _ => None,
                }
            }
            KeysStage::Import(form) => {
                if form.request.is_some() || app.keys_fs_checking_import() {
                    return None;
                }
                match form.focus {
                    ImportForm::CONFIRM => Some(devices(DevicesClick::Confirm)),
                    ImportForm::CANCEL => Some(devices(DevicesClick::Cancel)),
                    _ => None,
                }
            }
            KeysStage::SetUp(form) => form.focused().map(devices),
            KeysStage::Key(shown) => match &shown.save {
                None => Some(devices(shown.focused())),
                Some(save) if save.request.is_some() => None,
                Some(save) => match save.focus {
                    SaveForm::CONFIRM => Some(devices(DevicesClick::Confirm)),
                    SaveForm::CANCEL => Some(devices(DevicesClick::Cancel)),
                    _ => None,
                },
            },
            KeysStage::Catch(form) => form.focused().map(devices),
        },
        Modal::PollForm(form) => Some(HitId::PollFormSlot(form.focus)),
        Modal::PollVote(vote) => {
            (vote.cursor < vote.answers.len()).then_some(HitId::PollVoteAnswer(vote.cursor))
        }
        Modal::Saved(popup) => match &popup.stage {
            crate::saved::Stage::List => None,
            crate::saved::Stage::Remind(form) => Some(HitId::ReminderChoice(form.selected)),
        },
        Modal::Menu(menu) => {
            (menu.selected < menu.items.len()).then_some(HitId::Menu(menu.selected))
        }
        Modal::Recovery(_)
        | Modal::Emoji(_)
        | Modal::QuickReact(_)
        | Modal::Settings(_)
        | Modal::Palette(_)
        | Modal::Search(_)
        | Modal::GlobalSearch(_)
        | Modal::Keybinds(_)
        | Modal::IgnoredUsers(_)
        | Modal::Pinned(_)
        | Modal::Stickers(_)
        | Modal::Details(_)
        | Modal::Threads(_)
        | Modal::Keywords(_)
        | Modal::Identities(_)
        | Modal::Doctor(_)
        | Modal::CrashNote(_)
        | Modal::Collect(_)
        | Modal::Gallery(_)
        | Modal::Toast(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// How many runs the test plays, and on how many threads: enough to see every window
    /// at many sizes, in a fraction of the twenty seconds the build has for it.
    const RUNS: u64 = 3_000;
    const THREADS: u64 = 4;

    /// The bytes of one run: always the same for one number.
    pub(super) fn bytes(number: u64) -> Vec<u8> {
        let mut state = (number + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let events = usize::try_from(next() % 40).unwrap();
        (0..HEAD + EVENT * events)
            .map(|_| next().to_le_bytes()[3])
            .collect()
    }

    fn hex(data: &[u8]) -> String {
        data.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub(super) fn from_hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// Takes the steps of a run one by one and looks at the app after each.
    fn follow(data: &[u8], mut look: impl FnMut(&Run)) -> Result<(), Broken> {
        let (head, events) = data.split_first_chunk::<HEAD>().unwrap();
        let mut run = Run::new(head, KNOWN);
        run.draw();
        run.rules()?;
        look(&run);
        for &[kind, a, b] in events.as_chunks::<EVENT>().0 {
            run.event(kind, a, b)?;
            if run.over {
                return Ok(());
            }
            look(&run);
        }
        run.home()
    }

    /// The fuzz target `app_events` in small, with every build: a fixed set of runs. One
    /// that fails is written out in hex; `STEPS=1` and the test below it show its steps.
    #[test]
    fn random_keys_clicks_and_sizes_break_no_window() {
        let seen: Vec<(BTreeSet<String>, BTreeSet<String>, usize)> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..THREADS)
                .map(|thread| {
                    scope.spawn(move || {
                        let mut windows = BTreeSet::new();
                        let mut told = BTreeSet::new();
                        let mut steps = 0;
                        for number in (thread..RUNS).step_by(THREADS as usize) {
                            let data = bytes(number);
                            let run = follow(&data, |run| {
                                windows.insert(window_name(&run.app));
                                if errors::of(&run.app).is_some() && !run.scrolled {
                                    told.insert(window_name(&run.app));
                                }
                                steps += 1;
                            });
                            if let Err(broken) = run {
                                panic!("run {number} ({}): {broken:?}", hex(&data));
                            }
                        }
                        (windows, told, steps)
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        // The runs are only worth something if they get around.
        let windows: BTreeSet<&String> = seen.iter().flat_map(|(windows, ..)| windows).collect();
        let steps: usize = seen.iter().map(|(.., steps)| steps).sum();
        assert!(
            windows.len() >= 55,
            "{} windows: {windows:?}",
            windows.len()
        );
        assert!(steps >= 15_000, "{steps} steps");
        // Nor is the rule for errors, if hardly a window ever has one.
        let told: BTreeSet<&String> = seen.iter().flat_map(|(_, told, _)| told).collect();
        let all = errors::tests::windows();
        let never: Vec<&String> = all.iter().filter(|window| !told.contains(window)).collect();
        assert!(
            never.is_empty(),
            "no run has an error in these windows, of {}: {never:?}. `errors::put` brings it there; \
             if it does, the runs are too few",
            all.len()
        );
    }

    /// One run by its hex, for a case of the fuzzer's (`od -An -v -tx1 <file>` prints it):
    /// `STEPS=1 RUN=<hex> cargo test -p matrix-rat-engine --lib one_run_by_its_bytes --
    /// --nocapture`. `STRICT=1` stops at what is known not to hold too, to look at an entry
    /// of [`KNOWN`]. Without `RUN`, a run through a few windows of the demo.
    #[test]
    fn one_run_by_its_bytes() {
        let run = std::env::var("RUN").unwrap_or_else(|_| "00010100050000270000160200".into());
        let run: String = run.split_whitespace().collect();
        let strict = std::env::var_os("STRICT").is_some_and(|value| value == "1");
        if let Err(broken) = play(&from_hex(&run), if strict { &[] } else { KNOWN }) {
            panic!("{broken:?}");
        }
    }

    /// More bytes than a run reads would only be ballast for the fuzzer.
    #[test]
    fn the_fuzzer_is_given_as_many_bytes_as_a_run_reads() {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fuzz/run.sh");
        let script = std::fs::read_to_string(script).unwrap();
        let limits = format!("app_events) timeout=5 max_len={MOST_BYTES} ;;");
        assert!(script.contains(&limits), "fuzz/run.sh lacks: {limits}");
    }

    #[test]
    fn the_same_bytes_are_the_same_run() {
        for number in [3, 77, 1_000, 5_000_000] {
            let data = bytes(number);
            let screens = || {
                let mut screens = Vec::new();
                let end = follow(&data, |run| {
                    screens.push(format!("{:?}", run.terminal.backend().buffer()));
                });
                (screens, format!("{end:?}"))
            };
            let first = screens();
            // The machine's clock goes on between the two; the runs do not go by it.
            std::thread::sleep(Duration::from_millis(20));
            assert!(first == screens(), "run {number} is not the same twice");
        }
    }

    /// Each entry of [`KNOWN`] still breaks its rule, by the run written beside it. One
    /// that no longer does was fixed: it leaves the table, and the rule is on for it.
    #[test]
    fn what_is_known_not_to_hold_still_does_not() {
        let mut fixed = Vec::new();
        for (at, known) in KNOWN.iter().enumerate() {
            let mut others = KNOWN.to_vec();
            others.remove(at);
            let found = play(&from_hex(known.run), &others);
            if !found.as_ref().is_err_and(|broken| known.is(broken)) {
                fixed.push(format!(
                    "{:?}, {}, {} ({}): {found:?}",
                    known.rule, known.window, known.what, known.run
                ));
            }
        }
        assert!(
            fixed.is_empty(),
            "take out of KNOWN what holds now:\n{}",
            fixed.join("\n")
        );
    }

    /// Runs that broke a rule once, by where: they keep to all of them now.
    #[rustfmt::skip]
    pub(super) const SETTLED: &[(&str, &[&str])] = &[
        ("a button that moved as it asked again", &[
            "580005000500010a9601", "58004d000070630a0701", "5e06ca190a0000050900121e59",
            "580b01000500000ae903", "5b1842000011be0a02360901000a4b82", "171807000a038c",
            "1f0c14421401001203b4", "00002b00111800050903160200121409",
            "6b0d19a00a0100050003050f030a158a",
            "000e6100190300126105177472001696121309002502050f03130000124405",
        ]),
        ("whether to leave a room whose details did not come", &[
            "181818684b0b519ef1b005b6962c84ee",
        ]),
        ("why the details of a room did not come, once there was no room to ask", &[
            "1b8b0a0697bfe284eecf5e83acc0e800",
        ]),
        ("why a verification ended, below words that were scrolled", &["0d59f3fd62ade93ed2d9"]),
        ("the pinned messages, while a new connection looks them up", &[
            "65dc7794c93630cd371a8bd93b4bbba336fc9c0e6db78c48568b5163fcd7d09d0990",
        ]),
        ("what is said beside a list of pinned messages", &[
            "65dc7794c93630cd371a8bd93b4bbba336fc9c0e6db78c48568b5163fcd7d01e0000",
        ]),
        ("the way out of the new recovery key, its buttons, its file", &[
            "42010200", "42010300", "45010300",
        ]),
        ("the list of the key bindings", &[
            "10010300", "100103000a0000", "11010300000000",
        ]),
        ("a field of the room info", &[
            "570612900a0700170200", "580100000a0f0117111d1902000a00000a0200130091000000",
            "5e010000120000090000050000160200051a001300000a01bd",
        ]),
        ("the reason of a ban, a role", &[
            "580104000a7504", "17000300", "1f010200", "20000300",
        ]),
        ("a question or a recovery key that could not be read", &[
            "45010200", "42000000170200", "001e2c62003f490ad490", "4b000000",
            "621e17000a0103", "6218ac000a0203", "000f0202050f030001000a0100",
        ]),
        ("what went wrong in the login, and in the window that sets up encryption", &[
            "338de4e19f2ec25970b33d7d2a", "2a5b34c78d1ce7f590a91d375a107df5",
            "6ac193e3eb10a8edafb878049dfccbdb7102a826ef0c5bfd26",
            "0d6b9345cb5181cdf0a5400523a98bc7f1c884467d95",
        ]),
        ("a new room, a room's preview", &[
            "65010200000100", "65010300120303000306", "120102000a14000a1c00",
            "0001000000000012210000010005020017dd7b1203d8000000160300",
            "14010200", "14010200000000", "140502020a0202",
        ]),
        ("the time of a reminder", &["50010200", "50000300190000"]),
        ("the keys of messages, their backup", &[
            "40010000170202", "3c01030005000100b709", "3d00000017020000b303",
        ]),
        ("a button that was left out of a narrow row", &[
            "1a005e00", "5b005200", "18004600000000", "30001600000000",
        ]),
        ("the own profile", &[
            "230102000a64bf", "230100000a0300160200", "230002000a0001160300",
        ]),
    ];

    #[test]
    fn what_was_settled_holds() {
        for (what, runs) in SETTLED {
            for run in *runs {
                if let Err(broken) = play(&from_hex(run), KNOWN) {
                    panic!("{what} ({run}): {broken:?}");
                }
            }
        }
    }

    /// A run with this window open from its start, in the terminal at 80x24, and drawn.
    fn with_window(name: &str) -> Run<'static> {
        use crate::app::inventory::extra_sweep_fixtures;
        // (In an account: the demo asks nobody about what it cannot do.)
        let mut run = Run::new(&[0, 4 | 8, 80 - 20, 24 - 6], KNOWN);
        let windows = extra_sweep_fixtures();
        let window = windows.iter().find(|window| window.name == name).unwrap();
        (window.setup)(&mut run.app);
        run.draw();
        run
    }

    /// The windows that `Esc` leads back to have their focus and their list looked at,
    /// whatever the run ended with.
    #[test]
    fn a_look_around_ends_where_esc_leads_home() {
        let mut run = with_window("extra: room info populated");
        run.event(19, 0, 0).unwrap();
        assert!(run.scrolled);
        run.asked = Some(Asked {
            column: 0,
            row: 0,
            button: HitId::PopupEscape,
        });
        run.home().unwrap();
        assert!(!run.scrolled);
        assert!(run.asked.is_none());
    }

    /// Straight from one button that asks to be pressed again to another: the other one is
    /// looked at as well.
    #[test]
    fn every_button_that_asks_is_looked_at() {
        let mut run = with_window("extra: room info member selected");
        let mut asked = Vec::new();
        for click in [
            ManageClick::MemberRemove,
            ManageClick::MemberIgnore,
            ManageClick::MemberIgnore,
        ] {
            let button = manage(click);
            let rect = run.app.hits.last_rect_of(button).expect("the button");
            let (column, row) = middle(rect);
            run.asked = None;
            run.click(column, row, MouseButton::Left).unwrap();
            run.after().unwrap();
            asked.push(run.asked.as_ref().map(|asked| asked.button));
        }
        let [remove, ignore] = [ManageClick::MemberRemove, ManageClick::MemberIgnore].map(manage);
        assert_eq!(asked, [Some(remove), Some(ignore), None]);
    }

    /// An emptied setting for the downloads stands for the folder that the desktop of this
    /// machine names; a run is the same on every machine.
    #[test]
    fn a_run_does_not_look_up_the_download_folder_of_this_machine() {
        let run = Run::new(&[0, 0, 6, 0], KNOWN);
        assert_eq!(
            crate::files::display(&crate::files::resolve_dir("")),
            "~/Downloads"
        );
        assert!(crate::time::given::running());
        drop(run);
        assert!(!crate::time::given::running());
    }

    /// The rules that hold everywhere are asked too: each says so when it is not kept.
    #[test]
    fn the_rules_that_always_hold_notice_when_they_do_not() {
        let rule = |found: Result<(), Broken>| found.err().map(|broken| broken.rule);
        let mut run = Run::new(&[0, 0, 6, 0], KNOWN);
        run.draw();
        assert_eq!(rule(run.palette_open(true)), Some(Rule::PaletteOpens));
        run.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL))
            .unwrap();
        run.after().unwrap();
        assert!(matches!(run.app.modal, Some(Modal::Palette(_))));
        assert_eq!(rule(run.window_rules(&[])), Some(Rule::WindowDrawn));
        // The same window without its Esc, and with it on the first row of the screen.
        let targets = run.app.hits.entries();
        let without_esc: Vec<(Rect, HitId)> = targets
            .iter()
            .copied()
            .filter(|(_, id)| *id != HitId::PopupEscape)
            .collect();
        assert_eq!(
            rule(run.window_rules(&without_esc)),
            Some(Rule::WayOutShown)
        );
        let moved: Vec<(Rect, HitId)> = targets
            .iter()
            .map(|(rect, id)| match id {
                HitId::PopupEscape => (Rect::new(0, 0, rect.width, 1), *id),
                _ => (*rect, *id),
            })
            .collect();
        assert_eq!(rule(run.window_rules(&moved)), Some(Rule::InsideTheWindow));
        let without_rows: Vec<(Rect, HitId)> = targets
            .iter()
            .copied()
            .filter(|(_, id)| !matches!(id, HitId::Palette(_)))
            .collect();
        assert_eq!(rule(run.window_rules(&without_rows)), Some(Rule::ListShown));
        // The window has more to tell than was drawn.
        let mut form = crate::manage::NewPopup::new(crate::manage::Stage::Create);
        let before = run.app.modal.replace(Modal::New(Box::new(form.clone())));
        run.draw();
        assert_eq!(rule(run.rules()), None);
        form.error = Some("No connection to the server.".to_owned());
        run.app.modal = Some(Modal::New(Box::new(form)));
        assert_eq!(rule(run.rules()), Some(Rule::ErrorShown));
        run.app.modal = before;
        run.draw();
        // A message goes and nobody says so: its rows are still there.
        assert_eq!(rule(run.rules()), None);
        let open = run.app.open_index().unwrap();
        run.app.rooms[open].messages.pop().unwrap();
        assert_eq!(rule(run.rules()), Some(Rule::RowsAsNow));
    }
}
