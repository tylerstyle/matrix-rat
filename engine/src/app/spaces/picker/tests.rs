//! Picking a room for a space and a space for a room, from the info and from the menus, and the way
//! back.

use super::*;
use crate::action::{Action, Pane};
use crate::app::question::About;
use crate::app::spaces::tests::{
    CHEESE, RATS, SPACE, answer, connected, described, details, find, info, key, last_request,
    screen, select, sent, space, type_text, with_space_info,
};
use crate::input::{InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::manage::{Click, Confirm};
use crate::matrix::{ManageEvent, MatrixEvent};

#[test]
fn adding_a_room_needs_the_right_and_comes_back_to_the_space() {
    let (mut app, _terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, false);
    select(&mut app, InfoRow::AddChild);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        info(&app).error.as_deref(),
        Some("You are not allowed to add rooms to this space.")
    );
    assert!(sent(&mut commands).is_empty());

    app.on_event(key(KeyCode::Esc));
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::AddChild);
    app.on_event(key(KeyCode::Enter));
    // The picker offers the rooms we are in that are not in the space yet.
    let titles = match &app.modal {
        Some(Modal::Palette(palette)) => {
            assert!(matches!(palette.pick, Some(Pick::IntoSpace { .. })));
            palette
                .entries
                .iter()
                .map(|entry| entry.title.clone())
                .collect::<Vec<_>>()
        }
        other => panic!("no picker: {other:?}"),
    };
    assert_eq!(titles, ["Cheese", "Fun"]);
    assert_eq!(described(&mut commands), ["StopInfo"]);
    // Esc goes back to the space, on the row it came from (once it is there).
    app.on_event(key(KeyCode::Esc));
    assert_eq!(described(&mut commands), [format!("Info({SPACE})")]);
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: SPACE.into(),
            result: Ok(Box::new(details(true))),
        },
    );
    assert_eq!(info(&app).current(), Some(InfoRow::AddChild));

    app.on_event(key(KeyCode::Enter));
    sent(&mut commands);
    type_text(&mut app, "chee");
    app.on_event(key(KeyCode::Enter));
    let request = last_request(&app);
    assert_eq!(
        described(&mut commands),
        [
            format!("Info({SPACE})"),
            format!("EditSpace(request {request}, {SPACE}, {CHEESE}, Add)")
        ]
    );
    assert_eq!(info(&app).room_id, SPACE);
    assert_eq!(info(&app).busy, Some("Adding…"));
    answer(
        &mut app,
        ManageEvent::SpaceEdited {
            request,
            space_id: SPACE.into(),
            child_id: CHEESE.into(),
            edit: SpaceEdit::Add,
            result: Ok(()),
        },
    );
    assert!(info(&app).busy.is_none());
    assert_eq!(info(&app).notice.as_deref(), Some("Added Cheese to Work"));
}

#[test]
fn a_click_beside_the_picker_or_its_key_goes_back_to_the_space_as_esc_does() {
    let (mut app, mut terminal, mut commands) = connected();
    let own_key = (KeyCode::F(5), KeyModifiers::NONE);
    app.keymap.apply_rebind(
        crate::keymap::Context::Global,
        Action::OpenPalette,
        own_key.0,
        own_key.1,
    );
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::AddChild);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    screen(&mut app, &mut terminal);
    sent(&mut commands);
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(info(&app).room_id, SPACE);
    assert_eq!(described(&mut commands), [format!("Info({SPACE})")]);
    // On the row it came from, once that is there.
    let there = ManageEvent::Info {
        room_id: SPACE.into(),
        result: Ok(Box::new(details(true))),
    };
    answer(&mut app, there);
    assert_eq!(info(&app).current(), Some(InfoRow::AddChild));

    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    app.on_event(key(own_key.0));
    assert_eq!(info(&app).room_id, SPACE);
}

#[test]
fn a_room_goes_into_a_space_and_out_again_from_its_own_side() {
    let (mut app, mut terminal, mut commands) = connected();
    // The room's menu offers the spaces it could go into: only those we may
    // change, and not one that has it already.
    app.set_focus(Pane::Sidebar);
    app.sidebar.cursor = app
        .visible_rooms()
        .iter()
        .position(|index| app.rooms[*index].id == CHEESE)
        .unwrap();
    app.perform(Action::ContextMenu);
    let labels: Vec<String> = match &app.modal {
        Some(Modal::Menu(menu)) => menu.items.iter().map(|item| item.label.clone()).collect(),
        other => panic!("no menu: {other:?}"),
    };
    assert!(labels.contains(&"Add to a space…".to_owned()), "{labels:?}");
    assert!(!labels.iter().any(|label| label.starts_with("Remove from")));
    let at = labels.iter().position(|l| l == "Add to a space…").unwrap();
    app.run_menu_at(at);
    let titles = match &app.modal {
        Some(Modal::Palette(palette)) => palette
            .entries
            .iter()
            .map(|entry| entry.title.clone())
            .collect::<Vec<_>>(),
        other => panic!("no picker: {other:?}"),
    };
    assert_eq!(titles, ["Work"]);
    app.on_event(key(KeyCode::Enter));
    let request = last_request(&app);
    assert_eq!(
        described(&mut commands),
        [format!(
            "EditSpace(request {request}, {SPACE}, {CHEESE}, Add)"
        )]
    );
    // Nobody waits for it: the answer is a toast.
    assert!(app.modal.is_none());
    answer(
        &mut app,
        ManageEvent::SpaceEdited {
            request,
            space_id: SPACE.into(),
            child_id: CHEESE.into(),
            edit: SpaceEdit::Add,
            result: Ok(()),
        },
    );
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Added Cheese to Work")
    );

    // Out again: with Work selected, Rats is in it. Asked in the room info.
    app.select_space(Some(0));
    app.set_focus(Pane::Composer);
    app.open_room(app.rooms.iter().position(|r| r.id == RATS).unwrap());
    sent(&mut commands);
    app.perform(Action::Manage(Click::RemoveFromSpace));
    assert_eq!(info(&app).current(), Some(InfoRow::RemoveFromSpace));
    find(&screen(&mut app, &mut terminal), "Remove from space");
    sent(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        app.window_asks(),
        Some(About::Row(Confirm::RemoveFromSpace(SPACE.into())))
    );
    assert!(sent(&mut commands).is_empty());
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    let request = last_request(&app);
    assert_eq!(
        described(&mut commands),
        [format!(
            "EditSpace(request {request}, {SPACE}, {RATS}, Remove)"
        )]
    );
    assert_eq!(info(&app).busy, Some("Removing…"));

    // Where we may not change the space, it says so.
    app.on_event(key(KeyCode::Esc));
    app.on_matrix(MatrixEvent::Spaces(vec![space(
        SPACE,
        "Work",
        &[RATS],
        false,
    )]));
    app.select_space(Some(0));
    app.perform(Action::Manage(Click::RemoveFromSpace));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        info(&app).error.as_deref(),
        Some("You are not allowed to take rooms out of Work.")
    );
    assert_eq!(app.window_asks(), None);
}

#[test]
fn a_picker_that_finds_nothing_says_what_it_looked_for() {
    let (mut app, mut terminal, _commands) = connected();
    app.select_space(Some(0));
    app.perform(Action::Manage(Click::AddRoomToSpace));
    type_text(&mut app, "zzzz");
    find(&screen(&mut app, &mut terminal), "no matching rooms");
    app.on_event(key(KeyCode::Esc));
    app.select_space(None);
    app.open_room(app.rooms.iter().position(|r| r.id == CHEESE).unwrap());
    app.set_focus(Pane::Composer);
    app.perform(Action::Manage(Click::AddToSpace));
    type_text(&mut app, "zzzz");
    let text = screen(&mut app, &mut terminal);
    find(&text, "no matching spaces");
    assert!(!text.contains("no matching commands"), "{text}");
}
