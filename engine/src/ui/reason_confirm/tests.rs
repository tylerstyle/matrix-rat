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
