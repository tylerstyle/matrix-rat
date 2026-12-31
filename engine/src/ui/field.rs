//! A field to type into, one row high: its label, what is typed, and a line to its end.
//!
//! [`form_field`] does all there is to do for one: it draws it, takes its clicks and puts the
//! cursor into it. A click on the label gives the field the focus and leaves the cursor where
//! it is in the text; a click on the text puts it there.
//!
//! What is typed after a mark and not after a label (a search, a filter, the reason in a list of
//! members) is drawn where it stands: it has the width of its list, and marks of its own.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};

use super::hit::{HitId, HitMap, InputTarget};
use crate::lineedit::LineEdit;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};

/// The columns of a field's label.
pub(super) const FIELD_LABEL: usize = 13;

/// A field of a window.
pub(super) struct Field<'a> {
    label: &'a str,
    value: &'a mut LineEdit,
    /// Which field it is to the clicks.
    target: InputTarget,
    focused: bool,
    masked: bool,
    waiting: bool,
    picker: bool,
    /// Stands before what is typed.
    mark: &'a str,
    hint: &'a str,
}

impl<'a> Field<'a> {
    pub(super) fn new(label: &'a str, value: &'a mut LineEdit, target: InputTarget) -> Self {
        Self {
            label,
            value,
            target,
            focused: false,
            masked: false,
            waiting: false,
            picker: false,
            mark: "",
            hint: "",
        }
    }

    /// Whether what is typed goes into it.
    pub(super) fn focused(self, focused: bool) -> Self {
        Self { focused, ..self }
    }

    /// Whether dots stand for what is typed.
    pub(super) fn masked(self, masked: bool) -> Self {
        Self { masked, ..self }
    }

    /// Whether it takes nothing just now, for something is being done with what is in it: it
    /// has no focus then, and no clicks.
    pub(super) fn waiting(self, waiting: bool) -> Self {
        Self { waiting, ..self }
    }

    /// Whether a click anywhere on it opens the browser's choice of files. Nothing is typed
    /// into it then: there is no cursor in it.
    pub(super) fn picker(self, picker: bool) -> Self {
        Self { picker, ..self }
    }

    /// What belongs before that which is typed, and is not typed: the `#` of an address.
    pub(super) fn mark(self, mark: &'a str) -> Self {
        Self { mark, ..self }
    }

    /// What stands in it while it is empty and has not the focus.
    pub(super) fn hint(self, hint: &'a str) -> Self {
        Self { hint, ..self }
    }

    /// Whether it has the focus, and takes what is typed.
    pub(super) fn has_focus(&self) -> bool {
        self.focused && !self.waiting
    }
}

/// Draws a field on `row`, takes its clicks, and puts the cursor into it where it has the focus.
pub(super) fn form_field(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    row: Rect,
    field: Field,
) {
    if row.is_empty() {
        return;
    }
    let focused = field.has_focus();
    let before = FIELD_LABEL + width(field.mark);
    let room = usize::from(row.width).saturating_sub(before + 1);
    let view = field.value.view(room, field.masked);
    let hint = match field.value.is_empty() && !focused {
        true => truncate(field.hint, room),
        false => String::new(),
    };
    let underline = "_".repeat(room.saturating_sub(width(&view.text) + width(&hint)));
    let label = theme.style(if focused {
        Role::TitleFocused
    } else {
        Role::Muted
    });
    let line = Line::from(vec![
        Span::styled(format!("{:<FIELD_LABEL$}", field.label), label),
        Span::raw(field.mark),
        Span::raw(view.text),
        Span::styled(hint, theme.style(Role::Placeholder)),
        Span::styled(underline, theme.style(Role::Border)),
    ]);
    crate::ui::draw_line(frame.buffer_mut(), row, &line);
    if field.waiting {
        return;
    }
    if field.picker {
        hits.add(row, HitId::Input(field.target));
        return;
    }
    let beside = (before as u16).min(row.width);
    let value = Rect::new(row.x + beside, row.y, row.width - beside, 1);
    hits.add(row, HitId::InputLabel(field.target));
    hits.add(value, HitId::Input(field.target));
    if focused {
        let column = (before + view.cursor_col).min(usize::from(row.width) - 1);
        frame.set_cursor_position(Position::new(row.x + column as u16, row.y));
    }
}

#[cfg(test)]
mod tests;
