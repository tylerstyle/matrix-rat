//! Drawing the doctor's popup ("What the app found here"): the report section by
//! section, label and value in columns, what to do in the muted colour under them, and
//! the copy button kept in view below the report, which scrolls.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit::HitId;
use super::pills::Pill;
use super::text_popup::{TextPopup, room_for_text, text_popup};
use crate::app::App;
use crate::doctor::{Level, Popup};
use crate::text::{truncate, width, wrap_at_spaces};
use crate::theme::{Role, Theme};

/// The popup's width, where the screen has it.
const WIDTH: u16 = 80;
/// The mark in front of a line ("!" missing, "~" a note), and a space.
const MARK: usize = 2;
/// Room for the longest label ("Key bindings in the config") and a space.
const LABEL: usize = 27;
const TITLE: &str = "What the app found";
const FOOTER: &str = "↑↓ scroll · c copy · Esc close";
const COPY: &str = " Copy as text ";

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect, doctor: &mut Popup) {
    let theme = app.theme.clone();
    let show = TextPopup {
        width: WIDTH,
        title: TITLE,
        footer: FOOTER,
        text: report_lines(&theme, doctor, room_for_text(area, WIDTH).into()),
        pills: vec![Pill::new(COPY, HitId::DoctorCopy)],
        ..TextPopup::default()
    };
    let Some((_, rest)) = text_popup(frame, app, area, &mut doctor.lines, show) else {
        return;
    };
    // Beside the button how much is missing.
    let (summary, role) = match doctor.report.missing() {
        0 => ("Nothing is missing".to_owned(), Role::StatusOk),
        1 => ("1 thing is missing".to_owned(), Role::Error),
        n => (format!("{n} things are missing"), Role::Error),
    };
    let summary = truncate(&summary, rest.width.into());
    frame.render_widget(Line::from(Span::styled(summary, theme.style(role))), rest);
}

/// The report as screen lines for `room` columns.
fn report_lines(theme: &Theme, doctor: &Popup, room: usize) -> Vec<Line<'static>> {
    // A narrow screen gives the values at least half of what there is.
    let label = LABEL.min(room.saturating_sub(MARK) / 2).max(1);
    let value_room = room.saturating_sub(MARK + label).max(8);
    let indent = " ".repeat(MARK + label);
    let mut out = Vec::new();
    for (n, section) in doctor.report.sections.iter().enumerate() {
        if n > 0 {
            out.push(Line::default());
        }
        out.push(Line::from(Span::styled(
            section.title,
            theme.style(Role::SidebarSection),
        )));
        for line in &section.lines {
            let (mark, mark_style, value_style) = match line.level {
                Level::Fine => ("  ", theme.style(Role::Text), theme.style(Role::Text)),
                Level::Note => ("~ ", theme.style(Role::StatusKey), theme.style(Role::Text)),
                Level::Missing => (
                    "! ",
                    theme.style(Role::Error).add_modifier(Modifier::BOLD),
                    theme.style(Role::Error),
                ),
            };
            let shown_label = truncate(line.label, label.saturating_sub(1));
            let padding = " ".repeat(label.saturating_sub(width(&shown_label)));
            for (part_at, part) in wrap_at_spaces(&line.value, value_room)
                .into_iter()
                .enumerate()
            {
                let mut spans = Vec::with_capacity(4);
                if part_at == 0 {
                    spans.push(Span::styled(mark, mark_style));
                    spans.push(Span::styled(
                        format!("{shown_label}{padding}"),
                        theme.style(Role::Text),
                    ));
                } else {
                    spans.push(Span::raw(indent.clone()));
                }
                spans.push(Span::styled(part, value_style));
                out.push(Line::from(spans));
            }
            if let Some(hint) = &line.hint {
                for part in wrap_at_spaces(hint, value_room) {
                    out.push(Line::from(vec![
                        Span::raw(indent.clone()),
                        Span::styled(part, theme.style(Role::Muted)),
                    ]));
                }
            }
        }
    }
    out
}
