//! What all tests of the verification share: an app with a worker that the test plays, a look at the
//! screen, and what the worker says. The tests themselves are in the files below `tests/`.

mod comparing;
mod making_way;
mod not_ready;
mod own_keys;
mod replaced;
mod set_up;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::matrix::{MatrixEvent, MatrixHandle, SasEmoji};
use crate::time::Instant;
use crate::ui;
use crate::verify::{GUARD, TYPING_PAUSE};

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

type Commands = tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>;

fn connected() -> (App, Terminal<TestBackend>, Commands) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.user_id = Some("@me:example.org".into());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal, commands)
}

fn redraw(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

/// Lets the guard time of the popup's buttons pass.
fn wait_guard(app: &mut App) {
    if let Some(Modal::Verify(popup)) = &mut app.modal {
        popup.armed_at = Instant::now().checked_sub(GUARD).unwrap();
    }
}

/// The user last typed long enough ago.
fn stop_typing(app: &mut App) {
    app.verify.last_key = Instant::now().checked_sub(TYPING_PAUSE);
}

/// Both: nothing was pressed for a while.
fn pause(app: &mut App) {
    wait_guard(app);
    app.after_a_pause();
}

fn drain(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        seen.push(command.describe());
    }
    seen
}

fn find(screen: &str, needle: &str) -> (u16, u16) {
    for (row, line) in screen.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            let col = crate::text::width(&line[..byte]) - 1;
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{screen}");
}

fn update(flow: u64, stage: VerifyStage) -> MatrixEvent {
    MatrixEvent::Verification(VerifyUpdate {
        flow,
        peer: "Phone (ABCDEFGH)".into(),
        own: true,
        one_device: false,
        this_device: true,
        peer_verified: true,
        stage,
    })
}

fn asked_by_a_person() -> MatrixEvent {
    MatrixEvent::Verification(VerifyUpdate {
        flow: 1,
        peer: "@bob:example.org".into(),
        own: false,
        one_device: false,
        this_device: false,
        peer_verified: false,
        stage: VerifyStage::Requested,
    })
}

fn compare() -> VerifyStage {
    let names = ["Dog", "Cat", "Lion", "Horse", "Unicorn", "Pig", "Elephant"];
    let symbols = ["🐶", "🐱", "🦁", "🐎", "🦄", "🐷", "🐘"];
    VerifyStage::Compare {
        emoji: symbols
            .iter()
            .zip(names)
            .map(|(symbol, name)| SasEmoji {
                symbol: (*symbol).into(),
                name: name.into(),
            })
            .collect(),
        decimals: (1234, 5678, 9012),
    }
}

fn unverified() -> Security {
    Security {
        device: DeviceTrust::Unverified,
        identity: Identity::Present,
        other_devices: true,
        recovery: RecoveryStatus::NeedsKey,
        ..Security::default()
    }
}

/// Verified, but the signing keys did not come.
fn without_keys() -> Security {
    Security {
        device: DeviceTrust::Verified,
        signing_keys: false,
        master_key: false,
        ..unverified()
    }
}

fn popup_kind(app: &App) -> Option<PopupKind> {
    match &app.modal {
        Some(Modal::Verify(popup)) => Some(popup.kind),
        _ => None,
    }
}

fn set_up_popup(app: &App) -> &VerifyPopup {
    match &app.modal {
        Some(Modal::Verify(popup)) if popup.kind == PopupKind::SetUp => popup,
        other => panic!("not the set-up popup: {other:?}"),
    }
}

/// The words of the open popup, without its frame: one space between two of them.
fn words(screen: &str) -> String {
    let bar = |c: char| "│╭╮╰╯─\"".contains(c);
    let parts = screen.lines().map(|line| {
        let line = line.trim_matches(bar);
        // What is behind it shows left and right of it, where there is room.
        line.split('│')
            .max_by_key(|part| part.trim().chars().count())
            .unwrap_or_default()
    });
    let parts: Vec<&str> = parts.flat_map(str::split_whitespace).collect();
    parts.join(" ")
}
