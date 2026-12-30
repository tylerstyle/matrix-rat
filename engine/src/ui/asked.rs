//! The questions of the windows, for the rules that hold for every window
//! (`crate::app::random`).

use super::hit::HitId;
use super::{login, roominfo, settings};
use crate::app::App;
use crate::app::question::About;
use crate::keywords;
use crate::manage::confirm_keys;
use crate::modal::Modal;
use crate::text::sanitize_line;

/// What the question that is open says about pressing again: the words that have to be on
/// the screen for a second press to be meant. (Not for a saved message with a reminder: its
/// question is a notice, which goes by itself.)
pub(crate) fn question_words(app: &App) -> Option<String> {
    let keys = |prompt: String| confirm_keys(&sanitize_line(&prompt)).to_owned();
    let touch = app.key_bar;
    match app.modal.as_ref()? {
        Modal::Menu(menu) => {
            app.question()?;
            menu.items[menu.selected].confirm.map(str::to_owned)
        }
        Modal::Login(form) => {
            // The room it has: the window stands on what covers everything else there. (The key
            // bar under it comes after that.)
            let mut targets = app.hits.entries().windows(2);
            let area = targets.find_map(|pair| match pair {
                [(area, HitId::Backdrop), (_, HitId::Overlay)] => Some(*area),
                _ => None,
            })?;
            login::logout_question(app, form, area)
        }
        Modal::Settings(_) => {
            app.question()?;
            // (What it says in the narrowest window, and in every other one.)
            Some(settings::logout_again(touch, 0).to_owned())
        }
        Modal::Keywords(_) => {
            let About::Keyword(keyword) = app.question()? else {
                return None;
            };
            Some(keys(keywords::confirm_prompt(keyword, touch)))
        }
        modal @ (Modal::UserInfo(_) | Modal::RoomInfo(_)) => match (app.question()?, modal) {
            (About::Row(question), Modal::UserInfo(popup)) => {
                popup.confirm_prompt(question, touch).map(keys)
            }
            (About::Row(question), Modal::RoomInfo(info)) => {
                Some(keys(roominfo::confirm_prompt(info, question, touch)))
            }
            (About::Address(_), _) => Some(roominfo::short_confirm(touch).to_owned()),
            (About::LastAdmin { .. }, _) => Some(roominfo::last_admin(touch).to_owned()),
            (
                About::Raise {
                    level, for_good, ..
                },
                _,
            ) => Some(roominfo::raise_words(*level, *for_good, touch)),
            _ => None,
        },
        Modal::New(_) => {
            app.question()?;
            // As many columns as the words have where they stand.
            let at = app.hits.rect_of(HitId::PopupEscape);
            let room = at.map_or(0, |at| usize::from(at.width).saturating_sub(2));
            Some(roominfo::drop_words(touch, room).to_owned())
        }
        _ => None,
    }
}
