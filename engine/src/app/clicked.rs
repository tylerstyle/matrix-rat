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
//! pages of a window that ask whether to do something that cannot be undone.)

use super::App;
use crate::action::Action;
use crate::devices::{Click, ExportForm, ImportForm, KeysStage};
use crate::modal::{Modal, ReasonConfirmPopup};
use crate::recovery::{KEY_BUTTONS, SaveForm};
use crate::ui::hit::HitId;

impl App {
    /// A click on `hit` comes: the button it is for has the focus from now on.
    pub(super) fn focus_clicked_button(&mut self, hit: Option<HitId>) {
        let checks_a_file = self.keys_fs_checking_export() || self.keys_fs_checking_import();
        match (&mut self.modal, hit) {
            (Some(Modal::Report(form)), Some(HitId::ReportSubmit)) => {
                form.focus = form.submit_slot();
            }
            (Some(Modal::ReasonConfirm(form)), Some(HitId::ReasonConfirmBtn(true))) => {
                form.focus = ReasonConfirmPopup::CONFIRM;
            }
            (Some(Modal::Keys(popup)), Some(HitId::Do(Action::Devices(click)))) => {
                match (&mut popup.stage, click) {
                    (KeysStage::Export(form), Click::Confirm)
                        if form.request.is_none() && !checks_a_file =>
                    {
                        form.focus = ExportForm::CONFIRM;
                    }
                    (KeysStage::Import(form), Click::Confirm)
                        if form.request.is_none() && !checks_a_file =>
                    {
                        form.focus = ImportForm::CONFIRM;
                    }
                    (KeysStage::Key(shown), _) => match &mut shown.save {
                        Some(save) => {
                            if click == Click::Confirm && save.request.is_none() {
                                save.focus = SaveForm::CONFIRM;
                            }
                        }
                        None => {
                            let button = KEY_BUTTONS.iter().position(|it| *it == click);
                            shown.focus = button.unwrap_or(shown.focus);
                        }
                    },
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
