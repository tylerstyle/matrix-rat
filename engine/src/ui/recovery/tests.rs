use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::modal::{Modal, RecoveryForm};
use crate::platform::Platform;
use crate::ui::hit::HitId;

#[test]
fn no_row_is_blank_while_words_are_missing() {
    for height in 7..=24 {
        let mut app = App::demo();
        app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let screen = terminal.backend().to_string();
        let blank = format!("│{}│", " ".repeat(68));
        let whole =
            screen.contains("This is a new device") && screen.contains("encrypted messages.");
        assert!(whole || !screen.contains(&blank), "{screen}");
        assert!(
            screen.contains("Unlock ") && screen.contains("Recovery key"),
            "{screen}"
        );
    }
}

/// Who typed the key wrongly pastes it next.
#[test]
fn the_button_that_pastes_stays_beside_a_long_error() {
    const ERROR: &str = "The homeserver could not be reached just now: the connection was closed \
                         before an answer came, and three more tries ended the same way";
    for width in [36, 60, 100] {
        for height in 7..=24 {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            let error = Some(ERROR.to_owned());
            let form = RecoveryForm {
                error,
                ..RecoveryForm::default()
            };
            app.modal = Some(Modal::Recovery(form));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let screen = terminal.backend().to_string();
            assert!(app.hits.rect_of(HitId::PasteText).is_some(), "{screen}");
            assert!(screen.contains("The homeserver could not"), "{screen}");
        }
    }
}
