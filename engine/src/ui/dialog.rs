//! The usual window: it says something, asks for something, and has buttons and a note.
//!
//! It is the short form of a [`Form`] for windows whose parts stand in the usual order, each
//! after a blank row. How it gives way on a low screen is said there.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::field::Field;
use super::form::{Form, News, Part, draw_form};
use super::pills::Pill;
use crate::app::App;
use crate::theme::Role;

pub(super) const DIALOG_WIDTH: u16 = 70;

/// A window made of some words, fields, buttons and a note below them.
#[derive(Default)]
pub(super) struct Dialog<'a> {
    pub title: &'a str,
    pub footer: &'a str,
    /// By paragraphs, an empty one for a blank row.
    pub body: Vec<(String, Role)>,
    pub fields: Vec<Field<'a>>,
    pub buttons: Vec<Pill<'a>>,
    /// It often quotes what the server said.
    pub note: Option<(String, Role)>,
    pub paste_text: bool,
}

pub(super) fn draw_dialog(frame: &mut Frame, app: &mut App, area: Rect, dialog: Dialog) {
    let styled = |(text, role): (String, Role)| (text, app.theme.style(role));
    let body = dialog.body.into_iter().map(styled).collect();
    let mut parts = vec![Part::Gap, Part::Words(body)];
    if !dialog.fields.is_empty() {
        parts.push(Part::Gap);
        parts.extend(dialog.fields.into_iter().map(Part::Field));
    }
    if !dialog.buttons.is_empty() {
        parts.extend([Part::Gap, Part::Buttons(dialog.buttons)]);
    }
    if let Some((text, role)) = dialog.note {
        let kept = 0;
        parts.extend([Part::Gap, Part::News(News { text, role, kept })]);
    }
    if dialog.paste_text {
        parts.push(Part::Paste);
    }
    let form = Form {
        width: DIALOG_WIDTH,
        title: dialog.title,
        footer: dialog.footer,
        parts,
    };
    draw_form(frame, app, area, form);
}

#[cfg(test)]
mod tests;
