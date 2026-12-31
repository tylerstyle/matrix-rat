//! What the tests of the archive and of the summary share: an app with an open room whose worker is
//! the test, and what stands in the popup. The tests here are about both.

mod way_out;
mod why;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::catchup::Outcome;
use crate::input::{InputEvent, KeyEvent};
use crate::matrix::{MatrixHandle, UnreadText};
use crate::model::{Room, RoomKind};
use crate::ui;

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn app() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let mut other = Room::new("!b:example.org", "Beta", RoomKind::Room);
    other.unread = 3;
    app.rooms = vec![
        Room::new("!a:example.org", "Alpha Plans", RoomKind::Room),
        other,
    ];
    app.active = 0;
    app.focus = Pane::Timeline;
    app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
    (app, commands)
}

pub(super) fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        out.push(command.describe());
    }
    out
}

pub(super) fn screen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

/// The screen without the line breaks a narrow popup puts into its sentences.
pub(super) fn flat(screen: &str) -> String {
    screen
        .lines()
        .map(|line| line.trim_matches(|c: char| c == '"' || c == '│' || c.is_whitespace()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A summary command that is never started: `sh` is on every machine the tests
/// run on, and only looked up.
pub(super) fn with_command(app: &mut App) {
    app.collect
        .set_summary_setting("/bin/sh -c 'never run'", app.probes.as_ref());
    assert!(app.summary_command().is_ok());
}

pub(super) fn archive_stage(app: &App) -> &ArchiveStage {
    match &app.modal {
        Some(Modal::Collect(Popup::Archive(popup))) => &popup.stage,
        other => panic!("no archive popup: {other:?}"),
    }
}

pub(super) fn catch_up_stage(app: &App) -> &CatchUpStage {
    match &app.modal {
        Some(Modal::Collect(Popup::CatchUp(popup))) => &popup.stage,
        other => panic!("no catch-up popup: {other:?}"),
    }
}

/// The cursor of the room list on the room that is not open.
pub(super) fn to_beta(app: &mut App) {
    app.focus = Pane::Sidebar;
    let at = app
        .visible_rooms()
        .iter()
        .position(|index| app.rooms[*index].id == "!b:example.org")
        .unwrap();
    app.sidebar.cursor = at;
}

/// Opens the catch-up of the unread room under the cursor.
pub(super) fn catching_up() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    to_beta(&mut app);
    app.perform(Action::CatchUp);
    assert_eq!(
        asked(&mut commands),
        ["Collect(Unread(request 1, !b:example.org, from: false))"]
    );
    (app, commands)
}

pub(super) fn unread(app: &mut App, request: u64, messages: usize, cut: bool) {
    unread_of(app, request, messages, cut, true);
}

pub(super) fn unread_of(app: &mut App, request: u64, messages: usize, cut: bool, known: bool) {
    app.on_matrix(crate::matrix::MatrixEvent::Collect(CollectEvent::Unread {
        request,
        result: Ok(UnreadText {
            text: "[2026-11-20 14:03] Ann: the secret plan\n".repeat(messages),
            messages,
            cut,
            known,
            stopped: None,
        }),
    }));
}

#[test]
fn an_invitation_and_the_demo_have_nothing_to_archive_or_catch_up_on() {
    let (mut app, mut commands) = app();
    with_command(&mut app);
    app.rooms[0].kind = RoomKind::Invite;
    app.perform(Action::ArchiveRoom);
    app.perform(Action::CatchUp);
    assert!(app.modal.is_none());
    assert!(asked(&mut commands).is_empty());

    let mut demo = App::demo();
    with_command(&mut demo);
    demo.perform(Action::ArchiveRoom);
    assert!(demo.modal.is_none());
    assert_eq!(demo.toast.clone().unwrap().0, "Not connected to an account");
}

#[test]
fn the_debug_output_of_the_popups_and_the_state_holds_nothing_private() {
    let (mut app, _commands) = catching_up();
    app.collect.summary_setting = "/home/alice/bin/summarise --key=hunter2".to_owned();
    app.collect.command = Ok(catchup::Command::for_test(
        "/home/alice/bin/summarise".into(),
        vec!["--key=hunter2".to_owned()],
    ));
    unread(&mut app, 1, 1, false);
    let mut shown = vec![format!("{app:?}")];
    let request = app.take_summary_start();
    if let Some(request) = &request {
        shown.push(format!("{request:?}"));
        app.on_summary(catchup::Done {
            id: request.id,
            outcome: Outcome::Summary("the hushed summary".to_owned()),
        });
    }
    shown.push(format!("{app:?}"));
    app.modal = None;
    app.focus = Pane::Timeline;
    app.perform(Action::ArchiveRoom);
    shown.push(format!("{app:?}"));
    let all = shown.join("\n");
    assert!(
        all.contains("Collect(CatchUp(") && all.contains("Collect(Archive("),
        "{all}"
    );
    for private in [
        "alice",
        "hunter2",
        "hushed",
        "secret plan",
        "Beta",
        "Alpha",
        "never-written",
        "example.org",
    ] {
        assert!(!all.contains(private), "{private} in {all}");
    }
}
