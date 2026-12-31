//! Leaving a room, declining an invitation and withdrawing a request to join: it is asked first, in
//! words that fit what is left, and the question has to be on screen to be answered.

use super::*;

#[test]
fn leaving_asks_first() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::LeaveRoom);
    sent(&mut commands);
    // Selected, not armed: one Enter only asks.
    assert_eq!(info(&app).current(), Some(InfoRow::Leave));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    find(&screen(&mut app, &mut terminal), "Enter again to leave");
    assert!(sent(&mut commands).is_empty());
    // Esc takes the question back, moving away does too.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.window_asks(), None);
    assert!(sent(&mut commands).is_empty());
    app.on_event(key(KeyCode::Enter));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Leave { room_id }] if room_id == ROOM
    ));
    // A failure stays on screen; success closes the view.
    answer(
        &mut app,
        ManageEvent::Left {
            room_id: ROOM.into(),
            way: WayOut::Leave,
            result: Err("Could not leave: the server could not be reached".into()),
        },
    );
    find(&screen(&mut app, &mut terminal), "could not be reached");
    app.on_event(key(KeyCode::Enter));
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    answer(
        &mut app,
        ManageEvent::Left {
            room_id: ROOM.into(),
            way: WayOut::Leave,
            result: Ok(()),
        },
    );
    assert!(app.modal.is_none());
    assert_eq!(app.toast.as_ref().unwrap().0, "Left Rats");
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::StopInfo]
    ));
    // The list without the room: another one is shown.
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        CHAT,
        "bob",
        RoomCategory::Person,
    )]));
    assert_eq!(app.room().unwrap().id, CHAT);
}

/// A second press at the same place is for the same row.
#[test]
fn the_row_that_asks_stays_in_its_place_where_the_details_did_not_come() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::F(4)));
    let why = "Could not load the details";
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Err(why.into()),
        },
    );
    sent(&mut commands);
    let before = screen(&mut app, &mut terminal);
    find(&before, why);
    let (column, row) = find(&before, "Leave room");
    app.clicks_apart();
    app.on_event(click(column, row));
    let asks = screen(&mut app, &mut terminal);
    find(&asks, "Enter again to leave");
    assert_eq!(find(&asks, "Leave room"), (column, row), "{before}{asks}");
    assert!(!asks.contains("Loading…"), "{asks}");
    // Who does not want to sees again what was told before.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.window_asks(), None);
    find(&screen(&mut app, &mut terminal), why);
}

#[test]
fn the_words_are_of_declining_an_invitation_and_of_withdrawing_a_request_to_join() {
    // What is shown while it is under way, and in the end.
    let gave_up = |way, answered: &dyn Fn(&mut App)| {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary(ROOM, "Rats", RoomCategory::Room),
            summary("!inv:example.org", "Party", RoomCategory::Invite),
            summary("!ask:example.org", "Party", RoomCategory::Knock),
        ]));
        let id = match way {
            WayOut::Decline => "!inv:example.org",
            WayOut::Withdraw => "!ask:example.org",
            WayOut::Leave => ROOM,
        };
        let at = app.rooms.iter().position(|room| room.id == id).unwrap();
        app.perform(Action::OpenRoom(at));
        app.perform(Action::LeaveRoom);
        app.on_event(key(KeyCode::Enter));
        app.is_seen();
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            sent(&mut commands).last(),
            Some(ManageCmd::Leave { room_id }) if room_id == id
        ));
        let busy = info(&app).busy.unwrap();
        answered(&mut app);
        answer(
            &mut app,
            ManageEvent::Left {
                room_id: id.into(),
                way,
                result: Ok(()),
            },
        );
        assert!(app.modal.is_none());
        (busy, app.toast.take().unwrap().0)
    };
    let closes = |app: &mut App| app.on_event(key(KeyCode::Esc));
    // The window was closed, and the list has dropped the room before the answer came.
    let gone = |app: &mut App| {
        app.on_event(key(KeyCode::Esc));
        app.on_matrix(MatrixEvent::Rooms(Vec::new()));
    };
    for (way, busy, named, nameless) in [
        (WayOut::Leave, "Leaving…", "Left Rats", "Left the room"),
        (
            WayOut::Decline,
            "Declining…",
            "Declined Party",
            "Invitation declined",
        ),
        (
            WayOut::Withdraw,
            "Withdrawing…",
            "Join request withdrawn: Party",
            "Join request withdrawn",
        ),
    ] {
        assert_eq!(gave_up(way, &|_| {}), (busy, named.to_owned()));
        assert_eq!(gave_up(way, &closes), (busy, named.to_owned()));
        assert_eq!(gave_up(way, &gone), (busy, nameless.to_owned()));
    }
}

#[test]
fn wording_fits_chats_and_invitations() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Rats", RoomCategory::Room),
        summary(CHAT, "bob", RoomCategory::Person),
        summary("!inv:example.org", "Party", RoomCategory::Invite),
    ]));
    app.perform(Action::OpenRoom(1));
    app.perform(Action::LeaveRoom);
    find(&screen(&mut app, &mut terminal), "Leave this chat");
    app.on_event(key(KeyCode::Esc));
    // The room under the cursor of the room list, not the open one.
    app.perform(Action::Focus(Pane::Sidebar));
    app.perform(Action::SidebarUp);
    app.perform(Action::SidebarUp);
    app.perform(Action::LeaveRoom);
    assert_eq!(info(&app).room_id, "!inv:example.org");
    assert_eq!(info(&app).rows(), [InfoRow::Leave]);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Decline invitation");
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "Enter again to decline");
    app.on_event(key(KeyCode::Enter));
    assert!(
        sent(&mut commands)
            .iter()
            .any(|c| matches!(c, ManageCmd::Leave { room_id } if room_id == "!inv:example.org"))
    );
    // Nobody is invited to an invitation.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Sidebar);
    app.perform(Action::InviteUser);
    assert!(app.modal.is_none());
}

#[test]
fn a_question_that_cannot_be_read_is_not_open() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::LeaveRoom);
    sent(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // Says what else leaving does.
    find(
        &screen(&mut app, &mut terminal),
        "this device forgets the room",
    );
    // Too low and narrow for the question beside its row: withdrawn, so that a second
    // Enter is a first one again.
    let mut small = Terminal::new(TestBackend::new(22, 6)).unwrap();
    screen(&mut app, &mut small);
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    screen(&mut app, &mut small);
    app.on_event(key(KeyCode::Enter));
    screen(&mut app, &mut small);
    assert!(sent(&mut commands).is_empty());
    // As low, but wide enough: it stands on the list.
    let mut low = Terminal::new(TestBackend::new(60, 7)).unwrap();
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut low);
    find(&text, "Enter again to leave, Esc to stay");
    find(&text, "› Leave room");
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // As narrow, but high enough: on more lines.
    let mut narrow = Terminal::new(TestBackend::new(22, 20)).unwrap();
    let text = screen(&mut app, &mut narrow);
    find(&text, "Enter again to");
    find(&text, "leave, Esc to");
    find(&text, "› Leave room");
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // The explanation is what gets cut.
    let mut tight = Terminal::new(TestBackend::new(46, 20)).unwrap();
    let text = screen(&mut app, &mut tight);
    find(&text, "Enter again to leave, Esc to stay");
    assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
    // An error that arrives meanwhile does not push the question off the screen.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Err("This room is not known yet.".into()),
        },
    );
    find(
        &screen(&mut app, &mut tight),
        "Enter again to leave, Esc to stay",
    );
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
}

/// The words in the window of `screen`, whose lines wrap: of each line the longest part.
fn in_the_window(screen: &str) -> String {
    let lines = screen.lines().map(|line| {
        let parts = line.split('│').map(str::trim);
        parts.max_by_key(|part| part.chars().count()).unwrap_or("")
    });
    let words: Vec<&str> = lines.flat_map(str::split_whitespace).collect();
    words.join(" ")
}

/// `/leave` asks before the room's details are there: an Enter that answers that does not
/// leave older versions of which nothing was said.
#[test]
fn a_question_to_leave_is_asked_again_when_older_versions_turn_out_to_go_along() {
    const OLDER: &str = "· its older versions are left, too ·";
    for older_rooms in [false, true] {
        let clock = GivenClock::start();
        let (mut app, mut terminal, mut commands) = connected();
        app.focus = Pane::Composer;
        app.composer.set_text("/leave");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            sent(&mut commands).as_slice(),
            [ManageCmd::Info { .. }]
        ));
        let words = in_the_window(&screen(&mut app, &mut terminal));
        assert!(words.contains("again to leave, Esc to stay"), "{words}");
        assert!(!words.contains(OLDER), "{words}");
        let details = RoomDetails {
            older_rooms,
            ..details()
        };
        answer(
            &mut app,
            ManageEvent::Info {
                room_id: ROOM.into(),
                result: Ok(Box::new(details)),
            },
        );
        screen(&mut app, &mut terminal);
        clock.pass(GUARD);
        app.on_event(key(KeyCode::Enter));
        // Where nothing else is left than was said, that was the answer.
        assert_eq!(sent(&mut commands).len(), usize::from(!older_rooms));
        if older_rooms {
            let words = in_the_window(&screen(&mut app, &mut terminal));
            assert!(words.contains(OLDER), "{words}");
            assert_eq!(app.window_asks(), Some(About::Row(Confirm::Leave)));
            app.on_event(key(KeyCode::Enter));
            assert!(matches!(
                sent(&mut commands).as_slice(),
                [ManageCmd::Leave { .. }]
            ));
        }
    }
}

/// Only where there are such versions, and whole in the smallest window.
#[test]
fn the_question_before_leaving_says_that_older_versions_go_along() {
    const OLDER: &str = "· its older versions are left, too ·";
    for (width, height) in [(41, 12), (80, 24)] {
        for (older_rooms, space) in [(false, false), (true, false), (false, true), (true, true)] {
            let (mut app, _terminal, mut commands) = connected();
            with_info(&mut app, &mut commands);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            if let Some(Modal::RoomInfo(info)) = &mut app.modal {
                info.space = space;
            }
            let details = RoomDetails {
                older_rooms,
                ..details()
            };
            answer(
                &mut app,
                ManageEvent::Info {
                    room_id: ROOM.into(),
                    result: Ok(Box::new(details)),
                },
            );
            if let Some(Modal::RoomInfo(info)) = &mut app.modal {
                info.select(InfoRow::Leave);
            }
            screen(&mut app, &mut terminal);
            app.on_event(key(KeyCode::Enter));
            let text = screen(&mut app, &mut terminal);
            let what = format!("{width}x{height}, {older_rooms}, {space}: {text}");
            assert_eq!(
                app.window_asks(),
                Some(About::Row(Confirm::Leave)),
                "{what}"
            );
            let words = in_the_window(&text);
            assert!(
                words.contains("Enter again to leave, Esc to stay ·"),
                "{what}"
            );
            assert_eq!(words.contains(OLDER), older_rooms, "{what}");
            let more = if space {
                "the rooms in it are not left"
            } else {
                "this device forgets the room"
            };
            assert!(words.contains(more), "{what}");
        }
    }
}
