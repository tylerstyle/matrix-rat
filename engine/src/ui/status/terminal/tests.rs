use super::RESTART_PILL;
use crate::action::Action;
use crate::app::App;
use crate::ui::hit::HitId;

/// The Restart pill of a stopped connection was not counted, so that the end of what
/// stood after it was cut; and what did not fit took the place of the pill. The gap after
/// a reminder was not counted either, without which it is not drawn.
#[test]
fn the_status_line_says_all_of_it_whole_and_keeps_restart_of_a_stopped_connection() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    type Case = (&'static str, fn(&mut App), &'static str, Option<HitId>);
    let cases: [Case; 4] = [
        ("nothing else", |_| {}, "", None),
        (
            "do not disturb",
            |app| app.do_not_disturb = true,
            "do not disturb",
            None,
        ),
        (
            "a reminder",
            |app| {
                app.bookmarks
                    .store
                    .add(crate::saved::SavedItem {
                        room_id: "rust".into(),
                        event_id: "$e1".into(),
                        thread: None,
                        saved_at: 0,
                        remind_at: Some(0),
                        done: false,
                    })
                    .unwrap();
            },
            "1 ",
            Some(HitId::ReminderDue),
        ),
        (
            "encryption",
            |app| {
                app.verify.security = Some(crate::matrix::Security {
                    identity: crate::matrix::Identity::Missing,
                    device: crate::matrix::DeviceTrust::Unverified,
                    ..Default::default()
                });
            },
            "encryption",
            Some(HitId::Do(Action::StartVerification)),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, set, words, hit) in cases {
        for width in 24..=110u16 {
            for (stopped, height) in [(true, 4), (true, 24), (false, 24)] {
                let mut app = App::demo();
                if stopped {
                    app.on_worker_crashed(false);
                    app.toast = None;
                }
                set(&mut app);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| crate::ui::draw(frame, &mut app))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let rows = crate::ui::status::height(&app, width, height);
                let lines: Vec<String> = (height - rows..height)
                    .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                    .collect();
                let restart = lines[0].contains("✕")
                    && lines[0].contains(RESTART_PILL)
                    && app.hits.rect_of(HitId::WorkerRestart).is_some();
                // In a window this low there is one row, and Restart comes first.
                let whole = height < 5
                    || lines.iter().any(|line| line.contains(words))
                        && hit.is_none_or(|hit| app.hits.rect_of(hit).is_some());
                let blank = lines.iter().any(|line| line.trim().is_empty());
                if restart != stopped || !whole || blank {
                    wrong.push(format!("{name}, {width}x{height}: {lines:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The rows of the status line in a window of this size, without what stands above them.
fn rows(app: &mut App, width: u16, window: u16) -> Vec<String> {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let height = crate::ui::status::height(app, width, window);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    app.hits.clear();
    terminal
        .draw(|frame| {
            let area = frame.area();
            crate::ui::status::draw(frame, app, area);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

/// What stands under the clicks for `hit`.
fn clicked(app: &App, rows: &[String], hit: HitId) -> String {
    let mut words = String::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, letter) in row.chars().enumerate() {
            if app.hits.at(x as u16, y as u16) == Some(hit) {
                words.push(letter);
            }
        }
    }
    words
}

fn remind(app: &mut App) {
    app.bookmarks
        .store
        .add(crate::saved::SavedItem {
            room_id: "rust".into(),
            event_id: "$e1".into(),
            thread: None,
            saved_at: 0,
            remind_at: Some(0),
            done: false,
        })
        .unwrap();
}

fn not_verified(app: &mut App) {
    app.verify.security = Some(crate::matrix::Security {
        identity: crate::matrix::Identity::Present,
        device: crate::matrix::DeviceTrust::Unverified,
        ..Default::default()
    });
}

/// The reminder took its long words where they fitted by themselves. A low window has one row
/// for the line: there the note after it was cut. In others the line took a second row that it
/// did not need, and the note was broken in two.
#[test]
fn a_reminder_is_said_shorter_before_the_note_after_it_is_cut() {
    for (window, width) in [4, 24]
        .into_iter()
        .flat_map(|at| (40..=200).map(move |w| (at, w)))
    {
        let mut app = App::demo();
        app.session_unsaved = true;
        remind(&mut app);
        let rows = rows(&mut app, width, window);
        let has = |words| rows.iter().any(|row| row.contains(words));
        assert!(
            has("session not saved: trying again") && (has("1 due") || has("1 reminder due")),
            "{width} by {window}: {rows:?}"
        );
    }
}

/// With its long words there was no room for the notice, which then had the line alone: a
/// narrower window said more.
#[test]
fn a_reminder_is_said_shorter_before_it_gives_way_to_what_waits() {
    for width in 36..=200 {
        let mut app = App::demo();
        remind(&mut app);
        not_verified(&mut app);
        let rows = rows(&mut app, width, 24);
        for words in ["●", "1 ", " due", "verify"] {
            assert!(rows[0].contains(words), "{width}: {rows:?}");
        }
    }
}

/// On two rows, a click on any word went to the reminder.
#[test]
fn on_two_rows_only_the_words_of_the_reminder_open_it() {
    let mut two = 0;
    for width in 24..=60 {
        let mut app = App::demo();
        app.do_not_disturb = true;
        app.session_unsaved = true;
        remind(&mut app);
        let rows = rows(&mut app, width, 24);
        if rows.len() == 2 {
            two += 1;
            let words = clicked(&app, &rows, HitId::ReminderDue);
            let said = ["1 reminder due", "1 due"].contains(&words.as_str());
            assert!(said, "{width}: {words:?} in {rows:?}");
        }
    }
    assert!(two > 10, "{two} widths with two rows");
}

/// Everything there may be to say, in every combination, from a phone's width on: it is
/// there in full, on one row or on two. Where there is no room for that, what waits for an
/// answer has them to itself; Restart of a connection that has stopped is always there.
#[test]
fn nothing_the_status_line_has_to_say_is_cut_where_it_has_room() {
    type Set = fn(&mut App);
    // Each with its words, the shortest last.
    let things: [(Set, &[&str]); 4] = [
        (|app| app.do_not_disturb = true, &["do not disturb"]),
        (remind, &["1 reminder due", "1 due"]),
        (
            |app| app.session_unsaved = true,
            &["session not saved: trying again"],
        ),
        (
            not_verified,
            &["⚠ unverified device — verify", "⚠ verify device"],
        ),
    ];
    let mut wrong = Vec::new();
    for combination in 0..1u32 << (things.len() + 1) {
        let here = |at: usize| combination & 1 << at != 0;
        let stopped = here(things.len());
        let mut app = App::demo();
        if stopped {
            // First of all: it clears what waits.
            app.on_worker_crashed(false);
            app.toast = None;
        }
        let said: Vec<_> = (0..things.len()).filter(|at| here(*at)).collect();
        for at in &said {
            things[*at].0(&mut app);
        }
        // Without what waits, which has a row to itself.
        let short = |at: &&usize| **at < 3;
        let short = said.iter().filter(short).map(|at| things[*at].1);
        let short: usize = short.map(|words| 2 + words[words.len() - 1].len()).sum();
        for width in 40..=200 {
            let rows = rows(&mut app, width, 24);
            let all = rows.join(" ");
            let has = |at: usize| things[at].1.iter().any(|words| all.contains(words));
            let alone = here(3) && rows.len() == 2 || !all.contains(['●', '✕']);
            // Under a stopped connection there is one row, with a blank column at each end.
            let room = !stopped || short <= usize::from(width);
            let ok = if here(3) && alone {
                has(3)
            } else {
                !room || said.iter().all(|at| has(*at))
            };
            let restart = clicked(&app, &rows, HitId::WorkerRestart) == RESTART_PILL;
            if !ok || restart != stopped {
                wrong.push(format!("{width}, {said:?}: {rows:?}"));
            }
        }
    }
    let some = &wrong[..wrong.len().min(20)];
    assert!(wrong.is_empty(), "{}", some.join("\n"));
}

/// The connection in short words leaves room for more than a reminder on the only row.
#[test]
fn a_very_low_window_shows_what_waits_beside_restart_and_a_reminder() {
    let mut app = App::demo();
    app.on_worker_crashed(false);
    app.toast = None;
    remind(&mut app);
    not_verified(&mut app);
    for width in 31..=120 {
        let rows = rows(&mut app, width, 4);
        assert_eq!(rows.len(), 1);
        let seen = |hit| clicked(&app, &rows, hit);
        assert_eq!(
            seen(HitId::WorkerRestart),
            RESTART_PILL,
            "{width}: {rows:?}"
        );
        assert!(
            seen(HitId::ReminderDue).starts_with("1 "),
            "{width}: {rows:?}"
        );
        let waits = seen(HitId::Do(Action::StartVerification));
        assert!(waits.starts_with('⚠'), "{width}: {rows:?}");
    }
}

/// With a notice under it, Restart stands one row above the last, which a high window reaches.
/// Where one covers a part of the pill, the place is the window's, not both.
#[test]
fn restart_is_beside_a_window_or_not_there() {
    use crate::modal::{LoginForm, Modal};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut partly = 0;
    for width in 90..=150u16 {
        for height in 8..=14u16 {
            let mut app = App::demo();
            app.on_worker_crashed(false);
            app.toast = None;
            app.do_not_disturb = true;
            remind(&mut app);
            not_verified(&mut app);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut draw = |app: &mut App| {
                terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            };
            draw(&mut app);
            let pill = app.hits.rect_of(HitId::WorkerRestart).unwrap();
            app.modal = Some(Modal::Login(LoginForm::new(None)));
            draw(&mut app);
            let window = app.hits.last_rect_of(HitId::Overlay).unwrap();
            let covered = pill.intersects(window);
            partly += usize::from(covered && pill.x < window.x);
            for cell in pill.columns() {
                let restarts = app.hits.at(cell.x, cell.y) == Some(HitId::WorkerRestart);
                assert_eq!(restarts, !covered, "{width}x{height}, column {}", cell.x);
            }
        }
    }
    assert!(partly > 0, "no window covers only a part of it");
}
