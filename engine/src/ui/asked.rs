//! The questions of the windows, for the rules that hold for every window
//! (`crate::app::random`).

use super::hit::HitId;
use super::{modal, roominfo};
use crate::app::App;
use crate::keywords;
use crate::manage::{RoleChooser, SettingSubview, confirm_keys};
use crate::modal::Modal;
use crate::text::sanitize_line;

/// What the question that is open says about pressing again: the words that have to be on
/// the screen for a second press to be meant. (Not for a saved message with a reminder: its
/// question is a notice, which goes by itself.)
pub(crate) fn question_words(app: &App) -> Option<String> {
    let keys = |prompt: String| confirm_keys(&sanitize_line(&prompt)).to_owned();
    let last_admin = |chooser: &Option<RoleChooser>| {
        let asks = chooser.as_ref()?.confirm_last_admin;
        asks.then(|| roominfo::last_admin(app.key_bar).to_owned())
    };
    match app.modal.as_ref()? {
        Modal::Menu(menu) => {
            app.question()?;
            menu.items[menu.selected].confirm.map(str::to_owned)
        }
        Modal::Settings(_) => {
            app.question()?;
            // (What it says in the narrowest window, and in every other one.)
            Some(modal::logout_again(app.key_bar, 0).to_owned())
        }
        Modal::Keywords(popup) => {
            let keyword = popup.confirm.as_ref()?;
            Some(keys(keywords::confirm_prompt(keyword, app.key_bar)))
        }
        Modal::UserInfo(popup) => {
            let question = popup.confirm_prompt(app.key_bar).map(keys);
            question.or_else(|| last_admin(&popup.role_chooser))
        }
        Modal::RoomInfo(popup) => {
            if let Some(SettingSubview::Addresses { confirm_delete, .. }) = &popup.setting_view {
                // (Without the room's details the window only says that it waits for them.)
                let asks = confirm_delete.is_some() && popup.details.is_some();
                return asks.then(|| roominfo::short_confirm(app.key_bar).to_owned());
            }
            let question = roominfo::confirm_prompt(popup, app.key_bar).map(keys);
            question.or_else(|| last_admin(&popup.role_chooser))
        }
        Modal::New(form) => form.drop_asked.then(|| {
            // As many columns as the words have where they stand.
            let at = app.hits.rect_of(HitId::PopupEscape);
            let room = at.map_or(0, |at| usize::from(at.width).saturating_sub(2));
            roominfo::drop_words(app.key_bar, room).to_owned()
        }),
        _ => None,
    }
}
