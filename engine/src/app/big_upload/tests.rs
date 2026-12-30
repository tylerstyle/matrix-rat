mod captions;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Action;
use crate::app::App;
use crate::files::Picked;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{
    BigUploadCmd, BigUploadState, BigUploadUpdate, MatrixCmd, MatrixEvent, MatrixHandle,
};
use crate::model::{ItemRef, Message, Room, RoomKind, SendState};
use crate::platform::Platform;

pub(super) fn key(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
}

pub(super) fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

/// In the browser, connected, with two rooms (the first encrypted, open).
pub(super) fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.user_id = Some("@me:example.org".into());
    let mut secret = Room::new("!a", "Alpha", RoomKind::Room);
    secret.encrypted = true;
    let mut open = Room::new("!b", "Beta", RoomKind::Room);
    open.encrypted = false;
    app.rooms = vec![secret, open];
    app.active = 0;
    (app, commands)
}

pub(super) fn commands(receiver: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

/// A big file the page holds (its bytes are few: only its kind matters here).
pub(super) fn big(name: &str) -> Picked {
    Picked::Read(Source::Picked(PickedFile::from_bytes(
        name,
        "video/mp4",
        vec![7; 1000],
    )))
}

pub(super) fn small(name: &str) -> Picked {
    Picked::Read(Source::Bytes {
        name: name.to_owned(),
        mime: String::new(),
        data: b"notes".as_slice().into(),
        video: None,
        small: None,
    })
}

/// The starts among `sent`: upload, attempt, room, thread root, caption, reply.
type Start = (u64, u32, String, Option<String>, bool, Option<String>);

pub(super) fn starts(sent: &[MatrixCmd]) -> Vec<Start> {
    sent.iter()
        .filter_map(|command| {
            let (root, command) = match command {
                MatrixCmd::InThread { root, command } => (Some(root.clone()), &**command),
                other => (None, other),
            };
            match command {
                MatrixCmd::BigUpload(BigUploadCmd::Start {
                    upload,
                    attempt,
                    room_id,
                    caption,
                    reply_to,
                    ..
                }) => Some((
                    *upload,
                    *attempt,
                    room_id.clone(),
                    root,
                    caption.is_some(),
                    reply_to.clone(),
                )),
                _ => None,
            }
        })
        .collect()
}

pub(super) fn cancels(sent: &[MatrixCmd]) -> Vec<u64> {
    sent.iter()
        .filter_map(|command| match command {
            MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }) => Some(*upload),
            _ => None,
        })
        .collect()
}

pub(super) fn update(upload: u64, attempt: u32, state: BigUploadState) -> MatrixEvent {
    MatrixEvent::BigUpload(BigUploadUpdate {
        upload,
        attempt,
        state,
    })
}

/// The stand-in shown for `upload`, if it is shown.
pub(super) fn stand_in(app: &App, upload: u64) -> Option<&Message> {
    app.messages().iter().find(|message| {
        message
            .local
            .is_some_and(|local| !local.waiting && !local.reading && local.id == upload)
    })
}

/// The `"◌ waiting"` stand-in shown for a deferred in-memory file, if it is shown.
pub(super) fn waiting_stand_in(app: &App, id: u64) -> Option<&Message> {
    app.messages().iter().find(|message| {
        message
            .local
            .is_some_and(|local| local.waiting && local.id == id)
    })
}

pub(super) fn label(app: &App, upload: u64) -> String {
    let message = stand_in(app, upload).expect("its stand-in");
    match message.state {
        SendState::Failed => message.failed_label(),
        SendState::Sending | SendState::Sent => message.sending_label(),
    }
}

pub(super) fn timeline(app: &mut App, messages: Vec<Message>) {
    let generation = app.generation;
    let room_id = app.room_id().unwrap();
    app.on_matrix(MatrixEvent::Timeline {
        room_id,
        generation,
        messages,
        reached_start: true,
        detached: None,
    });
}

pub(super) fn remote(id: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "ann".to_owned(),
        body: "hello".to_owned(),
        ..Message::default()
    }
}

/// The `SendFiles` among `sent`: its number.
pub(super) fn file_sends(sent: &[MatrixCmd]) -> Vec<u64> {
    sent.iter()
        .filter_map(|command| match command {
            MatrixCmd::SendFiles { send, .. } => Some(*send),
            _ => None,
        })
        .collect()
}

/// Alpha replaced by Beta, which is joined: Alpha is left out of the list unless it
/// is open or something keeps it.
fn replaced() -> MatrixEvent {
    use crate::matrix::{RoomCategory, RoomSummary};
    use crate::replaced::Lineage;

    let summary = |id: &str, name: &str, encrypted: bool, lineage: Lineage| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted,
        call_participants: 0,
        lineage,
    };
    MatrixEvent::Rooms(vec![
        summary(
            "!a",
            "Alpha",
            true,
            Lineage {
                tombstoned: true,
                successor: Some("!b".to_owned()),
                ..Lineage::default()
            },
        ),
        summary(
            "!b",
            "Beta",
            false,
            Lineage {
                predecessor: Some("!a".to_owned()),
                ..Lineage::default()
            },
        ),
    ])
}

fn listed(app: &App, room_id: &str) -> bool {
    app.rooms.iter().any(|room| room.id == room_id)
}

pub(super) fn open(app: &mut App, room_id: &str) {
    let at = app.rooms.iter().position(|room| room.id == room_id);
    app.show_room(at.expect("listed"));
}

/// A replaced room stays listed while a big upload is on its way there or waits to
/// be tried again, also with another room open: its bar leads there, and a failure
/// is kept to be tried again. Once it is sent, the room leaves the list.
#[test]
fn a_replaced_room_stays_listed_while_its_big_upload_runs_or_waits() {
    let (mut app, mut receiver) = connected();
    app.on_matrix(replaced());
    assert_eq!(app.room_id().as_deref(), Some("!a"));
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    assert_eq!(starts(&commands(&mut receiver)).len(), 1);
    open(&mut app, "!b");
    app.on_tick();
    app.on_matrix(replaced());
    assert!(listed(&app, "!a"), "left out while it uploads");
    assert!(matches!(app.upload_progress(), Some((_, Some(_)))));

    // It fails with another room open: kept, to be tried again.
    app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
    app.on_tick();
    app.on_matrix(replaced());
    assert!(listed(&app, "!a"), "left out with a failed upload");
    assert!(format!("{:?}", app.big_uploads).contains("phase: Failed"));
    assert!(!toast(&app).contains("was not sent"), "{}", toast(&app));

    // Tried again from there; sent with another room open, the room goes.
    open(&mut app, "!a");
    timeline(&mut app, vec![remote("one")]);
    app.timeline.selected = Some(app.messages().len() - 1);
    app.perform(Action::Reply);
    assert_eq!(starts(&commands(&mut receiver))[0].1, 2);
    open(&mut app, "!b");
    app.on_tick();
    assert!(listed(&app, "!a"));
    app.on_matrix(update(1, 2, BigUploadState::Sent));
    assert!(!listed(&app, "!a"), "listed once sent");
    assert!(app.is_left_out("!a"));
}

/// A replaced room's failed big upload discarded, or a running one cancelled (its
/// answer not in yet), keeps it listed no longer once another room is open.
#[test]
fn a_replaced_room_leaves_the_list_once_its_big_upload_is_discarded_or_cancelled() {
    for cancel in [false, true] {
        let (mut app, mut receiver) = connected();
        app.on_matrix(replaced());
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        if !cancel {
            app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
        }
        app.timeline.selected = Some(app.messages().len() - 1);
        app.perform(Action::Delete);
        assert_eq!(cancels(&commands(&mut receiver)), [1]);
        assert!(stand_in(&app, 1).is_none());
        open(&mut app, "!b");
        app.on_tick();
        assert!(!listed(&app, "!a"), "cancel: {cancel}");
    }
}

/// Logging out forgets the uploads (the worker stops them); an answer from before
/// is never taken for one of the next session.
#[test]
fn a_logout_forgets_the_uploads_and_their_late_answers() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("film.mp4")]);
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.reset_session();
    assert!(!app.big_uploads.running());
    app.on_matrix(update(1, 1, BigUploadState::Failed("late".into())));
    assert!(!app.big_uploads.running());
    assert_eq!(app.big_uploads.next, 1, "numbers are not used again");
}

/// Nothing of the user's in the app's `Debug`: no name, no caption, no room.
#[test]
fn big_uploads_print_nothing_private() {
    let (mut app, mut receiver) = connected();
    app.on_files(vec![big("secret-holiday.mp4")]);
    type_text(&mut app, "secret caption");
    key(&mut app, KeyCode::Enter);
    commands(&mut receiver);
    app.on_matrix(update(1, 1, BigUploadState::Failed("secret reason".into())));
    let shown = format!("{:?}", app.big_uploads);
    assert!(
        !shown.contains("secret") && !shown.contains("!a"),
        "{shown}"
    );
    assert!(shown.contains("Failed"), "{shown}");
}

/// What the worker is asked to note as waiting (a number and a name) and to forget
/// again (a number), among `sent`.
pub(super) fn waiting_notes(sent: &[MatrixCmd]) -> Vec<(u64, Option<String>)> {
    sent.iter()
        .flat_map(|command| match command {
            MatrixCmd::BigUpload(BigUploadCmd::Waiting { files, .. }) => files
                .iter()
                .map(|file| (file.upload, Some(file.name.clone())))
                .collect(),
            MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }) => {
                uploads.iter().map(|upload| (*upload, None)).collect()
            }
            _ => Vec::new(),
        })
        .collect()
}
