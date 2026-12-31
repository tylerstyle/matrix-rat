//! Room info before its details have come, and where they do not come. What the room list knows of
//! the room is enough for a few rows, and each of them can be pressed.

use super::*;
use crate::app::worker_restart::WorkerState;
use crate::manage::Click;
use crate::matrix::SpaceEdit;
use crate::ui::hit::HitId;
use std::collections::BTreeMap;

const WHY: &str = "Could not load the details";
const OFFLINE: &str = "Not connected";
const WORK: &str = "!work:example.org";

/// All the rows that there can be without details: those of a room that is in one of our spaces and
/// could be put into another.
const ROWS: [InfoRow; 7] = [
    InfoRow::Favourite,
    InfoRow::LowPriority,
    InfoRow::Pinned,
    InfoRow::Gallery,
    InfoRow::AddToSpace,
    InfoRow::RemoveFromSpace,
    InfoRow::Leave,
];

fn opened() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = connected();
    let mut work = space(WORK, "Work", 0);
    (work.rooms, work.children) = (vec![ROOM.into()], vec![ROOM.into()]);
    work.can_edit = true;
    let mut fun = space("!fun:example.org", "Fun", 0);
    fun.can_edit = true;
    app.on_matrix(MatrixEvent::Spaces(vec![work, fun]));
    app.select_space(Some(0));
    let at = app.rooms.iter().position(|room| room.id == ROOM);
    app.open_info(at, None);
    assert_eq!(info(&app).rows().to_vec(), ROWS);
    sent(&mut commands);
    (app, terminal, commands)
}

fn did_not_come(app: &mut App) {
    answer(
        app,
        ManageEvent::Info {
            room_id: ROOM.into(),
            result: Err(WHY.into()),
        },
    );
}

fn press(app: &mut App, terminal: &mut Terminal<TestBackend>, row: InfoRow) {
    let at = ROWS.iter().position(|it| *it == row).unwrap();
    let line = lines(app, terminal).1[&at];
    app.clicks_apart();
    app.on_event(click(50, line));
}

/// What is on the screen, and the line that each row is on.
fn lines(app: &mut App, terminal: &mut Terminal<TestBackend>) -> (String, BTreeMap<usize, u16>) {
    let text = screen(app, terminal);
    let lines = app.hits.entries().iter();
    let lines = lines.filter_map(|(rect, hit)| match hit {
        HitId::Do(Action::Manage(Click::Row(at))) => Some((*at, rect.y)),
        _ => None,
    });
    (text, lines.collect())
}

/// Whatever a row does, asks or cannot do: a second press at the same place is for the same row,
/// and it says that the details are loading as long as they are, and no longer.
#[test]
fn no_row_moves_where_one_is_pressed_without_details() {
    let mut wrong = Vec::new();
    let mut stayed = Vec::new();
    for (live, failed) in [(true, true), (true, false), (false, true), (false, false)] {
        for (at, row) in ROWS.into_iter().enumerate() {
            let (mut app, mut terminal, _commands) = opened();
            if failed {
                did_not_come(&mut app);
            }
            if !live {
                app.worker_state = WorkerState::Stopped;
            }
            let (_, before) = lines(&mut app, &mut terminal);
            assert_eq!(before.len(), ROWS.len());
            press(&mut app, &mut terminal, row);
            if !matches!(app.modal, Some(Modal::RoomInfo(_))) {
                // It leads to a window of its own.
                continue;
            }
            stayed.push((live, row));
            let (text, after) = lines(&mut app, &mut terminal);
            // (The words of a question may cover other rows.)
            let moved = after.iter().any(|(at, line)| before[at] != *line);
            if moved || !after.contains_key(&at) || text.contains("Loading…") == failed {
                wrong.push(format!("{row:?}, live: {live}, failed: {failed}\n{text}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for row in [InfoRow::Favourite, InfoRow::LowPriority] {
        assert!(stayed.contains(&(true, row)) && stayed.contains(&(false, row)));
    }
    assert!(stayed.contains(&(true, InfoRow::RemoveFromSpace)));
    assert!(stayed.contains(&(true, InfoRow::Leave)));
}

#[test]
fn what_went_wrong_goes_with_the_next_press_and_why_there_are_no_details_does_not() {
    let (mut app, mut terminal, mut commands) = opened();
    did_not_come(&mut app);
    find(&screen(&mut app, &mut terminal), WHY);
    app.worker_state = WorkerState::Stopped;
    press(&mut app, &mut terminal, InfoRow::Favourite);
    find(&screen(&mut app, &mut terminal), OFFLINE);

    app.worker_state = WorkerState::Running;
    press(&mut app, &mut terminal, InfoRow::Favourite);
    find(&screen(&mut app, &mut terminal), "Saving…");
    assert_eq!(sent(&mut commands).len(), 1);
    changed(&mut app, Change::Favourite(true), Ok(()));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains(OFFLINE), "{text}");
    find(&text, WHY);
}

#[test]
fn what_was_done_is_told_though_the_details_did_not_come() {
    let (mut app, mut terminal, mut commands) = opened();
    did_not_come(&mut app);
    press(&mut app, &mut terminal, InfoRow::RemoveFromSpace);
    find(&screen(&mut app, &mut terminal), "again to remove");
    press(&mut app, &mut terminal, InfoRow::RemoveFromSpace);
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::EditSpace { .. }]
    ));
    let request = app.manage.requests;
    answer(
        &mut app,
        ManageEvent::SpaceEdited {
            request,
            space_id: WORK.into(),
            child_id: ROOM.into(),
            edit: SpaceEdit::Remove,
            result: Ok(()),
        },
    );
    // (The toast says it too.)
    app.toast = None;
    find(&screen(&mut app, &mut terminal), "Took Rats out of Work");
}

#[test]
fn why_there_were_no_details_goes_when_they_come_and_what_else_went_wrong_does_not() {
    let (mut app, mut terminal, _commands) = opened();
    // Before the first ones, and where they could not be brought up to date.
    for _ in 0..2 {
        did_not_come(&mut app);
        find(&screen(&mut app, &mut terminal), WHY);
        tell(&mut app, details());
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains(WHY), "{text}");
    }

    let (mut app, mut terminal, _commands) = opened();
    did_not_come(&mut app);
    app.worker_state = WorkerState::Stopped;
    press(&mut app, &mut terminal, InfoRow::Favourite);
    tell(&mut app, details());
    find(&screen(&mut app, &mut terminal), OFFLINE);
}

/// The screen becomes so small that the question has no room: it is over, and what the window told
/// before it asked is told again.
#[test]
fn a_window_that_can_no_longer_ask_tells_why_there_are_no_details() {
    let mut over = 0;
    for size in (22..=60).flat_map(|width| (6..=8).map(move |height| (width, height))) {
        let (mut app, mut terminal, _commands) = opened();
        did_not_come(&mut app);
        press(&mut app, &mut terminal, InfoRow::Leave);
        find(&screen(&mut app, &mut terminal), "again to leave");
        app.take_dirty();
        let mut small = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        screen(&mut app, &mut small);
        if app.window_asks().is_some() {
            continue;
        }
        over += 1;
        assert!(app.take_dirty(), "{size:?}");
        let text = screen(&mut app, &mut small);
        assert!(text.contains("Could not"), "{size:?}\n{text}");
    }
    assert!(over > 0, "there was room everywhere");
}
