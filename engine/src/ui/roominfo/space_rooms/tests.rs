//! The rooms of a space: their buttons on a phone; and on a phone and a computer what is said of
//! them, and what the window's footer says of the selected one.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::inventory::words_in_the_window;
use crate::manage::{InfoPopup, InfoRow};
use crate::matrix::RoomDetails;
use crate::modal::Modal;
use crate::ui::roominfo::hit;

/// The row of a room of a space had no room for its buttons on a phone, which has no Del key
/// either: nobody could take the room out of the space there.
#[test]
fn a_room_of_a_space_has_its_buttons_on_a_phone() {
    use crate::matrix::{SpaceChild, SpaceDetails};

    let child = |room_id: &str, suggested| SpaceChild {
        room_id: room_id.into(),
        name: "A room with a long name".into(),
        suggested,
        via: vec!["example.org".into()],
        ..SpaceChild::default()
    };
    let clicks = [Click::ChildOpen, Click::ChildSuggest, Click::ChildRemove];
    for (row, words) in [
        (0, [" open ", " suggest ", " remove "]),
        (1, [" preview ", " unsuggest ", " remove "]),
    ] {
        for width in 40..=100 {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.space = true;
            info.details = Some(RoomDetails {
                space: Some(SpaceDetails {
                    children: vec![child(&room.id, false), child("!else:example.org", true)],
                    more: false,
                    can_edit: true,
                    names_error: None,
                }),
                ..RoomDetails::default()
            });
            info.select(InfoRow::Child(row));
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            for _ in 0..2 {
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
            }
            let buffer = terminal.backend().buffer();
            for (click, words) in clicks.into_iter().zip(words) {
                let at = app.hits.rect_of(hit(click)).unwrap_or_default();
                let shown: String = at.positions().map(|at| buffer[at].symbol()).collect();
                assert_eq!(shown, words, "{width} columns");
            }
        }
    }
}

/// The window of a space with `children`, whose first room is the one that is picked, as it is
/// drawn in `columns`; with a phone's key bar or without.
fn a_drawn_space(
    children: impl FnOnce(&str) -> Vec<crate::matrix::SpaceChild>,
    columns: u16,
    phone: bool,
) -> String {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.space = true;
    info.details = Some(RoomDetails {
        space: Some(crate::matrix::SpaceDetails {
            children: children(&room.id),
            more: false,
            can_edit: true,
            names_error: None,
        }),
        ..RoomDetails::default()
    });
    info.select(InfoRow::Child(0));
    info.reveal = true;
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(columns, 60)).unwrap();
    for _ in 0..2 {
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
    }
    format!("{}", terminal.backend())
}

fn child_of_a_space(room_id: &str, name: &str) -> crate::matrix::SpaceChild {
    crate::matrix::SpaceChild {
        room_id: room_id.into(),
        name: name.into(),
        via: vec!["example.org".into()],
        ..crate::matrix::SpaceChild::default()
    }
}

/// "Tap remove" in the last line read as if a tap on the room took it out of the space. The
/// button that does it stands with the room.
#[test]
fn the_last_line_of_a_space_names_the_key_that_removes_a_room_and_no_tap() {
    let one = |room: &str| vec![child_of_a_space(room, "Tea")];
    for columns in [41, 80] {
        let shown = a_drawn_space(one, columns, true);
        assert!(shown.contains(" Enter open · Esc close "), "{shown}");
        assert!(shown.contains(" remove "), "{shown}");
    }
    let shown = a_drawn_space(one, 80, false);
    assert!(
        shown.contains(" Enter open · Del remove · Esc close "),
        "{shown}"
    );
}

/// Where the words do not fit beside the name, none of them was shown.
#[test]
fn a_room_of_a_space_says_on_a_phone_that_we_are_not_in_it() {
    let children = |room: &str| {
        let suggested = |room_id: &str, name: &str, space| crate::matrix::SpaceChild {
            suggested: true,
            space,
            ..child_of_a_space(room_id, name)
        };
        vec![
            suggested("!picked:example.org", "Picked", false),
            suggested("!tea:example.org", "Tea", false),
            suggested("!club:example.org", "Club", true),
            suggested(room, "Ours", false),
        ]
    };
    for (columns, tea, club) in [
        (
            80,
            "suggested · not joined",
            "space · suggested · not joined",
        ),
        (41, "not joined", "space · not joined"),
        (36, "not joined", "not joined"),
    ] {
        for phone in [false, true] {
            let shown = a_drawn_space(children, columns, phone);
            for (name, words) in [("Tea", tea), ("Club", club), ("Ours", "suggested")] {
                let said = shown
                    .lines()
                    .find_map(|line| line.split_once(&format!("  {name} ")))
                    .and_then(|(_, after)| after.split('│').next())
                    .map(str::trim);
                assert_eq!(said, Some(words), "{columns} columns, {name}: {shown}");
            }
        }
    }
}

/// A room that we are not in has its name only from the server. Without it the ID stood there, and
/// the members were left out, both without a word.
#[test]
fn a_space_says_why_names_of_its_rooms_and_its_members_are_missing() {
    const NAMES: &str = "Some names could not be loaded: the server could not be reached";
    const MEMBERS: &str = "Could not load the member list: the server could not be reached";
    let shown = |columns, rows, phone, failed: bool| {
        let details = RoomDetails {
            members_error: failed.then(|| MEMBERS.to_owned()),
            space: Some(crate::matrix::SpaceDetails {
                children: vec![child_of_a_space("!else:example.org", "")],
                names_error: failed.then(|| "the server could not be reached".to_owned()),
                ..crate::matrix::SpaceDetails::default()
            }),
            ..RoomDetails::default()
        };
        at_the_last_row(details, columns, rows, phone)
    };
    for (columns, rows, phone) in [(41, 60, false), (41, 60, true), (80, 60, false)] {
        let words = shown(columns, rows, phone, true);
        assert!(words.contains("!else:example.org"), "{words}");
        assert!(words.contains(&format!("Rooms (1) {NAMES}")), "{words}");
        assert!(words.contains(&format!("Members {MEMBERS}")), "{words}");
        // Nobody is there to look for.
        assert!(!words.contains("type to filter"), "{words}");
        let words = shown(columns, rows, phone, false);
        assert!(!words.contains("could not be"), "{words}");
    }
}

/// The words of the window of a space with `details`, once the user went to its last row.
fn at_the_last_row(details: RoomDetails, columns: u16, rows: u16, phone: bool) -> String {
    let mut app = App::demo();
    if phone {
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
    }
    let room = app.rooms[app.active].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.space = true;
    info.details = Some(details);
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
    let mut draw = |app: &mut App| {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        words_in_the_window(app, &terminal)
    };
    draw(&mut app);
    let Some(Modal::RoomInfo(info)) = &mut app.modal else {
        panic!("no window");
    };
    info.go(crate::lists::Move::Last);
    assert_eq!(info.current(), Some(InfoRow::SettingsToggle));
    draw(&mut app)
}

/// The keys go no further than the last row: what stands below it was never seen without a mouse.
#[test]
fn what_stands_below_the_last_row_comes_into_sight_with_it() {
    let shown = |why: &str, columns, rows, phone| {
        let child = |n| child_of_a_space(&format!("!r{n}:example.org"), &format!("Room {n}"));
        let details = RoomDetails {
            members_error: Some(why.to_owned()),
            space: Some(crate::matrix::SpaceDetails {
                children: (0..12).map(child).collect(),
                ..crate::matrix::SpaceDetails::default()
            }),
            ..RoomDetails::default()
        };
        at_the_last_row(details, columns, rows, phone)
    };
    let why = "Could not load the member list: the server could not be reached";
    // The row itself stays, however much there is.
    let long = format!(
        "Could not load the member list: {}",
        "so it is ".repeat(300)
    );
    let mut wrong = Vec::new();
    for (columns, rows, phone) in [
        (80, 24, false),
        (41, 23, false),
        (41, 23, true),
        (36, 16, false),
    ] {
        let words = shown(why, columns, rows, phone);
        if !words.contains("Room settings") || !words.contains(&format!("Members {why}")) {
            wrong.push(format!("{columns}x{rows}, {phone}: {words}"));
        }
        let words = shown(&long, columns, rows, phone);
        if !words.contains("Room settings Members Could not load the member list") {
            wrong.push(format!("{columns}x{rows}, {phone}, long: {words}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
