//! The user leaves while something is recorded or waits to be sent: for another chat, out of the
//! app, or because the session ends. Nothing goes to the wrong chat, and nothing is thrown away
//! unasked.

use std::time::Duration;

use super::{Bin, done, key, mouse, offered, recording, screen, toast, told};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::voice::VoiceNote;
use crate::audio::record::RecordControl;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use crate::matrix::MatrixEvent;
use crate::modal::Modal;
use crate::time::given::GivenClock;
use crate::ui::Mic;
use crate::ui::hit::{HitId, InputTarget};
use crate::verify::GUARD;

#[test]
fn leaving_the_chat_losing_the_window_and_suspending_end_it_and_keep_it() {
    let dir = Bin::new("leave", &[]);
    type Way = fn(&mut App);
    let ways: [(&str, Way); 4] = [
        ("another room", |app| app.open_room(1)),
        ("the window", |app| app.on_event(InputEvent::FocusLost)),
        ("suspend", |app| app.perform(Action::Suspend)),
        ("a tick elsewhere", |app| {
            app.active = 1;
            app.on_tick();
        }),
    ];
    for (name, way) in ways {
        let mut app = offered();
        let origin = app.attach_scope().unwrap();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        way(&mut app);
        assert_eq!(told(&mut request), Some(RecordControl::Stop), "{name}");
        // The note waits where it was begun, also when that is not open now.
        let path = done(&mut app, &dir, 3);
        assert!(path.exists(), "{name}");
        assert_eq!(app.attach.files(Some(&origin)).len(), 1, "{name}");
        if app.attach_scope().as_ref() != Some(&origin) {
            assert!(app.attachments().is_empty(), "{name}");
            assert_eq!(
                toast(&app),
                "Recorded: it waits in the chat it was begun in",
                "{name}"
            );
        }
    }
}

#[test]
fn logging_out_gives_a_recording_up_and_removes_the_notes_that_wait() {
    let dir = Bin::new("logout", &[]);
    let mut app = offered();
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let path = done(&mut app, &dir, 3);
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.reset_session();
    assert_eq!(told(&mut request), Some(RecordControl::Cancel));
    assert_eq!(app.mic_button(), Mic::Idle);
    assert!(!path.exists());
    // What its task still brings finds no session to wait in.
    let late = done(&mut app, &dir, 3);
    assert!(!late.exists());
}

/// It is given up only after a question that names it: while it is recorded and while it waits,
/// in the open chat and in another.
#[test]
fn the_question_before_a_logout_names_a_voice_message_that_is_not_sent() {
    let dir = Bin::new("logout-asks", &[]);
    let mut app = offered();
    assert_eq!(app.logout_losses(), None);
    let origin = app.active;
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let mut said = vec![("recorded here", app.logout_losses())];
    app.open_room(origin + 1);
    said.push(("being saved, for another chat", app.logout_losses()));
    done(&mut app, &dir, 3);
    said.push(("waits in another chat", app.logout_losses()));
    app.open_room(origin);
    said.push(("waits here", app.logout_losses()));
    let words = "1 voice message is not sent yet: logging out drops it.";
    let silent = said
        .iter()
        .filter(|(_, said)| said.as_deref() != Some(words));
    assert_eq!(silent.collect::<Vec<_>>(), Vec::<&(&str, _)>::new());
    let short = app.logout_losses_in_short();
    assert_eq!(short.as_deref(), Some("Lost: 1 unsent voice message"));
}

/// Quitting throws away a voice message recorded here and not sent (its file
/// goes at the next start), and one being recorded: the first Quit says so and
/// waits, a second one within a few seconds goes ahead. Before, Quit left at once.
#[test]
fn quitting_with_a_voice_message_not_sent_asks_first() {
    let dir = Bin::new("quit", &[]);
    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::Quit);
    assert!(app.should_quit(), "nothing recorded: Quit goes at once");

    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    assert!(app.voice_at_stake() && app.reload_held());
    app.perform(Action::Quit);
    assert!(!app.should_quit());
    assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));

    let _path = done(&mut app, &dir, 12);
    assert_eq!(app.attachments().len(), 1);
    app.quitting.was_long_ago();
    app.perform(Action::Quit);
    assert!(!app.should_quit());
    assert_eq!(
        toast(&app),
        "A voice message is not sent yet. Quit again to leave anyway: it would be lost."
    );
    app.perform(Action::Quit);
    assert!(app.should_quit(), "asked twice: it goes");
}

/// The question named a voice message, and that one is gone before the user quits again: the one
/// being recorded now is another, and nobody was asked about it.
#[test]
fn a_recording_in_place_of_the_one_that_was_named_is_asked_about() {
    let dir = Bin::new("quit-other", &[]);
    let clock = GivenClock::start();
    type Goes = fn(&mut App);
    let ways: [(&str, bool, Goes); 2] = [
        ("one that waited, taken out", true, |app| {
            app.remove_attachment(0);
            assert!(app.attachments().is_empty());
        }),
        ("one being recorded, given up", false, |app| {
            assert!(app.cancel_recording());
        }),
    ];
    for (what, waits, goes) in ways {
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        if waits {
            done(&mut app, &dir, 12);
        }
        app.perform(Action::Quit);
        assert!(!app.should_quit(), "{what}");
        goes(&mut app);
        clock.pass(GUARD);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        app.toast = None;
        app.perform(Action::Quit);
        assert!(!app.should_quit(), "{what}");
        assert!(
            toast(&app).starts_with("A voice message is being recorded. Quit again"),
            "{what}: {}",
            toast(&app)
        );
        clock.pass(GUARD);
        app.perform(Action::Quit);
        assert!(app.should_quit(), "{what}");
    }
}

#[test]
fn ctrl_q_that_is_held_down_does_not_throw_a_voice_message_away() {
    crate::app::again::ctrl_q_that_is_held_down_does_not_quit(|| {
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        app
    });
}

/// The session ends right after Ctrl-Q asked for another one: held down, it is still the
/// press that asked, on the login form too. Pressed again there, it quits.
#[test]
fn ctrl_q_that_is_held_down_as_the_session_ends_does_not_quit_at_the_login() {
    let clock = GivenClock::start();
    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let quit = InputEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    app.on_event(quit.clone());
    assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    clock.pass(GUARD / 2);
    app.on_event(quit.clone());
    assert!(!app.should_quit(), "nobody pressed it again");
    clock.pass(GUARD * 2);
    app.on_event(quit);
    assert!(app.should_quit(), "nothing is lost any more");
}

/// The same for the second one of a double click, whose first one asked in a notice: it
/// does nothing on the login form that opened meanwhile. The next click does.
#[test]
fn a_double_click_as_the_session_ends_does_nothing_at_the_login() {
    let clock = GivenClock::start();
    let focus = |app: &App| match &app.modal {
        Some(Modal::Login(form)) => form.focus,
        _ => panic!("no login form"),
    };
    let mut login = offered();
    login.on_matrix(MatrixEvent::NeedLogin { reason: None });
    screen(&mut login, 80);
    let field = login
        .hits
        .rect_of(HitId::InputLabel(InputTarget::Login(2)))
        .unwrap();
    assert_ne!(focus(&login), 2);

    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    screen(&mut app, 80);
    let click = mouse(MouseEventKind::Down(MouseButton::Left), field.x, field.y);
    app.on_event(click.clone());
    app.perform(Action::Quit);
    assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    screen(&mut app, 80);
    assert_eq!(
        app.hits.rect_of(HitId::InputLabel(InputTarget::Login(2))),
        Some(field)
    );
    let before = focus(&app);
    clock.pass(GUARD / 2);
    app.on_event(click.clone());
    assert_eq!(focus(&app), before);
    clock.pass(GUARD);
    app.on_event(click);
    assert_eq!(focus(&app), 2);
}

/// "Quit again" was asked about the recording of the session that ended: for the next
/// one's the first Quit asks anew, however soon it comes.
#[test]
fn a_question_before_leaving_is_not_answered_for_the_next_session() {
    use crate::matrix::MatrixEvent;
    let session = || {
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let request = recording(&mut app);
        (app, request)
    };
    let next_session = |app: &mut App| {
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.modal = None;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@other:example.org".into(),
        });
        app.rooms = App::demo().rooms;
        app.set_focus(Pane::Composer);
    };
    let (mut app, _request) = session();
    app.perform(Action::Quit);
    assert!(!app.should_quit(), "asked");
    next_session(&mut app);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    app.perform(Action::Quit);
    assert!(!app.should_quit());
    assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));

    // Nor does "leave anyway" hold for a recording that waits there without one having
    // been begun (that takes it back).
    let (mut app, _request) = session();
    assert!(app.voice_holds_leaving());
    assert!(!app.voice_holds_leaving());
    assert!(!app.voice_at_stake(), "chosen");
    next_session(&mut app);
    let note = VoiceNote::from_bytes(b"OggS".to_vec(), Duration::from_secs(3), vec![100]);
    app.attach.voices.push(note);
    assert!(app.voice_at_stake());
}

/// Loading the browser's page again (an update another tab started, or the
/// page closed) loses a voice message waiting to be sent: the page holds the reload
/// and asks before it goes, as it does for a send on its way. Before, only sends and
/// a recovery key held it.
#[test]
fn a_voice_message_not_sent_holds_a_reload_of_the_page() {
    let dir = Bin::new("reload", &[]);
    let mut app = offered();
    app.set_focus(Pane::Composer);
    assert!(!app.reload_held());
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let _path = done(&mut app, &dir, 3);
    assert!(app.reload_held() && !app.sends_out());
    assert_eq!(
        app.reload_loses(),
        crate::app::ReloadLoses {
            files: true,
            ..Default::default()
        }
    );
    // Taken off the composer: nothing to lose any more.
    app.remove_attachment(0);
    assert!(!app.reload_held());

    // The Reload pill asks first; asked twice, the update goes ahead and the page
    // no longer holds it.
    let mut app = offered();
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let _path = done(&mut app, &dir, 3);
    // Recorded as in a terminal (the fake programs), then looked at as a page.
    app.set_platform(crate::platform::Platform::Browser);
    app.set_update_banner(crate::app::UpdateBanner::Offer);
    app.perform(Action::ApplyUpdate);
    assert!(app.take_os_requests().is_empty());
    assert_eq!(
        toast(&app),
        "A voice message is not sent yet. Reload again to leave anyway: it would be lost."
    );
    assert!(app.reload_held());
    app.perform(Action::ApplyUpdate);
    assert_eq!(app.take_os_requests(), [crate::app::OsRequest::ApplyUpdate]);
    assert!(!app.reload_held());
}

#[test]
fn logging_out_during_a_send_suppresses_a_late_failure_toast() {
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::model::{Room, RoomKind};
    let dir = Bin::new("logout-send", &[]);
    let mut app = offered();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms = vec![Room::new("!alpha", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.set_focus(Pane::Composer);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    let path = done(&mut app, &dir, 4);
    app.on_event(key(KeyCode::Enter));
    let send = app.attach.last_send();
    assert!(path.exists());

    app.reset_session();
    assert!(!path.exists());
    assert_eq!(toast(&app), "");
    app.on_matrix(MatrixEvent::FilesNotSent {
        send,
        reason: "The voice message does not exist".to_owned(),
    });
    assert_eq!(toast(&app), "");
}

#[test]
fn thread_transitions_stop_a_recording_at_once() {
    let dir = Bin::new("thread", &[]);
    let mut app = offered();
    let room_scope = app.attach_scope().unwrap();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);

    // Opening a thread stops the room's recording immediately (before any tick).
    let msg_idx = app
        .messages()
        .iter()
        .position(|m| matches!(m.kind, crate::model::MsgKind::Text))
        .unwrap();
    app.open_thread(msg_idx);
    assert!(app.thread_open());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    let path1 = done(&mut app, &dir, 3);
    assert!(path1.exists());
    assert_eq!(app.attach.files(Some(&room_scope)).len(), 1);
    assert!(app.attachments().is_empty());

    // Closing the thread stops a thread recording immediately.
    let thread_scope = app.attach_scope().unwrap();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.close_thread();
    assert!(!app.thread_open());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    let path2 = done(&mut app, &dir, 4);
    assert!(path2.exists());
    assert_eq!(app.attach.files(Some(&thread_scope)).len(), 1);

    // Jumping into a thread stops the room's recording immediately.
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.enter_thread_from_jump("$root".to_owned());
    assert!(app.thread_open());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
}

#[test]
fn a_vanishing_room_cancels_its_recording_at_once() {
    use crate::matrix::{RoomCategory, RoomSummary};

    let dir = Bin::new("vanish", &[]);
    let mut app = offered();
    let kept_id = app.rooms[1].id.clone();
    let kept_name = app.rooms[1].name.clone();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);

    app.apply_rooms(vec![RoomSummary {
        id: kept_id,
        name: kept_name,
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
        encrypted: false,
        call_participants: 0,
        lineage: Default::default(),
    }]);
    assert_eq!(told(&mut request), Some(RecordControl::Cancel));
    assert_eq!(app.mic_button(), Mic::Idle);
    assert_eq!(
        toast(&app),
        "That room is gone: the recording was discarded"
    );
    let late = done(&mut app, &dir, 3);
    assert!(!late.exists());
}

/// Demo room `index` as the worker lists it, with `lineage`.
fn as_listed(
    app: &App,
    index: usize,
    lineage: crate::replaced::Lineage,
) -> crate::matrix::RoomSummary {
    crate::matrix::RoomSummary {
        id: app.rooms[index].id.clone(),
        name: app.rooms[index].name.clone(),
        category: crate::matrix::RoomCategory::Room,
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
        encrypted: false,
        call_participants: 0,
        lineage,
    }
}

/// The list the worker sends once demo room 1, joined, continues demo room 0.
fn replaced_list(app: &App) -> Vec<crate::matrix::RoomSummary> {
    use crate::replaced::Lineage;

    let old = Lineage {
        tombstoned: true,
        successor: Some(app.rooms[1].id.clone()),
        ..Lineage::default()
    };
    let new = Lineage {
        predecessor: Some(app.rooms[0].id.clone()),
        ..Lineage::default()
    };
    vec![as_listed(app, 0, old), as_listed(app, 1, new)]
}

/// A voice message is never lost to a room's replacement: the old room stays listed
/// while one is recorded for it, while it waits there and while it is being sent;
/// once it is sent, the old room leaves the list.
#[test]
fn a_replaced_room_stays_listed_until_its_voice_message_is_sent() {
    use crate::matrix::{MatrixEvent, MatrixHandle};

    let dir = Bin::new("replaced-sent", &[]);
    let mut app = offered();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let (old_id, new_id) = (app.rooms[0].id.clone(), app.rooms[1].id.clone());
    let origin = app.attach_scope().unwrap();
    let list = replaced_list(&app);
    let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    // The new room opened while it records: told to stop, and nothing discarded.
    app.open_room(1);
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    app.apply_rooms(list.clone());
    app.on_tick();
    assert!(at(&app, &old_id).is_some());
    assert_eq!(told(&mut request), None);
    assert!(app.recording_in(&old_id));
    // Saved: it waits in the old room, which stays.
    let path = done(&mut app, &dir, 3);
    assert!(path.exists());
    assert_eq!(app.attach.files(Some(&origin)).len(), 1);
    app.apply_rooms(list.clone());
    app.on_tick();
    let old = at(&app, &old_id).expect("listed while it waits");
    // Sent from there, the new room opened again: listed until the worker has it.
    app.open_room(old);
    app.set_focus(Pane::Composer);
    app.on_event(key(KeyCode::Enter));
    let send = app.attach.last_send();
    assert!(app.attach.files(Some(&origin)).is_empty());
    let new = at(&app, &new_id).unwrap();
    app.open_room(new);
    app.on_tick();
    app.apply_rooms(list);
    assert!(at(&app, &old_id).is_some());
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert!(at(&app, &old_id).is_none());
    assert!(app.is_left_out(&old_id));
}

/// A voice message for a replaced room that ends without being sent (the recording
/// given up, or the message saved and then removed) lets the old room leave the list
/// once another room is open.
#[test]
fn a_replaced_room_leaves_the_list_once_its_voice_message_is_discarded() {
    let dir = Bin::new("replaced-discarded", &[]);
    let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);

    // The recording given up while the new room is open.
    let mut app = offered();
    let old_id = app.rooms[0].id.clone();
    let list = replaced_list(&app);
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.open_room(1);
    app.apply_rooms(list.clone());
    assert!(at(&app, &old_id).is_some());
    assert_eq!(told(&mut request), Some(RecordControl::Stop));
    assert!(app.cancel_recording());
    app.on_tick();
    assert!(at(&app, &old_id).is_none());

    // Saved, then removed from the old room before another room is opened.
    let mut app = offered();
    let (old_id, new_id) = (app.rooms[0].id.clone(), app.rooms[1].id.clone());
    let list = replaced_list(&app);
    app.perform(Action::RecordVoice);
    let _request = recording(&mut app);
    app.open_room(1);
    let path = done(&mut app, &dir, 3);
    assert!(path.exists());
    app.apply_rooms(list);
    let old = at(&app, &old_id).expect("listed while it waits");
    app.open_room(old);
    app.remove_attachment(0);
    assert!(app.attachments().is_empty());
    let new = at(&app, &new_id).unwrap();
    app.open_room(new);
    app.on_tick();
    assert!(at(&app, &old_id).is_none());
    assert!(!path.exists());
}

/// A room left out as replaced that then goes from the worker's list altogether (it
/// was left elsewhere) ends a recording still aimed at it.
#[test]
fn a_left_out_room_that_goes_cancels_a_recording_still_aimed_at_it() {
    let dir = Bin::new("replaced-gone", &[]);
    let mut app = offered();
    let gone_id = app.rooms[0].id.clone();
    app.perform(Action::RecordVoice);
    let mut request = recording(&mut app);
    app.left_out_for_test(&gone_id);
    let list = vec![as_listed(&app, 0, Default::default())];
    app.apply_rooms(list);
    assert_eq!(told(&mut request), Some(RecordControl::Cancel));
    assert_eq!(
        toast(&app),
        "That room is gone: the recording was discarded"
    );
    let late = done(&mut app, &dir, 3);
    assert!(!late.exists());
}
