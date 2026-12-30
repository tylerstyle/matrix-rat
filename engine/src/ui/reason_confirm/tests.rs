use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::modal::{Modal, ReasonConfirmPopup};
use crate::ui::hit::HitId;

#[test]
fn both_buttons_are_there_in_the_narrowest_window() {
    for width in 22..=80 {
        let mut app = App::demo();
        let room = "!room:example.org".to_owned();
        let popup = ReasonConfirmPopup::kick(room, "@bob:example.org".into(), "Bob".into());
        app.modal = Some(Modal::ReasonConfirm(popup));
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for yes in [true, false] {
            let at = app.hits.rect_of(HitId::ReasonConfirmBtn(yes));
            let screen = terminal.backend();
            assert!(
                at.is_some_and(|at| at.width > 5),
                "{width}, {yes}\n{screen}"
            );
        }
    }
}

/// On a phone with its keyboard open the question takes two lines, and there is room for one.
/// From 27 columns on both buttons stand in one row.
#[test]
fn whom_it_is_about_is_in_sight_on_a_low_screen() {
    for width in 27..=60 {
        let mut app = App::demo();
        let room = "!room:example.org".to_owned();
        let popup = ReasonConfirmPopup::kick(room, "@eve:example.org".into(), "Eve Adams".into());
        app.modal = Some(Modal::ReasonConfirm(popup));
        let mut terminal = Terminal::new(TestBackend::new(width, 7)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Eve Adams"), "{width}\n{screen}");
        assert!(screen.contains("Remove this"), "{width}\n{screen}");
    }
}
