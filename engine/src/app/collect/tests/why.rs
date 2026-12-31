//! Why nothing came of an archive or of a summary, on every screen: the whole of it where there is
//! room, and in a low window the beginning of the reason.

use super::*;

/// The rows inside the window at this size, without its frame.
fn rows(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let frame = app
        .hits
        .last_rect_of(crate::ui::hit::HitId::Overlay)
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row = |y| -> String {
        let cells = frame.x + 1..frame.right() - 1;
        cells.map(|x| buffer[(x, y)].symbol()).collect()
    };
    let inside = frame.y + 1..frame.bottom() - 1;
    inside.map(|y| row(y).trim().to_owned()).collect()
}

const WHY: &str = "the server did not answer in time, and nothing was written";

fn failed_archive() -> App {
    let (mut app, _commands) = app();
    app.perform(Action::ArchiveRoom);
    let Some(Modal::Collect(Popup::Archive(popup))) = &mut app.modal else {
        panic!("no archive popup");
    };
    popup.stage = ArchiveStage::Failed(WHY.to_owned());
    app
}

fn not_loaded() -> App {
    let (mut app, _commands) = catching_up();
    app.on_matrix(crate::matrix::MatrixEvent::Collect(CollectEvent::Unread {
        request: 1,
        result: Err(WHY.to_owned()),
    }));
    app
}

#[test]
fn what_could_not_be_done_stands_before_the_reason_where_both_have_room() {
    for (mut app, what) in [
        (failed_archive(), "Could not archive the room"),
        (not_loaded(), "Could not load the messages"),
    ] {
        let shown = rows(&mut app, 80, 24);
        // One blank row, and the button.
        let (button, words) = shown.split_last().unwrap();
        assert_eq!(button, "Close");
        assert_eq!(words.join(" "), format!("{what}: {WHY} "), "{shown:#?}");
    }
}

#[test]
fn in_a_low_window_the_reason_comes_first_and_says_that_it_goes_on() {
    for mut app in [failed_archive(), not_loaded()] {
        assert_eq!(
            rows(&mut app, 22, 6),
            ["the server did", "not answer in…", "Close"]
        );
        assert_eq!(
            rows(&mut app, 41, 6),
            [
                "the server did not answer in time,",
                "and nothing was written",
                "Close"
            ]
        );
    }
}

/// The keys that scroll a summary do nothing before there is one.
#[test]
fn a_summary_begins_at_its_first_line_whatever_was_pressed_before() {
    let (mut app, _commands) = catching_up();
    app.on_event(key(KeyCode::PageDown));
    screen(&mut app);
    unread(&mut app, 1, 1, false);
    app.on_event(key(KeyCode::End));
    screen(&mut app);
    let request = app.take_summary_start().unwrap();
    let summary: Vec<String> = (1..=60).map(|n| format!("point {n}")).collect();
    app.on_summary(catchup::Done {
        id: request.id,
        outcome: Outcome::Summary(summary.join("\n")),
    });
    let shown = screen(&mut app);
    assert!(shown.contains("point 1 "), "{shown}");
}
