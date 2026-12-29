//! A window that says something, asks for something and has buttons.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::modal::{button, centered, draw_paste_text, field, popup, row};
use super::pills::button_rows;
use crate::action::Action;
use crate::app::App;
use crate::devices::Click;
use crate::lineedit::LineEdit;
use crate::scroll;
use crate::text::{sanitize_line, truncate, width, wrap};
use crate::theme::Role;

pub(super) const DIALOG_WIDTH: u16 = 70;

/// One text field of a dialog.
pub(super) struct FieldSpec<'a> {
    pub label: &'static str,
    pub value: &'a mut LineEdit,
    pub masked: bool,
    pub focused: bool,
    pub slot: usize,
}

/// A popup made of some text, fields, a row of buttons and a note below them.
pub(super) struct Dialog<'a> {
    pub title: &'a str,
    pub footer: &'a str,
    pub body: Vec<(String, Role)>,
    pub fields: Vec<FieldSpec<'a>>,
    /// Label, what it does, and whether it has the keyboard focus.
    pub buttons: Vec<(&'static str, Click, bool)>,
    /// Buttons kept visible but drawn greyed out.
    pub disabled: &'a [Click],
    pub note: Option<(String, Role)>,
    pub paste_text: bool,
}

/// Where the screen is short (a phone), the words give way: its fields, buttons and
/// note always show, and the buttons take as many rows as they need.
pub(super) fn draw_dialog(frame: &mut Frame, app: &mut App, area: Rect, dialog: Dialog) {
    let inner_width = DIALOG_WIDTH
        .min(area.width.saturating_sub(2))
        .saturating_sub(4) as usize;
    let theme = app.theme.clone();
    let mut body: Vec<(String, Role)> = Vec::new();
    for (text, role) in &dialog.body {
        if text.is_empty() {
            body.push((String::new(), *role));
            continue;
        }
        for part in wrap(text, inner_width.max(1)) {
            body.push((part, *role));
        }
    }
    // A note often quotes what the server said.
    let note: Vec<Line> = dialog
        .note
        .iter()
        .flat_map(|(text, role)| {
            wrap(&sanitize_line(text), inner_width.max(1))
                .into_iter()
                .map(|part| Line::from(Span::styled(part, theme.style(*role))))
        })
        .collect();
    let labels: Vec<&str> = dialog.buttons.iter().map(|(text, ..)| *text).collect();
    let placed = button_rows(&labels, inner_width);
    let button_count = placed.last().map_or(0, |(row, _)| *row as usize + 1);
    let fields = dialog.fields.len();
    let paste_rows = usize::from(dialog.paste_text);
    // The rows that always show, below the words: the fields, the buttons and the note,
    // each after a gap, and the paste button on the last row.
    let fixed = if fields > 0 { fields + 1 } else { 0 }
        + if button_count > 0 {
            button_count + 1
        } else {
            0
        }
        + if note.is_empty() { 0 } else { note.len() + 1 }
        + paste_rows;
    // Borders, the blank first row, the words.
    let height = (3 + body.len() + fixed) as u16;
    // Never so flat that it would not be drawn at all (a lone "Asking the server…").
    let Some(rect) = centered(area, DIALOG_WIDTH, height.max(6)) else {
        return;
    };
    let inner = popup(frame, app, area, rect, dialog.title, dialog.footer);
    let inner_height = inner.height as usize;
    // The paste button only where the buttons and a line of the words have their rows too:
    // the key bar has one as well.
    let first_words = usize::from(!body.is_empty());
    let room_to_paste = inner_height > first_words + fields + button_count;
    let (paste_rows, fixed) = if room_to_paste {
        (paste_rows, fixed)
    } else {
        (0, fixed - paste_rows)
    };
    // Shorter than those and a first line of the words (a phone held sideways): the gaps go
    // before that line, and before a button does.
    let gap = u16::from(inner_height >= fixed + first_words);
    let gaps =
        usize::from(fields > 0) + usize::from(button_count > 0) + usize::from(!note.is_empty());
    let fixed = if gap == 1 { fixed } else { fixed - gaps };
    // Too low even for the fields and buttons: they scroll to the one with the focus.
    let focus = dialog
        .fields
        .iter()
        .position(|spec| spec.focused)
        .or_else(|| {
            let at = dialog.buttons.iter().position(|(.., focused)| *focused)?;
            Some(fields + placed[at].0 as usize)
        })
        .unwrap_or(0);
    let controls = fields + button_count;
    let first = if inner_height < controls {
        scroll::to_show(0, focus..focus + 1, inner_height, controls) as u16
    } else {
        0
    };
    let control_row = |line: u16| {
        line.checked_sub(first)
            .map_or(Rect::default(), |line| row(inner, line))
    };
    // The blank first row only while everything fits; then the words that fit.
    let top = usize::from(inner_height > fixed + body.len());
    let body = fit_lines(body, inner_height.saturating_sub(fixed + top), inner_width);
    let mut y = top as u16;
    for (text, role) in body {
        frame.render_widget(
            Line::from(Span::styled(text, theme.style(role))),
            row(inner, y),
        );
        y += 1;
    }
    let mut cursor = None;
    if fields > 0 {
        y += gap;
        for spec in dialog.fields {
            let field_row = control_row(y);
            let (at, value_rect) = field(
                frame,
                &theme,
                field_row,
                spec.label,
                spec.value,
                spec.masked,
                spec.focused,
            );
            app.hits.add(
                field_row,
                HitId::InputLabel(InputTarget::Devices(spec.slot)),
            );
            app.hits
                .add(value_rect, HitId::Input(InputTarget::Devices(spec.slot)));
            cursor = cursor.or(at);
            y += 1;
        }
    }
    if button_count > 0 {
        y += gap;
        for ((text, click, focused), (button_row, x)) in dialog.buttons.into_iter().zip(placed) {
            let line = control_row(y + button_row);
            let start = line.x + x;
            let w = (width(text) as u16).min(line.right().saturating_sub(start));
            let rect = Rect::new(start, line.y, w, line.height);
            if dialog.disabled.contains(&click) {
                frame.render_widget(
                    Line::from(Span::styled(text.to_owned(), theme.style(Role::Muted))),
                    rect,
                );
            } else {
                button(frame, &theme, rect, text, focused);
            }
            app.hits.add(rect, HitId::Do(Action::Devices(click)));
        }
        y += button_count as u16;
    }
    y += gap;
    let note_limit = inner.height.saturating_sub(paste_rows as u16);
    for line in note {
        if y >= note_limit {
            break;
        }
        crate::ui::draw_line(frame.buffer_mut(), row(inner, y), &line);
        y += 1;
    }
    if paste_rows == 1 {
        draw_paste_text(frame, app, row(inner, inner.height - 1));
    }
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// The lines of words that fit in `room` rows of `width` columns: first the blank lines
/// between paragraphs go, then the end, and the last line shown ends with "…".
pub(super) fn fit_lines(
    mut lines: Vec<(String, Role)>,
    room: usize,
    width: usize,
) -> Vec<(String, Role)> {
    if lines.len() <= room {
        return lines;
    }
    lines.retain(|(text, _)| !text.is_empty());
    if lines.len() > room {
        lines.truncate(room);
        if let Some((last, _)) = lines.last_mut() {
            *last = truncate(&format!("{}…", last.trim_end()), width.max(1));
        }
    }
    lines
}
