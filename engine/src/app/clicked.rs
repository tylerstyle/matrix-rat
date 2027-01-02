//! A button that is clicked has the focus, as if Tab had gone to it.
//!
//! What the user does brings the field or the button with the focus into sight
//! ([`crate::scroll::controls`]). A button that does not take it would go out of sight in a low
//! window as it is clicked: where it was scrolled into sight and is refused (there is no connection),
//! it has to be there to be clicked again. Most windows give it the focus with what the click does.
//! Here are those whose button does the same for a key that is pressed elsewhere in the window, where
//! the focus has to stay.
//!
//! (Not so where the focus on a button stands for a yes that has to be given with the keys: on the
//! pages of a window that ask whether to do something that cannot be undone. Nor with "I've saved it",
//! for the same reason: an Enter that comes later would close the window with the key that is shown
//! this once.)
//!
//! A click that its button does not take at all is refused: it moves neither the focus nor what is in
//! sight. So it is while an answer is waited for, and with "I've saved it" until that counts. (A click
//! that is taken and answered in the window is not refused. Its button has the focus, and Enter does
//! the same there as in the last field.)

use super::App;
use crate::action::Action;
use crate::devices::{Click, ExportForm, ImportForm, KeysStage};
use crate::modal::Modal;
use crate::recovery::{KEY_BUTTONS, SaveForm};
use crate::ui::hit::HitId;

impl App {
    /// A click on `hit` comes, which is what was meant: the button it is for has the focus from now on,
    /// if it takes the click.
    pub(super) fn focus_clicked_button(&mut self, hit: Option<HitId>) {
        let checks_a_file = self.keys_fs_checking_export() || self.keys_fs_checking_import();
        let is_connected = self.is_demo() || self.worker_live();
        let (focus, button, is_taken) = match (&mut self.modal, hit) {
            (Some(Modal::Report(form)), Some(HitId::ReportSubmit)) => {
                let button = form.submit_slot();
                (&mut form.focus, button, true)
            }
            (Some(Modal::Keys(popup)), Some(HitId::Do(Action::Devices(click)))) => {
                match (&mut popup.stage, click) {
                    (KeysStage::Export(form), Click::Confirm) => {
                        let is_free = form.request.is_none() && !checks_a_file;
                        (&mut form.focus, ExportForm::CONFIRM, is_free)
                    }
                    (KeysStage::Import(form), Click::Confirm) => {
                        let is_free = form.request.is_none() && !checks_a_file;
                        (&mut form.focus, ImportForm::CONFIRM, is_free)
                    }
                    (KeysStage::Key(shown), _) => {
                        let counts = shown.armed() && is_connected;
                        match &mut shown.save {
                            Some(save) if click == Click::Confirm => {
                                let is_free = save.request.is_none();
                                (&mut save.focus, SaveForm::CONFIRM, is_free)
                            }
                            None if click == Click::KeySaved => {
                                let had = shown.focus;
                                (&mut shown.focus, had, counts)
                            }
                            None => {
                                let button = KEY_BUTTONS.iter().position(|it| *it == click);
                                let button = button.unwrap_or(shown.focus);
                                (&mut shown.focus, button, true)
                            }
                            Some(_) => return,
                        }
                    }
                    _ => return,
                }
            }
            _ => return,
        };
        if is_taken {
            *focus = button;
        } else {
            self.click_is_refused();
        }
    }
}
