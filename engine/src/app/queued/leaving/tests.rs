use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Action;
use crate::app::attach::Scope;
use crate::app::question::About;
use crate::app::voice::VoiceNote;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Confirm, InfoRow, confirm_keys};
use crate::matrix::{ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, RoomDetails};
use crate::model::{Message, Room, RoomKind, SendState};
use crate::time::given::GivenClock;
use crate::upload::Chosen;
use crate::verify::GUARD;

const KEYS: &str = "Enter again to leave, Esc to stay";
const NOTHING: &str = "Enter again to leave, Esc to stay · this device forgets the room";

/// The app with an account, one of whose rooms is open, and nothing is on its way there.
fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::demo();
    let room = |room: &Room| room.kind == RoomKind::Room;
    let index = app.rooms.iter().position(room).unwrap();
    app.perform(Action::OpenRoom(index));
    app.is_demo = false;
    app.matrix = Some(handle);
    app.user_id = Some("@alice:example.org".to_owned());
    (app, commands)
}

fn open_room(app: &App) -> String {
    app.open_room_id().expect("a room is open").to_owned()
}

fn press(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

/// What the worker was asked since the last time: with which number, and about which room.
fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(u64, Option<String>)> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::AskQueued { request, room_id } => Some((request, room_id)),
            _ => None,
        })
        .collect()
}

fn answer(app: &mut App, request: u64, queued: Queued, drafts: Vec<Scope>) {
    app.on_matrix(MatrixEvent::Queued {
        request: Some(request),
        queued,
        drafts,
    });
}

/// Room info of the open room, with the row for leaving selected and all of the window drawn.
/// Returns the number the worker was asked with.
fn opens_info(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    app.modal = None;
    asked(commands);
    app.perform(Action::LeaveRoom);
    let [(request, room)] = &asked(commands)[..] else {
        panic!("not asked once");
    };
    assert_eq!(*room, Some(open_room(app)));
    app.is_seen();
    app.after_a_pause();
    *request
}

/// The question as it is on the screen now, in a window with room for all of it.
fn reads(app: &mut App) -> String {
    app.is_seen();
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    let Some(Modal::RoomInfo(info)) = &app.modal else {
        panic!("Room info is open");
    };
    info.leave_confirm(app.question_loses(), false)
}

/// A file as it waits in the message box.
fn picture() -> Chosen {
    Chosen {
        source: std::path::PathBuf::from("/rat.png").into(),
        name: "rat.png".to_owned(),
        size: 1,
    }
}

fn leaves(commands: &mut UnboundedReceiver<MatrixCmd>) -> bool {
    let mut sent = std::iter::from_fn(|| commands.try_recv().ok());
    sent.any(|command| matches!(command, MatrixCmd::Manage(ManageCmd::Leave { .. })))
}

/// Which messages and how many drafts, in the same words as before a logout; and where nobody
/// knows, that nobody does.
#[test]
fn the_question_before_leaving_names_what_is_lost() {
    let (mut app, mut commands) = connected();
    let room = open_room(&app);
    let request = opens_info(&mut app, &mut commands);
    press(&mut app, KeyCode::Enter);
    // The question does not wait for the answer.
    let none_yet = reads(&mut app);
    assert_eq!(
        none_yet,
        format!("{KEYS} · messages not sent yet may be lost · this device forgets the room")
    );
    answer(&mut app, request, Queued::Nothing, Vec::new());
    assert_eq!(reads(&mut app), NOTHING);
    let threads = |n: usize| -> Vec<Scope> {
        let root = |n: usize| Some(format!("$root{n}"));
        (0..n).map(|n| (room.clone(), root(n))).collect()
    };
    for (queued, drafts, lost) in [
        (Queued::Unknown, 0, "messages not sent yet may be lost"),
        (
            Queued::Unknown,
            1,
            "1 draft and maybe some messages not sent yet are lost",
        ),
        (Queued::Nothing, 1, "1 draft is lost"),
        (Queued::Nothing, 2, "2 drafts are lost"),
        (Queued::Something(1), 0, "1 message not sent yet is lost"),
        (Queued::Something(2), 0, "2 messages not sent yet are lost"),
        (
            Queued::Something(0),
            0,
            "some messages not sent yet are lost",
        ),
        (
            Queued::Something(1),
            1,
            "1 message and 1 draft not sent yet are lost",
        ),
        (
            Queued::Something(3),
            2,
            "3 messages and 2 drafts not sent yet are lost",
        ),
    ] {
        app.ask_queued();
        let request = asked(&mut commands)[0].0;
        answer(&mut app, request, queued, threads(drafts));
        let words = reads(&mut app);
        assert_eq!(
            words,
            format!("{KEYS} · {lost} · this device forgets the room")
        );
        assert_eq!(confirm_keys(&words), KEYS);
    }
}

/// An Enter that was meant for what the question said before does not leave.
#[test]
fn enter_counts_only_once_what_is_lost_could_be_read() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let request = opens_info(&mut app, &mut commands);
    answer(&mut app, request, Queued::Nothing, Vec::new());
    press(&mut app, KeyCode::Enter);
    assert_eq!(reads(&mut app), NOTHING);
    app.ask_queued();
    let request = asked(&mut commands)[0].0;
    answer(&mut app, request, Queued::Something(1), Vec::new());
    press(&mut app, KeyCode::Enter);
    let words = reads(&mut app);
    assert!(words.contains("1 message not sent yet is lost"), "{words}");
    press(&mut app, KeyCode::Enter);
    assert!(!leaves(&mut commands));
    clock.pass(GUARD);
    press(&mut app, KeyCode::Enter);
    assert!(leaves(&mut commands));
}

/// Where the message has gone out meanwhile there is nothing new to read, and the Enter counts.
#[test]
fn where_nothing_is_lost_any_more_the_question_stands_as_it_did() {
    let _clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let request = opens_info(&mut app, &mut commands);
    answer(&mut app, request, Queued::Something(1), Vec::new());
    press(&mut app, KeyCode::Enter);
    let words = reads(&mut app);
    assert!(words.contains("1 message not sent yet is lost"), "{words}");
    app.ask_queued();
    let request = asked(&mut commands)[0].0;
    answer(&mut app, request, Queued::Nothing, Vec::new());
    assert_eq!(reads(&mut app), NOTHING);
    press(&mut app, KeyCode::Enter);
    assert!(leaves(&mut commands));
}

/// What waits may go out while the question stands, and so it is asked again each second; not
/// before anybody asks to leave, nor once they stay.
#[test]
fn it_is_asked_again_while_the_question_stands() {
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let room = open_room(&app);
    let request = opens_info(&mut app, &mut commands);
    answer(&mut app, request, Queued::Something(2), Vec::new());
    let mut again = |app: &mut App| {
        clock.pass(super::super::AGAIN);
        app.on_tick();
        asked(&mut commands)
    };
    assert!(again(&mut app).is_empty());
    press(&mut app, KeyCode::Enter);
    reads(&mut app);
    for _ in 0..3 {
        let asked = again(&mut app);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].1.as_deref(), Some(&*room));
        answer(&mut app, asked[0].0, Queued::Something(1), Vec::new());
        assert!(reads(&mut app).contains("1 message not sent yet is lost"));
    }
    press(&mut app, KeyCode::Esc);
    assert!(again(&mut app).is_empty());
}

/// What the app has itself: files that wait in the message box, a text just handed over, and a
/// message that is not sent, if they are in that room; and there what is in the message box now.
#[test]
fn what_the_app_has_of_the_room_counts_and_of_others_does_not() {
    type Has = fn(&mut App, &str);
    let file: Has = |app, room| {
        let scope = (room.to_owned(), None);
        app.attach.pending.insert(scope, vec![picture()]);
    };
    let message: Has = |app, room| {
        let room = app.rooms.iter_mut().find(|it| it.id == room).unwrap();
        room.messages.push(Message {
            state: SendState::Sending,
            ..Message::default()
        });
    };
    let thread: Has = |app, room| {
        let scope = (room.to_owned(), "$root".to_owned());
        app.threads.drafts.insert(scope, "begun".to_owned());
    };
    for (what, has, lost) in [
        ("a file", file, "1 file not sent yet is lost"),
        ("a message", message, "some messages not sent yet are lost"),
        ("a draft", thread, "1 draft is lost"),
    ] {
        for here in [true, false] {
            let (mut app, mut commands) = connected();
            let open = open_room(&app);
            let other = app.rooms.iter().find(|room| room.id != open);
            let other = other.unwrap().id.clone();
            has(&mut app, if here { &open } else { &other });
            let request = opens_info(&mut app, &mut commands);
            answer(&mut app, request, Queued::Nothing, Vec::new());
            press(&mut app, KeyCode::Enter);
            let words = reads(&mut app);
            match here {
                true => assert!(
                    words.contains(&format!("{KEYS} · {lost} ·")),
                    "{what}: {words}"
                ),
                false => assert_eq!(words, NOTHING, "{what}"),
            }
        }
    }
}

/// The number from the settings is about all rooms, and that of one room is not about another.
#[test]
fn what_was_said_of_other_rooms_does_not_count() {
    let (mut app, mut commands) = connected();
    app.perform(Action::OpenSettings);
    let (request, all) = asked(&mut commands).remove(0);
    assert_eq!(all, None);
    answer(&mut app, request, Queued::Something(5), Vec::new());
    let late = opens_info(&mut app, &mut commands);
    press(&mut app, KeyCode::Enter);
    assert!(reads(&mut app).contains("messages not sent yet may be lost"));
    app.modal = None;
    app.perform(Action::OpenSettings);
    let (request, _) = asked(&mut commands).remove(0);
    answer(&mut app, late, Queued::Something(7), Vec::new());
    assert_eq!(app.unsent(), Queued::Unknown);
    answer(&mut app, request, Queued::Something(5), Vec::new());
    assert_eq!(app.unsent(), Queued::Something(5));
}

/// Nothing was written there. Once the invitation is accepted, the room is one like any other.
#[test]
fn an_invitation_and_a_request_to_join_are_given_up_without_a_word_of_it() {
    for (kind, words) in [
        (RoomKind::Invite, "Enter again to decline, Esc to keep it"),
        (
            RoomKind::Knock,
            "Enter again to withdraw, Esc to keep waiting",
        ),
    ] {
        let (mut app, mut commands) = connected();
        app.perform(Action::OpenSettings);
        let (request, _) = asked(&mut commands).remove(0);
        answer(&mut app, request, Queued::Something(5), Vec::new());
        app.modal = None;
        let index = app.active;
        app.rooms[index].kind = kind;
        app.perform(Action::LeaveRoom);
        app.is_seen();
        app.after_a_pause();
        press(&mut app, KeyCode::Enter);
        assert_eq!(reads(&mut app), words);
        app.on_tick();
        assert!(asked(&mut commands).is_empty());

        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.set_kind(RoomKind::Room);
            info.select(InfoRow::Leave);
        }
        app.is_seen();
        app.set_window_asks(Some(About::Row(Confirm::Leave)));
        // (The five are those of all rooms.)
        let lost = app.leaving_loses();
        assert_eq!(lost.as_deref(), Some("messages not sent yet may be lost"));
        app.on_tick();
        let room = Some(open_room(&app));
        assert_eq!(asked(&mut commands).pop().map(|(_, room)| room), Some(room));
    }
}

/// An invitation, or a request to join, is accepted while its window is open: what was said of the
/// room just before, when the user was in it last, does not stand for it, and it is asked about at
/// once.
#[test]
fn a_room_that_was_just_joined_is_asked_about_anew() {
    let _clock = GivenClock::start();
    for kind in [RoomKind::Invite, RoomKind::Knock] {
        let (mut app, mut commands) = connected();
        let room = open_room(&app);
        let request = opens_info(&mut app, &mut commands);
        answer(&mut app, request, Queued::Nothing, Vec::new());
        app.modal = None;
        let index = app.active;
        app.rooms[index].kind = kind;
        app.perform(Action::LeaveRoom);
        assert!(asked(&mut commands).is_empty());
        app.rooms[index].kind = RoomKind::Room;
        app.open_pending_room();
        let about: Vec<_> = asked(&mut commands)
            .into_iter()
            .map(|(_, room)| room)
            .collect();
        assert_eq!(about, [Some(room)], "{kind:?}");
        let lost = app.leaving_loses();
        assert_eq!(lost.as_deref(), Some("messages not sent yet may be lost"));
    }
}

/// The keys are whole and in their place, whatever is lost, and the row that is pressed stays
/// where it was as the words change.
#[test]
fn the_keys_stay_whole_and_the_row_in_its_place_as_the_words_change() {
    for (name, width, height) in [("wide", 80, 24), ("narrow", 41, 12)] {
        let (mut app, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut draws = |app: &mut App| {
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            terminal.backend().to_string()
        };
        draws(&mut app);
        let room_id = open_room(&app);
        let request = opens_info(&mut app, &mut commands);
        let details = RoomDetails {
            name: "Rats".to_owned(),
            older_rooms: true,
            joined: 1,
            ..RoomDetails::default()
        };
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: room_id.clone(),
            result: Ok(Box::new(details)),
        }));
        if let Some(Modal::RoomInfo(info)) = &mut app.modal {
            info.select(InfoRow::Leave);
        }
        draws(&mut app);
        app.after_a_pause();
        let row = |screen: &str| {
            let at = screen.lines().position(|line| line.contains("Leave room"));
            at.unwrap_or_else(|| panic!("no row to press:\n{screen}"))
        };
        press(&mut app, KeyCode::Enter);
        let mut before = None;
        let in_thread = (room_id.clone(), Some("$root".to_owned()));
        let drafts = vec![(room_id.clone(), None), in_thread];
        for (at, queued, drafts) in [
            ("unknown", None, Vec::new()),
            ("nothing", Some(Queued::Nothing), Vec::new()),
            ("lost", Some(Queued::Something(12)), drafts.clone()),
            ("everything", Some(Queued::Something(12)), drafts),
        ] {
            if at == "everything" {
                let scope = (room_id.clone(), None);
                app.attach.pending.insert(scope.clone(), vec![picture(); 2]);
                let voice = VoiceNote::from_bytes(b"OggS".to_vec(), GUARD, vec![1]);
                app.attach.add_voice(scope, voice, 4);
            }
            if let Some(queued) = queued {
                app.on_matrix(MatrixEvent::Queued {
                    request: app.queued.request.or(Some(request)),
                    queued,
                    drafts,
                });
            }
            let screen = draws(&mut app);
            assert!(screen.contains(KEYS), "{name}, {at}:\n{screen}");
            assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
            let row = row(&screen);
            assert_eq!(*before.get_or_insert(row), row, "{name}, {at}:\n{screen}");
            insta::assert_snapshot!(format!("leaving_{name}_{at}"), screen);
            app.ask_queued();
        }
    }
}
