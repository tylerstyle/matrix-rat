//! The info of a space: its rows, where the ways into it are, and what is done with the rooms in
//! it.

use super::*;
use crate::action::{Action, Pane};
use crate::app::question::About;
use crate::app::spaces::tests::{
    FUN, OUTSIDE, RATS, SPACE, answer, connected, described, details, find, info, key,
    last_request, room, screen, select, sent, space, type_text, with_space_info,
};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::manage::{Click, PreviewButton, Stage};
use crate::matrix::{
    ManageEvent, MatrixCmd, MatrixEvent, PreviewJoinRule, PreviewMembership, RoomPreview,
};

/// The first thing there may be to leave it: Enter in a window that has just opened does not
/// ask about that, neither before the details are in nor after it.
#[test]
fn enter_in_the_info_of_a_space_that_has_just_opened_does_not_ask_to_leave_it() {
    for (can_edit, first) in [(false, InfoRow::Invite), (true, InfoRow::Name)] {
        let (mut app, mut terminal, mut commands) = connected();
        app.select_space(Some(0));
        app.perform(Action::SpaceInfo);
        let before = screen(&mut app, &mut terminal);
        assert!(before.contains("  Leave space"), "{before}");
        assert!(!before.contains("› "), "{before}");
        assert!(!before.contains("gone"), "{before}");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(info(&app).current(), None);
        assert!(app.question().is_none());
        let result = Ok(Box::new(details(can_edit)));
        let room_id = SPACE.into();
        sent(&mut commands);
        answer(&mut app, ManageEvent::Info { room_id, result });
        assert_eq!(info(&app).current(), Some(first));
        let after = screen(&mut app, &mut terminal);
        assert!(!after.contains("› Leave"), "{after}");
        app.on_event(key(KeyCode::Enter));
        assert!(app.question().is_none());
        // (Another window may take the place of this one, which is all the worker hears.)
        let mut said = described(&mut commands);
        said.retain(|command| command != "StopInfo");
        assert_eq!(said, [""; 0]);
    }
}

/// That an entry is gone is said where one was highlighted, and not where none has been yet.
#[test]
fn the_info_of_a_space_does_not_say_of_an_entry_that_never_was_that_it_is_gone() {
    let says = |app: &mut App, terminal: &mut _, highlighted: Option<InfoRow>| {
        let text = screen(app, terminal);
        assert!(!text.contains("gone"), "{text}");
        assert_eq!(info(app).current(), highlighted, "{text}");
    };
    let come = |app: &mut App| {
        let result = Ok(Box::new(details(true)));
        let room_id = SPACE.into();
        answer(app, ManageEvent::Info { room_id, result });
    };
    // Somebody is looked for who is not there, and then not any more.
    let (mut app, mut terminal, _commands) = connected();
    app.select_space(Some(0));
    app.perform(Action::SpaceInfo);
    type_text(&mut app, "zo");
    says(&mut app, &mut terminal, None);
    come(&mut app);
    says(&mut app, &mut terminal, None);
    app.on_event(key(KeyCode::Backspace));
    says(&mut app, &mut terminal, None);
    app.on_event(key(KeyCode::Backspace));
    says(&mut app, &mut terminal, Some(InfoRow::Name));
    // The window comes back for a row that is not there yet, or not any more.
    for (row, highlighted) in [(0, InfoRow::Child(0)), (70, InfoRow::Name)] {
        let (mut app, mut terminal, _commands) = connected();
        app.open_space_info(SPACE, "", Some(InfoRow::Child(row)));
        says(&mut app, &mut terminal, None);
        come(&mut app);
        says(&mut app, &mut terminal, Some(highlighted));
    }
}

/// "Leave space" asks as "Leave room" does: what the worker knows of the space is asked for as
/// its info opens, and what was said of the room before is not said of it.
#[test]
fn the_info_of_a_space_asks_what_leaving_it_loses() {
    let (mut app, _terminal, mut commands) = connected();
    app.select_space(Some(0));
    while commands.try_recv().is_ok() {}
    app.perform(Action::SpaceInfo);
    let asked: Vec<Option<String>> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::AskQueued { room_id, .. } => Some(room_id),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [Some(SPACE.to_owned())]);
}

#[test]
fn a_space_shows_its_rooms_and_leaves_out_what_only_fits_a_chat() {
    let (mut app, mut terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, true);
    let rows = info(&app).rows();
    for gone in [
        InfoRow::Favourite,
        InfoRow::LowPriority,
        InfoRow::Pinned,
        InfoRow::Gallery,
        InfoRow::Notify,
        InfoRow::OwnName,
    ] {
        assert!(!rows.contains(&gone), "{gone:?}");
    }
    for shown in [
        InfoRow::Name,
        InfoRow::Invite,
        InfoRow::Leave,
        InfoRow::AddChild,
        InfoRow::Child(0),
        InfoRow::Child(1),
        InfoRow::Member(0),
    ] {
        assert!(rows.contains(&shown), "{shown:?}");
    }
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.settings_open = true;
    }
    let settings: Vec<InfoRow> = info(&app)
        .rows()
        .into_iter()
        .filter(|row| matches!(row, InfoRow::Setting(_)))
        .collect();
    assert!(!settings.contains(&InfoRow::Setting(crate::manage::RoomSetting::Encryption)));
    assert!(!settings.contains(&InfoRow::Setting(crate::manage::RoomSetting::Direct)));
    assert!(settings.contains(&InfoRow::Setting(crate::manage::RoomSetting::JoinRule)));
    let text = screen(&mut app, &mut terminal);
    for needle in [
        "Space info",
        "Space ID",
        "Rooms (2)",
        "Add a room…",
        "Rats",
        "Outside",
        "suggested · not joined",
        "Leave space",
    ] {
        find(&text, needle);
    }
    assert!(!text.contains("Encryption"));
}

#[test]
fn taking_a_room_out_of_a_space_asks_first() {
    let (mut app, mut terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Child(0));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(
        app.window_asks(),
        Some(About::Row(Confirm::RemoveChild(RATS.into())))
    );
    find(
        &screen(&mut app, &mut terminal),
        "Del again to remove, Esc to keep",
    );
    assert!(sent(&mut commands).is_empty());
    // Esc takes the question back.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Delete));
    app.is_seen();
    app.on_event(key(KeyCode::Delete));
    let request = last_request(&app);
    assert_eq!(
        described(&mut commands),
        [format!(
            "EditSpace(request {request}, {SPACE}, {RATS}, Remove)"
        )]
    );
    assert_eq!(info(&app).busy, Some("Removing…"));
    // A refusal is told in words, and the view asks again for what is true.
    answer(
        &mut app,
        ManageEvent::SpaceEdited {
            request,
            space_id: SPACE.into(),
            child_id: RATS.into(),
            edit: SpaceEdit::Remove,
            result: Err("Could not remove the room from the space: not allowed".into()),
        },
    );
    assert_eq!(
        info(&app).error.as_deref(),
        Some("Could not remove the room from the space: not allowed")
    );
    assert_eq!(described(&mut commands), [format!("Info({SPACE})")]);

    // Without the right there is no question, only the reason.
    answer(
        &mut app,
        ManageEvent::Info {
            room_id: SPACE.into(),
            result: Ok(Box::new(details(false))),
        },
    );
    select(&mut app, InfoRow::Child(0));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.window_asks(), None);
    assert_eq!(info(&app).error.as_deref(), Some(NOT_ALLOWED));
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn del_takes_a_room_out_only_while_the_room_is_in_view() {
    let (mut app, _terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Child(0));
    // Nobody is called "zz": the filter's line is in view, and Del edits it.
    type_text(&mut app, "zz");
    assert!(info(&app).typing_blind());
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(info(&app).filter.as_str(), "z");
    assert_eq!(app.window_asks(), None);
    // Chosen with the arrows, the room is in view, and Del asks; not with Ctrl.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Up));
    assert_eq!(info(&app).current(), Some(InfoRow::Child(0)));
    assert!(!info(&app).typing_blind());
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Delete,
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Delete));
    assert_eq!(
        app.window_asks(),
        Some(About::Row(Confirm::RemoveChild(RATS.into())))
    );
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn a_room_of_a_space_opens_or_is_previewed() {
    let (mut app, _terminal, mut commands) = connected();
    app.open_room(1);
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Child(0));
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.rooms[app.active].id, RATS);

    sent(&mut commands);
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Child(1));
    app.on_event(key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.stage, Stage::Preview);
            assert_eq!(popup.preview_target, OUTSIDE);
            assert_eq!(popup.preview_via, ["elsewhere.org"]);
        }
        other => panic!("no preview: {other:?}"),
    }
    let commands = described(&mut commands);
    assert!(
        commands.last().is_some_and(|c| c.starts_with("Preview(")),
        "{commands:?}"
    );
}

fn preview_of(id: &str, space: bool, membership: PreviewMembership) -> RoomPreview {
    RoomPreview {
        room_id: id.into(),
        canonical_alias: None,
        name: Some("Inner".into()),
        topic: None,
        avatar: None,
        joined_members: 2,
        join_rule: PreviewJoinRule::Public,
        encrypted: None,
        world_readable: false,
        membership,
        via: vec!["example.org".into()],
        space,
    }
}

/// Previews `id` and delivers the server's answer.
fn previewed(app: &mut App, id: &str, space: bool, membership: PreviewMembership) {
    app.open_room_preview(id, Vec::new());
    let request = last_request(app);
    answer(
        app,
        ManageEvent::Preview {
            request,
            result: Ok(Box::new(preview_of(id, space, membership))),
        },
    );
}

fn preview_buttons(app: &App) -> Vec<PreviewButton> {
    match &app.modal {
        Some(Modal::New(popup)) => popup.preview_buttons(),
        other => panic!("no preview: {other:?}"),
    }
}

#[test]
fn a_space_from_a_preview_is_found_among_the_spaces() {
    let (mut app, _terminal, mut commands) = connected();
    // A space we are in, though the answer does not say so: Open selects it.
    previewed(&mut app, FUN, true, PreviewMembership::None);
    assert_eq!(
        preview_buttons(&app),
        [PreviewButton::Open, PreviewButton::Cancel]
    );
    app.perform(Action::Manage(Click::PreviewBtn(0)));
    assert!(app.modal.is_none());
    assert_eq!(app.space.as_deref(), Some(FUN));

    // One deeper than the list goes shows its info.
    previewed(
        &mut app,
        "!inner:example.org",
        true,
        PreviewMembership::Joined,
    );
    sent(&mut commands);
    app.perform(Action::Manage(Click::PreviewBtn(0)));
    assert!(info(&app).space);
    assert_eq!(info(&app).room_id, "!inner:example.org");
    assert_eq!(described(&mut commands), ["Info(!inner:example.org)"]);
    app.on_event(key(KeyCode::Esc));

    // Joined from its preview, it is selected once it is listed.
    previewed(&mut app, "!club:example.org", true, PreviewMembership::None);
    assert_eq!(
        preview_buttons(&app),
        [PreviewButton::Join, PreviewButton::Cancel]
    );
    sent(&mut commands);
    app.perform(Action::Manage(Click::PreviewBtn(0)));
    let request = last_request(&app);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::Join { target, .. }] if target == "!club:example.org"
    ));
    answer(
        &mut app,
        ManageEvent::Opened {
            request,
            result: Ok("!club:example.org".into()),
        },
    );
    assert!(app.modal.is_none());
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(SPACE, "Work", &[RATS, OUTSIDE], true),
        space(FUN, "Fun", &[], false),
        space("!club:example.org", "Club", &[], false),
    ]));
    assert_eq!(app.space.as_deref(), Some("!club:example.org"));
}

/// What the room's menu and the palette offer for taking Rats out of the space
/// the list is narrowed to: the menu's label, and whether the palette's entry
/// can be run.
fn removal_offered(app: &mut App) -> (Option<String>, Option<bool>) {
    app.set_focus(Pane::Sidebar);
    app.sidebar.cursor = app
        .visible_rooms()
        .iter()
        .position(|index| app.rooms[*index].id == RATS)
        .unwrap();
    app.perform(Action::ContextMenu);
    let menu = match &app.modal {
        Some(Modal::Menu(menu)) => menu
            .items
            .iter()
            .map(|item| item.label.clone())
            .find(|label| label.starts_with("Remove from")),
        other => panic!("no menu: {other:?}"),
    };
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::OpenPalette);
    let palette = match &app.modal {
        Some(Modal::Palette(palette)) => palette
            .entries
            .iter()
            .find(|entry| entry.title.starts_with("Remove Rats from"))
            .map(|entry| entry.enabled),
        other => panic!("no palette: {other:?}"),
    };
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    (menu, palette)
}

#[test]
fn taking_a_room_out_is_only_offered_where_the_space_may_be_changed() {
    let (mut app, mut terminal, _commands) = connected();
    // Rats is in both spaces; only Work may be changed.
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(SPACE, "Work", &[RATS, OUTSIDE], true),
        space(FUN, "Fun", &[RATS], false),
    ]));
    app.select_space(Some(1));
    assert_eq!(removal_offered(&mut app), (None, Some(false)));
    // The room info keeps the row, to say why.
    app.open_info(app.rooms.iter().position(|room| room.id == RATS), None);
    select(&mut app, InfoRow::RemoveFromSpace);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Fun (read-only)");
    find(&text, "Read-only: you are not allowed to change the rooms");
    app.on_event(key(KeyCode::Esc));

    app.select_space(Some(0));
    assert_eq!(
        removal_offered(&mut app),
        (Some("Remove from Work…".to_owned()), Some(true))
    );
}

#[test]
fn the_space_line_and_the_palette_lead_to_the_space() {
    let (mut app, mut terminal, mut commands) = connected();
    app.select_space(Some(0));
    let text = screen(&mut app, &mut terminal);
    let (column, row) = find(&text, "Work");
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    let labels: Vec<String> = match &app.modal {
        Some(Modal::Menu(menu)) => menu.items.iter().map(|item| item.label.clone()).collect(),
        other => panic!("no menu: {other:?}"),
    };
    assert_eq!(labels, ["Space info", "Add a room…", "Create a space…"]);
    sent(&mut commands);
    app.run_menu_at(0);
    assert!(info(&app).space);
    assert_eq!(described(&mut commands), [format!("Info({SPACE})")]);
    app.on_event(key(KeyCode::Esc));

    app.perform(Action::OpenPalette);
    let titles: Vec<(String, bool)> = match &app.modal {
        Some(Modal::Palette(palette)) => palette
            .entries
            .iter()
            .map(|entry| (entry.title.clone(), entry.enabled))
            .collect(),
        other => panic!("no palette: {other:?}"),
    };
    for wanted in [
        ("Space info: Work", true),
        ("Add a room to Work…", true),
        ("Create a space…", true),
    ] {
        assert!(
            titles.contains(&(wanted.0.to_owned(), wanted.1)),
            "{wanted:?} in {titles:?}"
        );
    }
}

#[test]
fn the_info_of_a_space_says_space_id_while_its_details_are_on_their_way() {
    let (mut app, mut terminal, _commands) = connected();
    app.select_space(Some(0));
    app.perform(Action::SpaceInfo);
    assert!(info(&app).details.is_none());
    let text = screen(&mut app, &mut terminal);
    find(&text, "Space ID");
    assert!(!text.contains("Room ID"), "{text}");
}

#[test]
fn someone_is_invited_into_a_space_from_its_info() {
    let (mut app, _terminal, mut commands) = connected();
    with_space_info(&mut app, &mut commands, true);
    select(&mut app, InfoRow::Invite);
    app.on_event(key(KeyCode::Enter));
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.stage, Stage::Invite);
            assert_eq!(popup.room, Some((SPACE.to_owned(), "Work".to_owned())));
        }
        other => panic!("no invitation form: {other:?}"),
    }
    // The room list knows no spaces; that does not close the form.
    app.on_matrix(MatrixEvent::Rooms(vec![room(RATS, "Rats")]));
    assert!(matches!(app.modal, Some(Modal::New(_))));
    // A space has no messages to say anything of.
    assert!(
        !described(&mut commands)
            .iter()
            .any(|command| command.starts_with("PastMessages"))
    );
    type_text(&mut app, "@bob:example.org");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        described(&mut commands),
        [format!("Invite({SPACE}, share: false)")]
    );
}
