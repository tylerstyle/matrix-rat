//! The window that reports a message to those who run the server.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::field::Field;
use super::form::{Form, News, Part, Switch, draw_form};
use super::hit::{HitId, InputTarget};
use super::pills::Pill;
use crate::app::App;
use crate::modal::ReportForm;
use crate::text::sanitize_line;
use crate::theme::Role;

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, form: &mut ReportForm) {
    let prompt = format!(
        "Report {}'s message to the homeserver administrators.",
        sanitize_line(&form.sender_name)
    );
    let (focus, toggle, submit) = (form.focus, form.toggle_slot(), form.submit_slot());
    let reason = Field::new("Reason", &mut form.reason, InputTarget::ReportReason);
    let mut parts = vec![
        Part::Words(vec![(prompt, app.theme.style(Role::Muted))]),
        Part::Gap,
        Part::Field(reason.focused(focus == ReportForm::REASON)),
        Part::Gap,
    ];
    // Between the two others: on a screen for two of them it is in sight whichever has the
    // focus, so that nobody ignores somebody without seeing it.
    if let Some(slot) = toggle {
        let ignore = Switch {
            label: "Also ignore this user",
            on: form.also_ignore,
            focused: focus == slot,
            hit: HitId::ReportIgnoreToggle,
        };
        parts.extend([Part::Switch(ignore), Part::Gap]);
    }
    let send = Pill::with_focus(" Send report ", HitId::ReportSubmit, focus == submit);
    parts.extend([
        Part::Buttons(vec![send]),
        Part::News(News {
            text: form.error.clone().unwrap_or_default(),
            role: Role::Error,
            kept: 2,
        }),
    ]);
    let footer = if form.can_ignore {
        "Tab move · Space toggle · Enter send · Esc cancel"
    } else {
        "Tab move · Enter send · Esc cancel"
    };
    let form = Form {
        width: 64,
        title: "Report message",
        footer,
        parts,
    };
    draw_form(frame, app, area, form);
}

#[cfg(test)]
mod tests;
