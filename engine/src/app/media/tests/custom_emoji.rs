//! Custom emoji, small pictures in the middle of a text: when they are fetched, and that no popup
//! that goes over one takes it from the others.

use super::text;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{app_with, frame, key, kitty_cells, row_of, screen};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::images::Graphics;
use crate::images::testing::{decoded, kitty};
use crate::input::KeyCode;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::Message;

fn emote_fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::FetchEmotePicture { url } = command {
            seen.push(url);
        }
    }
    seen
}

/// A message with custom emoji `names` in its text (their pictures at
/// `mxc://example.org/<name>`) and a reaction made with `:party:`.
fn with_emoji(id: &str, names: &[&str]) -> Message {
    let html: String = names
        .iter()
        .map(|name| {
            format!("<img data-mx-emoticon src=\"mxc://example.org/{name}\" alt=\":{name}:\"> ")
        })
        .collect();
    Message {
        html: Some(format!("look {html}here")),
        reactions: vec![crate::model::Reaction {
            key: "mxc://example.org/party".into(),
            count: 3,
            own: false,
            failed: false,
        }],
        ..text(id, "look here")
    }
}

#[test]
fn custom_emoji_become_pictures_when_they_arrive() {
    let (mut app, mut terminal, mut commands) = app_with(kitty(), vec![with_emoji("1", &["blob"])]);
    // Their names until the pictures are there; both are asked for, once.
    assert!(screen(&terminal).contains("look :blob: here"));
    assert!(screen(&terminal).contains(" :?: 3 "));
    assert_eq!(
        emote_fetches(&mut commands),
        ["mxc://example.org/blob", "mxc://example.org/party"]
    );
    frame(&mut app, &mut terminal);
    assert!(emote_fetches(&mut commands).is_empty());
    assert!(kitty_cells(terminal.backend().buffer()).is_empty());

    // One arrives: the rows are laid out again, two cells kept for it and the
    // picture in them, the data travelling in the first.
    app.on_matrix(MatrixEvent::EmotePicture {
        url: "mxc://example.org/blob".into(),
        result: Ok(decoded(64, 64)),
    });
    frame(&mut app, &mut terminal);
    let row = row_of(&terminal, "look") as u16;
    assert!(!screen(&terminal).contains(":blob:"));
    let buffer = terminal.backend().buffer();
    let look = (0..buffer.area.width - 4)
        .find(|&x| (0..4).all(|n| buffer[(x + n, row)].symbol() == &"look"[n as usize..][..1]))
        .unwrap();
    // Right after "look ", where the name was.
    let cells = kitty_cells(buffer);
    assert_eq!(cells.len(), 2);
    assert_eq!((cells[0].0, cells[0].1), (look + 5, row));
    assert_eq!((cells[1].0, cells[1].1), (look + 6, row));
    assert!(cells[0].2.starts_with("\x1b_G"));
    assert_eq!(buffer[(look + 7, row)].symbol(), " ");
    assert_eq!(buffer[(look + 8, row)].symbol(), "h");
    // The reaction's picture failed: it keeps its name.
    app.on_matrix(MatrixEvent::EmotePicture {
        url: "mxc://example.org/party".into(),
        result: Err("could not be loaded".into()),
    });
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains(" :?: 3 "));
    assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
    assert!(emote_fetches(&mut commands).is_empty());
}

#[test]
fn a_screen_of_new_custom_emoji_is_fetched_a_few_at_a_time() {
    let names: Vec<String> = (0..20).map(|n| format!("e{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (mut app, mut terminal, mut commands) = app_with(kitty(), vec![with_emoji("1", &names)]);
    let first = emote_fetches(&mut commands);
    assert_eq!(first.len(), crate::images::EMOTE_IN_FLIGHT);
    frame(&mut app, &mut terminal);
    assert!(emote_fetches(&mut commands).is_empty());
    // Each answer lets one more go.
    app.on_matrix(MatrixEvent::EmotePicture {
        url: first[0].clone(),
        result: Ok(decoded(64, 64)),
    });
    frame(&mut app, &mut terminal);
    assert_eq!(emote_fetches(&mut commands).len(), 1);

    // Without kitty's protocol, none at all.
    for graphics in [Graphics::halfblocks(), Graphics::off()] {
        let (_app, terminal, mut commands) = app_with(graphics, vec![with_emoji("1", &names)]);
        assert!(emote_fetches(&mut commands).is_empty());
        assert!(screen(&terminal).contains(":e0:"));
    }
}

#[test]
fn a_custom_emoji_arriving_under_a_popup_is_sent_when_the_popup_is_gone() {
    let (mut app, mut terminal, _commands) = app_with(kitty(), vec![with_emoji("1", &["blob"])]);
    app.perform(Action::ToggleHelp);
    app.on_matrix(MatrixEvent::EmotePicture {
        url: "mxc://example.org/blob".into(),
        result: Ok(decoded(64, 64)),
    });
    frame(&mut app, &mut terminal);
    // Its cells are kept, but nothing went to the terminal under the popup.
    assert!(kitty_cells(terminal.backend().buffer()).is_empty());
    app.perform(Action::ToggleHelp);
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    assert_eq!(cells.len(), 2);
    assert!(cells[0].2.starts_with("\x1b_G"));
}

const BLOB: &str = "<img data-mx-emoticon src=\"mxc://example.org/blob\" alt=\":blob:\">";

/// A message whose text is `html`.
fn formatted(id: &str, html: String) -> Message {
    Message {
        html: Some(html),
        ..text(id, "text")
    }
}

fn blob_arrives(app: &mut App) {
    app.on_matrix(MatrixEvent::EmotePicture {
        url: "mxc://example.org/blob".into(),
        result: Ok(decoded(64, 64)),
    });
}

/// Cells that carry a picture's data to the terminal.
pub(super) fn transmissions(terminal: &Terminal<TestBackend>) -> Vec<(u16, u16)> {
    kitty_cells(terminal.backend().buffer())
        .into_iter()
        .filter(|cell| cell.2.starts_with("\x1b_G"))
        .map(|(x, y, _)| (x, y))
        .collect()
}

/// Draws a few more frames with nothing changed, as a clock or a sync would: the
/// picture neither goes to the terminal again nor is freed there, the cells in
/// view keep showing it, and no frame asks for another.
fn stays_put(app: &mut App, terminal: &mut Terminal<TestBackend>, shown: &[(u16, u16)]) {
    for _ in 0..3 {
        app.dirty = false;
        frame(app, terminal);
        assert!(!app.dirty);
        assert!(transmissions(terminal).is_empty());
        assert!(app.images.cleanup_sequence(false).is_empty());
        let cells: Vec<(u16, u16)> = kitty_cells(terminal.backend().buffer())
            .into_iter()
            .map(|(x, y, _)| (x, y))
            .collect();
        assert_eq!(cells, shown);
    }
}

/// The popup's rectangle on screen.
pub(super) fn completion_popup(
    app: &App,
    terminal: &Terminal<TestBackend>,
) -> ratatui::layout::Rect {
    let area = terminal.backend().buffer().area;
    (0..area.height)
        .flat_map(|y| (0..area.width).map(move |x| (x, y)))
        .find_map(|(x, y)| match app.hits.at_rect(x, y) {
            Some((rect, crate::ui::hit::HitId::Overlay)) => Some(rect),
            _ => None,
        })
        .expect("the completion popup is open")
}

#[test]
fn a_custom_emoji_under_the_completion_popup_leaves_its_data_to_a_copy_in_view() {
    // The same emoji twice: on the right of a line, and at the start of the next.
    let (mut app, mut terminal, _commands) = app_with(
        kitty(),
        vec![
            formatted("1", format!("{} {BLOB}", "a".repeat(30))),
            formatted("2", format!("{BLOB} and more")),
        ],
    );
    blob_arrives(&mut app);
    // A mention typed far to the right: the popup opens over the first one.
    app.on_matrix(MatrixEvent::RoomMembers {
        room_id: "!a".into(),
        members: vec![crate::complete::Member {
            user_id: "@alice:example.org".into(),
            display_name: "Alice".into(),
        }],
        can_mention_room: false,
    });
    app.perform(Action::Focus(Pane::Composer));
    for c in format!("{} @al", "b".repeat(28)).chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    app.dirty = false;
    frame(&mut app, &mut terminal);
    assert!(!app.dirty);
    let popup = completion_popup(&app, &terminal);
    let first = (
        row_of(&terminal, "aaaa") as u16,
        row_of(&terminal, "and more") as u16,
    );
    let cells = kitty_cells(terminal.backend().buffer());
    // Only the second one is in view, and it carries the data itself.
    assert_eq!(cells.len(), 2, "{}", screen(&terminal));
    assert_eq!(cells[0].1, first.1);
    assert!(!popup.contains(ratatui::layout::Position::new(cells[0].0, cells[0].1)));
    assert!(popup.y <= first.0 && first.0 < popup.bottom());
    assert_eq!(transmissions(&terminal), [(cells[0].0, cells[0].1)]);
    // Nothing was painted over, nothing is freed, nothing is sent again while
    // the popup stays.
    assert!(app.images.cleanup_sequence(false).is_empty());
    let shown = [(cells[0].0, cells[0].1), (cells[1].0, cells[1].1)];
    stays_put(&mut app, &mut terminal, &shown);

    // Closed: the first one shows too, without being sent again.
    app.on_event(key(KeyCode::Esc));
    app.dirty = false;
    frame(&mut app, &mut terminal);
    assert!(!app.dirty);
    assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
    assert!(transmissions(&terminal).is_empty());
    assert!(app.images.cleanup_sequence(false).is_empty());
}

#[test]
fn someone_newly_ignored_in_place_of_another_shows_no_emoji_pictures() {
    let message = Message {
        sender_id: Some("@alice:example.org".into()),
        ..formatted("1", format!("look {BLOB} here"))
    };
    let (mut app, mut terminal, _commands) = app_with(kitty(), vec![message]);
    app.ignored_users = ["@bob:example.org".to_owned()].into();
    blob_arrives(&mut app);
    frame(&mut app, &mut terminal);
    assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
    // The list changes with its length kept: Bob is not ignored any more, Alice is.
    app.ignored_users = ["@alice:example.org".to_owned()].into();
    frame(&mut app, &mut terminal);
    assert!(kitty_cells(terminal.backend().buffer()).is_empty());
    assert!(screen(&terminal).contains("look :blob: here"));
}

#[test]
fn a_custom_emoji_under_a_corner_pill_leaves_its_data_to_a_copy_in_view() {
    // The same emoji twice in the bottom line: at its start, where the pill of
    // newer messages being loaded goes, and further on.
    let (mut app, mut terminal, _commands) = app_with(
        kitty(),
        vec![formatted("1", format!("{BLOB} {} {BLOB}", "a".repeat(30)))],
    );
    app.timeline.loading_newer = true;
    blob_arrives(&mut app);
    app.dirty = false;
    frame(&mut app, &mut terminal);
    assert!(!app.dirty);
    let row = row_of(&terminal, "aaaa") as u16;
    assert!(screen(&terminal).contains("loading newer messages"));
    assert_eq!(
        row,
        row_of(&terminal, "loading newer messages") as u16,
        "{}",
        screen(&terminal)
    );
    let cells = kitty_cells(terminal.backend().buffer());
    // The first one is under the pill; the second one carries the data.
    assert_eq!(cells.len(), 2, "{}", screen(&terminal));
    assert!(cells.iter().all(|cell| cell.1 == row));
    assert_eq!(transmissions(&terminal), [(cells[0].0, row)]);
    assert!(app.images.cleanup_sequence(false).is_empty());
    let shown = [(cells[0].0, row), (cells[1].0, row)];
    stays_put(&mut app, &mut terminal, &shown);

    // Loaded: the first one shows too, without being sent again.
    app.timeline.loading_newer = false;
    app.dirty = false;
    frame(&mut app, &mut terminal);
    assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
    assert!(transmissions(&terminal).is_empty());
    assert!(app.images.cleanup_sequence(false).is_empty());
}
