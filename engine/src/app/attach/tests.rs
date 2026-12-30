mod on_their_way;
mod taken_back;

use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::app::ComposeMode;
use crate::format::Outgoing;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
use crate::model::{ItemRef, Message, Room, RoomKind};
use crate::time::given::GivenClock;
use crate::upload::tests::Scratch;

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

pub(super) fn remote(id: &str, body: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "ann".to_owned(),
        body: body.to_owned(),
        ..Message::default()
    }
}

/// Connected, with two rooms, the first one open.
pub(super) fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let mut alpha = Room::new("!a", "Alpha", RoomKind::Room);
    alpha.messages = vec![remote("one", "first"), remote("two", "second")];
    app.rooms = vec![alpha, Room::new("!b", "Beta", RoomKind::Room)];
    app.active = 0;
    (app, commands)
}

type Sent = (String, Vec<PathBuf>, Option<Outgoing>, Option<String>);

/// The file commands sent so far; anything else sent is forgotten.
pub(super) fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<Sent> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        // From a thread the command arrives wrapped; one test looks at that itself.
        let command = match command {
            MatrixCmd::InThread { command, .. } => *command,
            command => command,
        };
        if let MatrixCmd::SendFiles {
            room_id,
            files,
            caption,
            reply_to,
            ..
        } = command
        {
            let files = files
                .into_iter()
                .map(|file| file.source.path().expect("a file on disk").to_owned())
                .collect();
            seen.push((room_id, files, caption, reply_to));
        }
    }
    seen
}

pub(super) fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

pub(super) fn paths(app: &App) -> Vec<PathBuf> {
    app.attachments()
        .iter()
        .map(|file| file.path().expect("a file on disk").to_owned())
        .collect()
}

pub(super) fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

pub(super) fn find(screen: &str, needle: &str) -> (u16, u16) {
    for (row, line) in screen.lines().enumerate() {
        // Each row is printed in quotes; columns are counted in cells.
        if let Some(at) = line.find(needle) {
            let column = crate::text::width(&line[..at]) - 1;
            return (column as u16, row as u16);
        }
    }
    panic!("{needle:?} is not on the screen:\n{screen}");
}

pub(super) fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn chips_on_screen() {
    let mut app = App::demo();
    let room = app.rooms[0].id.clone();
    let file = |name: &str, size: u64| Chosen {
        source: Source::Path(PathBuf::from(format!("/nowhere/{name}"))),
        name: name.to_owned(),
        size,
    };
    let room = (room, None);
    app.attach.pending.insert(
        room.clone(),
        vec![
            file("holiday.jpg", 1_234_567),
            file(
                "a rather long file name that will not fit into a narrow window.pdf",
                88,
            ),
        ],
    );
    insta::assert_snapshot!("chips", screen(&mut app, 70, 14));
    app.composer.insert("With a caption");
    app.timeline.selected = Some(1);
    app.compose_mode = ComposeMode::Reply(1);
    app.attach.pending.get_mut(&room).unwrap().extend([
        file("three.txt", 3),
        file("four.txt", 4),
        file("five.txt", 5),
    ]);
    insta::assert_snapshot!("chips_many", screen(&mut app, 70, 16));
    // Nothing breaks when there is no room for them.
    for (width, height) in [(1, 1), (10, 4), (20, 6), (30, 3), (61, 5)] {
        screen(&mut app, width, height);
    }
}

/// Pastes `names`, each made in `scratch`, and sends them with `caption`. The number of
/// the send.
pub(super) fn send_files(app: &mut App, scratch: &Scratch, names: &[&str], caption: &str) -> u64 {
    let pasted: Vec<String> = names
        .iter()
        .map(|name| scratch.file(name, b"hello").display().to_string())
        .collect();
    app.on_event(InputEvent::Paste(pasted.join("\n")));
    type_text(app, caption);
    app.on_event(key(KeyCode::Enter));
    app.attach.last_send()
}

/// The worker's word on the file at `at` of `send`: refused, or in the send queue.
pub(in crate::app) fn told_of(app: &mut App, send: u64, at: usize, refused: Option<&str>) {
    app.on_matrix(MatrixEvent::FileOfSend {
        send,
        at,
        result: match refused {
            None => Ok(number(send, at)),
            Some(reason) => Err(reason.to_owned()),
        },
    });
}

/// What the file at `at` of `send` is in the timeline once it is in the send queue.
fn number(send: u64, at: usize) -> ItemRef {
    ItemRef::Transaction(format!("{send}-{at}"))
}

/// The conversation has the messages it had, and `ours`: each with its number and its text.
fn now_has(app: &mut App, ours: &[(ItemRef, &str)]) {
    let ours = ours.iter().map(|(item, body)| Message {
        id: format!("{body} is here"),
        item: Some(item.clone()),
        body: (*body).to_owned(),
        own: true,
        state: crate::model::SendState::Sending,
        ..Message::default()
    });
    let mut messages = vec![remote("one", "first"), remote("two", "second")];
    messages.extend(ours);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: app.room_id().unwrap(),
        generation: app.generation,
        messages,
        reached_start: true,
        detached: None,
    });
}

/// Time passes, and the app has its beat.
fn passes(app: &mut App, clock: &GivenClock, millis: u64) {
    clock.pass(std::time::Duration::from_millis(millis));
    app.on_tick();
}

/// The texts of the messages behind the first two.
fn behind(app: &App) -> Vec<&str> {
    let messages = app.messages().iter().skip(2);
    messages.map(|message| message.body.as_str()).collect()
}

pub(super) fn names(app: &App) -> Vec<&str> {
    let files = app.attachments().iter();
    files.map(|file| file.name.as_str()).collect()
}

/// The texts sent so far, each with its room; anything else sent is forgotten.
pub(super) fn texts(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, String)> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::Send {
                room_id,
                message: Outgoing::Text { plain, .. },
                ..
            } => Some((room_id, plain)),
            _ => None,
        })
        .collect()
}

/// The stand-ins of the open conversation: what each says of its file, and its label.
pub(super) fn stand_ins(app: &App) -> Vec<(String, String)> {
    app.messages()
        .iter()
        .filter(|message| message.local.is_some())
        .map(|message| (message.body.clone(), message.sending_label()))
        .collect()
}

/// Files that were refused, that wait, are being read or came back after a restart leave
/// their number in the app's `Debug` output, not their names, their caption or the reason.
#[test]
fn the_debug_output_names_no_file_that_was_refused_or_waits() {
    let scratch = Scratch::new("app-turns-debug");
    let (mut app, _commands) = connected();
    let first = send_files(&mut app, &scratch, &["1.txt", "private-a.txt"], "");
    for _ in 2..=6 {
        send_files(&mut app, &scratch, &["private-b.txt"], "private words");
    }
    told_of(&mut app, first, 1, Some("private-a.txt does not exist"));
    let check = |app: &App| {
        // (The rooms' messages and the toast are what is on the screen.)
        for told in [
            format!("{:?}", app.attach),
            format!("{:?}", app.big_uploads),
        ] {
            assert!(!told.contains("private"), "{told}");
        }
    };
    assert!(app.attach.back.is_some());
    check(&app);
    app.on_matrix(MatrixEvent::FilesSent(first));
    assert!(format!("{:?}", app.big_uploads).contains("read_now: 5"));
    check(&app);
    app.return_handed_files_on_restart();
    assert!(format!("{:?}", app.big_uploads).contains("not_lost: 2"));
    check(&app);
}
