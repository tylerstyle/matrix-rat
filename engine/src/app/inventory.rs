//! Every window of the app, in every state worth a test, and the tests that go through all of them.
//! A new window is added in one place, and all of these tests look at it from then on.
//!
//! An entry ([`Fixture`]) has a name and opens its window in the demo. Many other tests take the
//! windows from here ([`fixtures`], [`extra_sweep_fixtures`]), and the runs of `app::random` start
//! in them, in the tests and in the fuzzer (the `fuzzing` feature), which has no use for the rest.
//!
//! What has to be true of every window, for the terminal and the browser alike, is in
//! `docs/developers/WEB-PHASE-2.md` §3 ("Two tests keep it so"). The tests for it:
//!
//! | File | Holds |
//! |---|---|
//! | `inventory/windows.rs` | the table of the windows ([`fixtures`]): a new one goes here |
//! | `inventory/filled_windows.rs` | more of them, with rows, errors and pages ([`extra_sweep_fixtures`]) |
//! | `inventory/every_page.rs` | no page of a window is missing in these two |
//! | `inventory/phone_ways.rs` | every action can be reached on a phone, without `Esc`, `Ctrl` or `Alt` |
//! | `inventory/closing.rs` | `Esc`, a tap on the `Esc` in the footer and a tap beside the window agree |
//! | `inventory/hits.rs` | what can be tapped lies inside its window, and nothing over anything else |
//! | `inventory/small_screens.rs` | nothing is empty, cut or missing on a phone |
//! | `inventory/swipes.rs` | what Tab brings into sight in a low window, a swipe does, too |
//! | `inventory/told_to_browser.rs` | which keys a window takes for itself, and of which kind its text fields are |

#![cfg_attr(
    not(test),
    allow(
        dead_code,
        unused_imports,
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "the tables of the tests, of which the fuzzer takes the windows"
    )
)]

mod closing;
#[cfg(test)]
mod every_page;
mod filled_windows;
mod hits;
mod phone_ways;
mod small_screens;
#[cfg(test)]
mod swipes;
mod told_to_browser;
mod windows;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

pub(super) use filled_windows::extra_sweep_fixtures;
#[cfg(test)]
pub(crate) use hits::words_in_the_window;
pub(super) use hits::{is_bordered_popup, popup_hits_slice};
pub(super) use windows::{changed_people, fixtures};

use super::App;
use crate::devices::{KeysStage, SessionStage};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::keymap::EditorStage;
use crate::manage::SettingSubview;
use crate::modal::Modal;
use crate::ui;

pub(super) struct Fixture {
    pub(super) name: &'static str,
    pub(super) setup: fn(&mut App),
    /// True when the drawn popup has a `HitId::PopupEscape` footer target naming `Esc`.
    has_esc_footer: bool,
    /// True when a stray tap on the backdrop must leave the state unchanged.
    backdrop_ignored: bool,
}

/// Exhaustive modal variant name so any new `Modal` variant fails to compile here until
/// the table of the windows ([`fixtures`]) covers it.
pub(super) fn modal_variant(modal: &Modal) -> &'static str {
    match modal {
        Modal::Login(_) => "Login",
        Modal::Recovery(_) => "Recovery",
        Modal::Emoji(_) => "Emoji",
        Modal::QuickReact(_) => "QuickReact",
        Modal::Settings(_) => "Settings",
        Modal::Verify(_) => "Verify",
        Modal::Palette(_) => "Palette",
        Modal::Search(_) => "Search",
        Modal::GlobalSearch(_) => "GlobalSearch",
        Modal::New(_) => "New",
        Modal::RoomInfo(_) => "RoomInfo",
        Modal::UserInfo(_) => "UserInfo",
        Modal::OwnProfile(_) => "OwnProfile",
        Modal::Menu(_) => "Menu",
        Modal::Keybinds(_) => "Keybinds",
        Modal::IgnoredUsers(_) => "IgnoredUsers",
        Modal::Report(_) => "Report",
        Modal::Pinned(_) => "Pinned",
        Modal::ReasonConfirm(_) => "ReasonConfirm",
        Modal::Sessions(_) => "Sessions",
        Modal::Keys(_) => "Keys",
        Modal::PollForm(_) => "PollForm",
        Modal::PollVote(_) => "PollVote",
        Modal::Stickers(_) => "Stickers",
        Modal::Details(_) => "Details",
        Modal::Threads(_) => "Threads",
        Modal::Keywords(_) => "Keywords",
        Modal::Identities(_) => "Identities",
        Modal::Doctor(_) => "Doctor",
        Modal::CrashNote(_) => "CrashNote",
        Modal::Saved(_) => "Saved",
        Modal::Collect(_) => "Collect",
        Modal::Gallery(_) => "Gallery",
        Modal::Toast(_) => "Toast",
    }
}

/// Captures the observable popup state, including sub-states that `Debug` omits or redacts.
pub(super) fn popup_state(app: &App) -> String {
    let detail = match &app.modal {
        None => "None".to_owned(),
        Some(modal) => {
            let tag = modal_variant(modal);
            let sub = match modal {
                Modal::Login(f) => format!("busy={} code={:?}", f.busy.is_some(), f.code),
                Modal::Recovery(f) => format!("busy={}", f.busy),
                Modal::Settings(m) => format!("editing={}", m.editing.is_some()),
                Modal::Keybinds(e) => format!(
                    "stage={}",
                    match e.stage {
                        EditorStage::Browse => "Browse",
                        EditorStage::Capture => "Capture",
                        EditorStage::Conflict { .. } => "Conflict",
                    }
                ),
                Modal::New(p) => format!("stage={:?},busy={}", p.stage, p.busy.is_some()),
                Modal::RoomInfo(i) => {
                    format!(
                        "editing={},ban={},role={},setting_view={},join_spaces={},confirm={},filter_empty={}",
                        i.on_top.field().is_some(),
                        i.on_top.reason().is_some(),
                        i.on_top.roles().is_some(),
                        i.on_top.page().is_some(),
                        matches!(i.on_top.page(), Some(SettingSubview::JoinSpaces { .. })),
                        app.window_asks().is_some(),
                        i.filter.is_empty()
                    )
                }
                Modal::UserInfo(u) => format!(
                    "busy={},ban={},role={},confirm={}",
                    u.busy.is_some(),
                    u.on_top.reason().is_some(),
                    u.on_top.roles().is_some(),
                    app.window_asks().is_some()
                ),
                Modal::OwnProfile(p) => format!("busy={}", p.busy.is_some()),
                Modal::Details(d) => format!("view={:?}", d.view),
                Modal::Sessions(s) => format!(
                    "stage={}",
                    match s.stage {
                        SessionStage::List => "List",
                        SessionStage::Rename(_) => "Rename",
                        SessionStage::SignOut(_) => "SignOut",
                        SessionStage::Grant(_) => "Grant",
                    }
                ),
                Modal::Keys(k) => format!(
                    "stage={}",
                    match &k.stage {
                        KeysStage::Status => "Status",
                        KeysStage::Export(_) => "Export",
                        KeysStage::Import(_) => "Import",
                        KeysStage::SetUp(form) if form.request.is_some() => "SetUp busy",
                        KeysStage::SetUp(_) => "SetUp",
                        KeysStage::Key(shown) if shown.save.is_some() => "Key saving",
                        KeysStage::Key(_) => "Key",
                        KeysStage::Catch(form) if form.request.is_some() => "Catch busy",
                        KeysStage::Catch(_) => "Catch",
                    }
                ),
                Modal::Keywords(_) => format!("confirm={}", app.window_asks().is_some()),
                Modal::Saved(s) => format!(
                    "stage={}",
                    match s.stage {
                        crate::saved::Stage::List => "List",
                        crate::saved::Stage::Remind(_) => "Remind",
                    }
                ),
                Modal::Palette(p) => format!("pick={}", p.pick.is_some()),
                Modal::Verify(v) => format!("kind={:?}", v.kind),
                Modal::Emoji(_)
                | Modal::QuickReact(_)
                | Modal::Search(_)
                | Modal::GlobalSearch(_)
                | Modal::Menu(_)
                | Modal::IgnoredUsers(_)
                | Modal::Report(_)
                | Modal::Pinned(_)
                | Modal::ReasonConfirm(_)
                | Modal::PollForm(_)
                | Modal::PollVote(_)
                | Modal::Stickers(_)
                | Modal::Threads(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Collect(_)
                | Modal::Gallery(_)
                | Modal::Toast(_) => String::new(),
            };
            format!("Some({tag}:{sub})")
        }
    };
    format!(
        "{detail}|help={}|viewer={}|verify_flow={}",
        app.help_open,
        app.images.viewer_open(),
        app.verify.flow.is_some()
    )
}

fn render(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal
}

fn click(app: &mut App, col: u16, row: u16) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

fn esc(app: &mut App) {
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
}

fn cells_text(terminal: &Terminal<TestBackend>, rect: ratatui::layout::Rect) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for x in rect.x..rect.right() {
        out.push_str(buf.cell((x, rect.y)).unwrap().symbol());
    }
    out
}
