//! What opens to find something: the find bar of a chat, the search in all rooms, the command
//! palette, and the list of completions over the message field.

use super::*;

#[test]
fn find_bar() {
    let mut app = App::demo();
    render(&mut app, 100, 30);
    app.perform(Action::Search);
    for c in "cache".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    insta::assert_snapshot!(render(&mut app, 100, 30));
    // Small windows: it shrinks, and below a minimum it is simply not drawn.
    for (width, height) in [(30, 8), (17, 5), (10, 3)] {
        render(&mut app, width, height);
    }
}

#[test]
fn command_palette() {
    let mut app = App::demo();
    app.perform(Action::OpenPalette);
    insta::assert_snapshot!(render(&mut app, 100, 30));
    insta::assert_snapshot!("command_palette_narrow", render(&mut app, 46, 16));
    for c in "rat".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    insta::assert_snapshot!("command_palette_filtered", render(&mut app, 100, 30));
}

#[test]
fn global_search() {
    use crate::matrix::SearchHit;
    use crate::modal::Modal;

    let mut app = App::demo();
    app.perform(Action::SearchEverywhere);
    insta::assert_snapshot!("global_search_empty", render(&mut app, 100, 30));

    if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
        s.query.set("deadline");
        s.active_query = "deadline".into();
        s.hits = vec![
            SearchHit {
                room_id: "!design:example.org".into(),
                event_id: "$1".into(),
                thread_root: None,
                room_name: "Design".into(),
                sender: "Nora".into(),
                date: "Today".into(),
                snippet: "We should keep the Friday deadline after all".into(),
            },
            SearchHit {
                room_id: "!ops:example.org".into(),
                event_id: "$2".into(),
                thread_root: None,
                room_name: "Ops & Releases".into(),
                sender: "Ben".into(),
                date: "12 Nov".into(),
                snippet: "Wait until everyone signs off on the release checklist before moving the deadline into next week".into(),
            },
        ];
        s.place.selected = 0;
    }
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

/// The search box says how far the fetch of older messages has got.
#[test]
fn global_search_history() {
    use crate::matrix::{HistoryRun, MatrixEvent, SearchHit};
    use crate::modal::Modal;

    let mut app = App::demo();
    app.perform(Action::SearchEverywhere);
    app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Waiting));
    let shown = render(&mut app, 100, 30);
    assert!(
        shown.contains("Searches messages on this device "),
        "{shown}"
    );
    assert!(shown.contains("Fetching older messages…"), "{shown}");
    let running = HistoryRun::Running {
        back_to: "28 Aug".into(),
    };
    app.on_matrix(MatrixEvent::SearchHistory(running.clone()));
    insta::assert_snapshot!("global_search_history_running", render(&mut app, 100, 30));
    app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Done {
        back_to: "28 Aug".into(),
    }));
    insta::assert_snapshot!("global_search_history_done", render(&mut app, 100, 30));
    app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Stopped));
    let shown = render(&mut app, 100, 30);
    assert!(
        shown.contains("Fetching older messages stopped; it goes on at the next start"),
        "{shown}"
    );

    // Matches while fetching: the note row says so.
    app.on_matrix(MatrixEvent::SearchHistory(running));
    let hit = SearchHit {
        room_id: "!design:example.org".into(),
        event_id: "$1".into(),
        thread_root: None,
        room_name: "Design".into(),
        sender: "Nora".into(),
        date: "Today".into(),
        snippet: "We should keep the Friday deadline after all".into(),
    };
    if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
        s.query.set("deadline");
        s.active_query = "deadline".into();
        s.hits = vec![hit.clone()];
    }
    let shown = render(&mut app, 100, 30);
    assert!(
        shown.contains("Still fetching older messages: search again later for more"),
        "{shown}"
    );
    // The search's own note asks the user to do something: it wins.
    if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
        s.note = Some("Showing the newest 200 matches — refine your search".into());
    }
    let shown = render(&mut app, 100, 30);
    assert!(shown.contains("Showing the newest 200 matches"), "{shown}");
    assert!(!shown.contains("Still fetching"), "{shown}");
    // No matches while fetching.
    if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
        s.note = None;
        s.hits.clear();
    }
    let shown = render(&mut app, 100, 30);
    assert!(
        shown.contains("no matches yet; still fetching older messages"),
        "{shown}"
    );
    // Done: no note, a plain "no matches".
    app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Done {
        back_to: "28 Aug".into(),
    }));
    let shown = render(&mut app, 100, 30);
    assert!(shown.contains("  no matches "), "{shown}");
    if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
        s.hits = vec![hit];
    }
    let shown = render(&mut app, 100, 30);
    assert!(!shown.contains("Still fetching"), "{shown}");
    // Logged out: back to what the box said before.
    app.reset_session();
    assert_eq!(app.history_run, HistoryRun::Off);
}

/// The notes under the search were cut at the edge of a phone, where they say what to do.
#[test]
fn a_note_of_the_search_in_all_rooms_can_be_read_whole_on_a_phone() {
    use crate::matrix::{HistoryRun, MatrixEvent, SearchHit};
    use crate::modal::Modal;
    use crate::ui::hit::HitId;

    let mut app = App::demo();
    app.perform(Action::SearchEverywhere);
    // The words inside the window, one blank between two of them.
    let words = |app: &mut App, columns: u16, rows: u16| {
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let window = app.hits.last_rect_of(HitId::Overlay).unwrap();
        let buffer = terminal.backend().buffer();
        let inside = |y| cells_text(buffer, y, window.x + 1..window.right() - 1);
        let lines: Vec<String> = (window.y + 1..window.bottom() - 1).map(inside).collect();
        let lines = lines.join(" ");
        lines.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let stopped = "Fetching older messages stopped; it goes on at the next start";
    app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Stopped));
    for columns in [41, 80] {
        let shown = words(&mut app, columns, 24);
        assert!(shown.contains(stopped), "{columns} columns: {shown}");
    }
    app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Running {
        back_to: "28 Aug".into(),
    }));
    for (note, said) in [
        (
            None,
            "Still fetching older messages: search again later for more",
        ),
        (
            Some("Showing the newest 200 matches — refine your search"),
            "Showing the newest 200 matches — refine your search",
        ),
    ] {
        if let Some(Modal::GlobalSearch(search)) = &mut app.modal {
            search.query.set("deadline");
            search.active_query = "deadline".into();
            search.note = note.map(str::to_owned);
            search.hits = vec![SearchHit {
                room_id: "!design:example.org".into(),
                event_id: "$1".into(),
                thread_root: None,
                room_name: "Design".into(),
                sender: "Nora".into(),
                date: "Today".into(),
                snippet: "The deadline is on Friday".into(),
            }];
        }
        for (columns, rows) in [(41, 24), (41, 12), (80, 24)] {
            let shown = words(&mut app, columns, rows);
            assert!(shown.contains(said), "{columns}x{rows}: {shown}");
            assert!(shown.contains("Design"), "{columns}x{rows}: {shown}");
        }
    }
}

#[test]
fn composer_completions() {
    let mut app = App::demo();
    for c in "hey @".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    insta::assert_snapshot!(render(&mut app, 100, 30));
}
