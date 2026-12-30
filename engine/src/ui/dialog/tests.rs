use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::action::Action;
use crate::app::App;
use crate::devices::{Click, ExportForm, KeysPopup, KeysStage};
use crate::modal::Modal;
use crate::ui::hit::{HitId, InputTarget};

/// The screen with the window that writes the message keys into a file, after that went wrong.
fn export(height: u16, focus: usize) -> (String, App) {
    let mut app = App::demo();
    let mut form = ExportForm::new(std::path::Path::new("/home/alice/keys.txt"));
    form.focus = focus;
    form.error = Some("There is no room left on the disk.".into());
    app.modal = Some(Modal::Keys(Box::new(KeysPopup {
        stage: KeysStage::Export(form),
        focus: None,
    })));
    let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    (terminal.backend().to_string(), app)
}

/// Enter would seem to do nothing.
#[test]
fn what_went_wrong_is_in_sight_in_a_low_window_and_so_is_the_focus() {
    for height in 7..=24 {
        for focus in 0..5 {
            let (screen, app) = export(height, focus);
            assert!(
                screen.contains("There is no room left"),
                "{focus}\n{screen}"
            );
            let hit = match focus {
                ExportForm::CONFIRM => HitId::Do(Action::Devices(Click::Confirm)),
                ExportForm::CANCEL => HitId::Do(Action::Devices(Click::Cancel)),
                slot => HitId::Input(InputTarget::Devices(slot)),
            };
            let at = app.hits.rect_of(hit);
            assert!(at.is_some_and(|at| !at.is_empty()), "{focus}\n{screen}");
        }
    }
}
