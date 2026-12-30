use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::modal::{Modal, ReportForm};
use crate::ui::hit::{HitId, InputTarget};

const ERROR: &str = "The server did not take the report, for it has had too many of them in the \
                     last minutes: try again in a quarter of an hour";

/// The screen with a report that went wrong.
fn drawn(size: (u16, u16), focus: usize) -> (String, App) {
    let mut app = App::demo();
    let mut form = ReportForm::new(
        "!room:example.org".into(),
        "$event".into(),
        Some("@bob:example.org".into()),
        "Bob".into(),
        false,
    );
    form.focus = focus;
    form.error = Some(ERROR.into());
    app.modal = Some(Modal::Report(form));
    let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    (terminal.backend().to_string(), app)
}

#[test]
fn the_whole_of_what_went_wrong_can_be_read() {
    let (screen, _) = drawn((80, 24), ReportForm::REASON);
    for word in ERROR.split(' ') {
        assert!(screen.contains(word), "{word}\n{screen}");
    }
}

/// Somebody would be ignored without seeing it.
#[test]
fn whether_the_user_is_ignored_is_in_sight_in_the_lowest_window() {
    for height in 6..=24 {
        for focus in 0..3 {
            let (screen, app) = drawn((80, height), focus);
            assert!(
                screen.contains("Also ignore this user"),
                "{focus}\n{screen}"
            );
            assert!(screen.contains("The server did not"), "{focus}\n{screen}");
            let hit = match focus {
                0 => HitId::Input(InputTarget::ReportReason),
                1 => HitId::ReportIgnoreToggle,
                _ => HitId::ReportSubmit,
            };
            assert!(app.hits.rect_of(hit).is_some(), "{focus}\n{screen}");
        }
    }
}
