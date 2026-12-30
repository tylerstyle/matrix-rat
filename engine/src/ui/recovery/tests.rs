use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::modal::{Modal, RecoveryForm};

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
