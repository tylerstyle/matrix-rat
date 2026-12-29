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
