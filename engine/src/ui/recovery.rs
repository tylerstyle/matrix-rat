//! The window in which a new device takes the recovery key.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::field::Field;
use super::form::{Form, News, Part, draw_form, most_rows};
use super::hit::{HitId, InputTarget};
use super::pills::{Pill, rows_of};
use super::text_popup::room_for_text;
use crate::action::Action;
use crate::app::App;
use crate::modal::RecoveryForm;
use crate::text::{sanitize_line, wrap_at_spaces};
use crate::theme::Role;

const WIDTH: u16 = 70;
const UNLOCK: &str = " Unlock ";
const LATER: &str = " Later ";

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, form: &mut RecoveryForm) {
    // The key of the identity before opens nothing that would verify this device.
    let explanation = if app.verify.security.is_some_and(|now| now.replaced) {
        "Your account's identity was replaced. Enter the recovery key (or passphrase) made after \
         that: the one from before does not fit any more."
    } else {
        "This is a new device. Enter your recovery key (or passphrase) so it can read your \
         encrypted messages."
    };
    let paste = app.platform.is_browser() && !form.busy;
    let (text, role) = match (&form.error, form.busy) {
        (_, true) => ("Unlocking…".to_owned(), Role::Muted),
        (Some(error), false) => (error.clone(), Role::Error),
        (None, false) => (String::new(), Role::Muted),
    };
    // On the lowest screen of a phone the button that pastes has more use than the first words of
    // a sentence, and the title says what it is for.
    let room = room_for_text(area, WIDTH);
    let news = match text.is_empty() {
        true => 0,
        false => wrap_at_spaces(&sanitize_line(&text), room.into()).len(),
    };
    let others = 1 + usize::from(rows_of(&[UNLOCK, LATER], room)) + news + 1;
    let mut words = vec![(explanation.to_owned(), app.theme.style(Role::Muted))];
    if paste && usize::from(most_rows(area)) <= others {
        words.clear();
    }
    let key = Field::new("Recovery key", &mut form.key, InputTarget::Recovery);
    let buttons = if form.busy {
        // Their row stays: nothing moves while the key is tried.
        Part::Gap
    } else {
        Part::Buttons(vec![
            Pill::with_focus(UNLOCK, HitId::Do(Action::RecoverySubmit), true),
            Pill::with_focus(LATER, HitId::Do(Action::CloseModal), false),
        ])
    };
    let mut parts = vec![
        Part::Gap,
        Part::Words(words),
        Part::Gap,
        Part::Field(key.focused(true).waiting(form.busy)),
        Part::Gap,
        buttons,
        Part::Gap,
        Part::News(News {
            text,
            role,
            kept: if paste { 2 } else { 3 },
        }),
    ];
    if paste {
        parts.push(Part::Paste);
    }
    let form = Form {
        width: WIDTH,
        title: "Unlock encrypted history",
        footer: "Enter unlock · Esc later",
        parts,
    };
    draw_form(frame, app, area, form);
}

#[cfg(test)]
mod tests;
