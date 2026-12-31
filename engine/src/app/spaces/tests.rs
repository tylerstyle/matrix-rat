//! What the tests of the spaces share: an app with two rooms, a space that may be changed and one
//! that may not ([`connected`]), and the info of the first ([`with_space_info`]). The tests answer
//! in the worker's place.
//!
//! The tests here are those of the file: the lists that come from the worker, and what follows
//! them.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Action;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Click, InfoPopup, InfoRow, NewPopup, Stage};
use crate::matrix::{
    ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole, RoomCategory,
    RoomDetails, RoomMember, RoomSummary, SpaceDetails,
};
use crate::ui;
use crate::way_out::WayOut;

pub(super) const SPACE: &str = "!work:example.org";
pub(super) const FUN: &str = "!fun:example.org";
pub(super) const RATS: &str = "!rats:example.org";
pub(super) const CHEESE: &str = "!cheese:example.org";
pub(super) const OUTSIDE: &str = "!outside:example.org";

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

pub(super) fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

pub(super) fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            let col = crate::text::width(&line[..byte]) - 1;
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{text}");
}

pub(super) fn room(id: &str, name: &str) -> RoomSummary {
    RoomSummary {
        encrypted: false,
        id: id.into(),
        name: name.into(),
        category: RoomCategory::Room,
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        preview: None,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

pub(super) fn space(id: &str, name: &str, children: &[&str], can_edit: bool) -> SpaceSummary {
    let children: Vec<String> = children.iter().map(|id| (*id).to_owned()).collect();
    SpaceSummary {
        id: id.into(),
        name: name.into(),
        level: 0,
        rooms: children.clone(),
        children,
        can_edit,
    }
}

/// An app with an account, two rooms, the space Work (Rats in it, and a room we
/// are not in) that we may change, and Fun, which we may not.
pub(super) fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let config = crate::config::Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        room(RATS, "Rats"),
        room(CHEESE, "Cheese"),
    ]));
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(SPACE, "Work", &[RATS, OUTSIDE], true),
        space(FUN, "Fun", &[], false),
    ]));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    (app, terminal, commands)
}

/// The room management commands sent since the last call.
pub(super) fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<ManageCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Manage(command) = command {
            out.push(command);
        }
    }
    out
}

pub(super) fn described(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    sent(commands).iter().map(ManageCmd::describe).collect()
}

/// The answer comes, and the user reads it.
pub(super) fn answer(app: &mut App, event: ManageEvent) {
    app.on_matrix(MatrixEvent::Manage(event));
    app.after_a_pause();
}

pub(super) fn info(app: &App) -> &InfoPopup {
    match &app.modal {
        Some(Modal::RoomInfo(info)) => info,
        other => panic!("room info is not open: {other:?}"),
    }
}

pub(super) fn details(can_edit: bool) -> RoomDetails {
    let me = RoomMember {
        user_id: "@me:example.org".into(),
        name: "me".into(),
        role: MemberRole::Admin,
        power_level: 100,
        own: true,
        ..RoomMember::default()
    };
    RoomDetails {
        name: "Work".into(),
        topic: "Where the work happens".into(),
        joined: 1,
        can_rename: can_edit,
        can_set_topic: can_edit,
        can_invite: true,
        notify: Some(crate::matrix::NotifyLevel::All),
        members: vec![me],
        space: Some(SpaceDetails {
            children: vec![
                SpaceChild {
                    room_id: RATS.into(),
                    name: "Rats".into(),
                    joined: true,
                    via: vec!["example.org".into()],
                    ..SpaceChild::default()
                },
                SpaceChild {
                    room_id: OUTSIDE.into(),
                    name: "Outside".into(),
                    suggested: true,
                    via: vec!["elsewhere.org".into()],
                    ..SpaceChild::default()
                },
            ],
            more: false,
            can_edit,
            names_error: None,
        }),
        ..RoomDetails::default()
    }
}

/// Opens the info of Work from the palette's way in and delivers its details.
pub(super) fn with_space_info(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    can_edit: bool,
) {
    app.select_space(Some(0));
    sent(commands);
    app.perform(Action::SpaceInfo);
    assert_eq!(described(commands), [format!("Info({SPACE})")]);
    answer(
        app,
        ManageEvent::Info {
            room_id: SPACE.into(),
            result: Ok(Box::new(details(can_edit))),
        },
    );
}

pub(super) fn select(app: &mut App, row: InfoRow) {
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.select(row);
    }
    assert_eq!(info(app).current(), Some(row));
}

pub(super) fn last_request(app: &App) -> u64 {
    app.manage.requests_for_test()
}

#[test]
fn creating_a_space_selects_it_once_the_list_has_it() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('n'),
        KeyModifiers::CONTROL,
    )));
    app.on_event(key(KeyCode::Char('4')));
    let form = |app: &App| match &app.modal {
        Some(Modal::New(popup)) => popup.as_ref().clone(),
        other => panic!("the new popup is not open: {other:?}"),
    };
    assert_eq!(form(&app).stage, Stage::CreateSpace);
    // A private space has nothing to say where a room has its encryption switch:
    // from the access switch the cursor goes on to the button.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    assert_eq!(form(&app).focus, NewPopup::ACCESS);
    app.on_event(key(KeyCode::Down));
    assert_eq!(form(&app).focus, NewPopup::BUTTON);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(form(&app).error.as_deref(), Some("Give the space a name."));
    // Public needs an address.
    app.perform(Action::Manage(Click::Flip(NewPopup::ACCESS)));
    app.perform(Action::Manage(Click::Slot(NewPopup::NAME)));
    type_text(&mut app, "Club");
    app.perform(Action::Manage(Click::Submit));
    assert_eq!(
        form(&app).error.as_deref(),
        Some("A public space needs an address.")
    );
    assert!(sent(&mut commands).is_empty());
    app.perform(Action::Manage(Click::Flip(NewPopup::ACCESS)));
    app.perform(Action::Manage(Click::Submit));
    let request = last_request(&app);
    assert_eq!(
        described(&mut commands),
        [format!("CreateSpace(request {request}, public: false)")]
    );
    assert_eq!(form(&app).busy, Some("Creating the space…"));
    // Made: the popup closes, and the space is selected as soon as it is listed.
    answer(
        &mut app,
        ManageEvent::SpaceCreated {
            request,
            result: Ok("!club:example.org".into()),
        },
    );
    assert!(app.modal.is_none());
    assert!(app.space.is_none());
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(SPACE, "Work", &[RATS], true),
        space("!club:example.org", "Club", &[], true),
    ]));
    assert_eq!(app.space.as_deref(), Some("!club:example.org"));
    assert_eq!(app.space_name().as_deref(), Some("Club"));
}

#[test]
fn changed_spaces_from_the_worker_are_followed() {
    let (mut app, _terminal, mut commands) = connected();
    app.select_space(Some(0));
    // Cheese is not in Work: nothing to take it out of.
    app.open_info(Some(1), None);
    assert!(info(&app).in_space.is_none());
    assert!(info(&app).can_add_to_space);
    assert!(!info(&app).rows().contains(&InfoRow::RemoveFromSpace));
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(SPACE, "Work", &[RATS, CHEESE], true),
        space(FUN, "Fun", &[], false),
    ]));
    assert_eq!(
        info(&app).in_space.as_ref().map(|space| space.id.as_str()),
        Some(SPACE)
    );
    assert!(info(&app).rows().contains(&InfoRow::RemoveFromSpace));
    // In every space it could be in: nowhere left to put it.
    assert!(!info(&app).can_add_to_space);
    app.on_event(key(KeyCode::Esc));

    // A space put into a space of the second level is deeper than the list goes:
    // it is not listed any more, but it was not left either.
    sent(&mut commands);
    with_space_info(&mut app, &mut commands, true);
    let mut deeper = space(FUN, "Fun", &["!inner:example.org"], false);
    deeper.level = 1;
    let mut inner = space("!inner:example.org", "Inner", &[SPACE], false);
    inner.level = 1;
    app.on_matrix(MatrixEvent::Spaces(vec![deeper, inner]));
    assert_eq!(info(&app).room_id, SPACE);
    app.on_event(key(KeyCode::Esc));
    app.on_matrix(MatrixEvent::Spaces(vec![
        space(SPACE, "Work", &[RATS], true),
        space(FUN, "Fun", &[], false),
    ]));

    // The info of a space we are no longer in closes.
    sent(&mut commands);
    with_space_info(&mut app, &mut commands, true);
    app.on_matrix(MatrixEvent::Spaces(vec![space(FUN, "Fun", &[], false)]));
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("You are no longer in that space")
    );
}

#[test]
fn the_info_of_a_space_we_are_no_longer_in_closes_however_deep_it_is() {
    const INNER: &str = "!inner:example.org";
    let (mut app, _terminal, mut commands) = connected();
    // Inner is deeper than the list goes, and Work still names it after we left.
    let spaces = || {
        vec![
            space(SPACE, "Work", &[RATS, INNER], true),
            space(FUN, "Fun", &[], false),
        ]
    };
    app.on_matrix(MatrixEvent::Spaces(spaces()));
    app.open_space_info(INNER, "Inner", None);
    app.on_matrix(MatrixEvent::Spaces(spaces()));
    assert_eq!(info(&app).room_id, INNER);
    // Another room's news is not this view's; nor is our own leaving, which its
    // answer ends.
    answer(
        &mut app,
        ManageEvent::Gone {
            room_id: RATS.into(),
        },
    );
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.wait_for(Pending::Leave, WayOut::Leave.busy());
    }
    answer(
        &mut app,
        ManageEvent::Gone {
            room_id: INNER.into(),
        },
    );
    assert_eq!(info(&app).room_id, INNER);
    if let Some(Modal::RoomInfo(info)) = &mut app.modal {
        info.answered(Pending::Leave);
    }
    sent(&mut commands);
    answer(
        &mut app,
        ManageEvent::Gone {
            room_id: INNER.into(),
        },
    );
    assert!(app.modal.is_none());
    assert_eq!(described(&mut commands), ["StopInfo"]);
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("You are no longer in that space")
    );
}

#[test]
fn the_name_of_a_space_is_made_safe_where_a_room_info_shows_it() {
    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Spaces(vec![space(
        SPACE,
        "Wo\u{1b}[31mrk",
        &[RATS],
        true,
    )]));
    app.select_space(Some(0));
    app.open_info(app.rooms.iter().position(|r| r.id == RATS), None);
    assert_eq!(
        info(&app)
            .in_space
            .as_ref()
            .map(|space| space.name.as_str()),
        Some("Wo[31mrk")
    );
}
