//! The question before a message is deleted, or somebody is removed, banned or let back in, with
//! a field for the reason.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::field::Field;
use super::form::{Form, News, Part, draw_form};
use super::hit::{HitId, InputTarget};
use super::pills::Pill;
use super::text_popup::room_for_text;
use crate::app::App;
use crate::modal::{ReasonConfirmKind, ReasonConfirmPopup};
use crate::text::{sanitize_line, truncate};
use crate::theme::Role;

const WIDTH: u16 = 60;

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, form: &mut ReasonConfirmPopup) {
    let Words {
        title,
        question,
        about,
        go,
    } = words(&form.kind);
    // One line of it, however long the message is.
    let about = truncate(&sanitize_line(&about), room_for_text(area, WIDTH).into());
    let plain = app.theme.style(Role::Text);
    let reason = Field::new("Reason", &mut form.reason, InputTarget::ReasonConfirm)
        .focused(form.focus == ReasonConfirmPopup::REASON)
        .hint("(optional)");
    let button = |label, slot| {
        let hit = HitId::ReasonConfirmBtn(slot == ReasonConfirmPopup::CONFIRM);
        Pill::with_focus(label, hit, form.focus == slot)
    };
    let mut confirm = button(go, ReasonConfirmPopup::CONFIRM);
    if !confirm.focused {
        confirm.role = Role::Error;
    }
    let cancel = button(" [Cancel] ", ReasonConfirmPopup::CANCEL);
    let parts = vec![
        // Two groups: whom or what it is about is in sight also where the question is cut.
        Part::Words(vec![(
            question.to_owned(),
            plain.add_modifier(Modifier::BOLD),
        )]),
        Part::Words(vec![(about, app.theme.style(Role::Muted))]),
        Part::Gap,
        Part::Field(reason),
        Part::News(News {
            text: form.error.clone().unwrap_or_default(),
            role: Role::Error,
            kept: 4,
        }),
        Part::Buttons(vec![confirm, cancel]),
    ];
    let form = Form {
        width: WIDTH,
        title,
        footer: "Tab move · Enter confirm · Esc cancel",
        parts,
    };
    draw_form(frame, app, area, form);
}

struct Words {
    title: &'static str,
    question: &'static str,
    /// The message, or the user.
    about: String,
    /// The button that does it.
    go: &'static str,
}

fn words(kind: &ReasonConfirmKind) -> Words {
    let user = |id: &str, name: &str| if name.is_empty() { id } else { name }.to_owned();
    match kind {
        ReasonConfirmKind::Redact {
            sender_name,
            preview,
            ..
        } => Words {
            title: " Delete message ",
            question: "Delete this message from the room?",
            about: if preview.is_empty() {
                sender_name.clone()
            } else {
                format!("{sender_name}: {preview}")
            },
            go: " [Delete] ",
        },
        ReasonConfirmKind::Ban {
            user_id, user_name, ..
        } => Words {
            title: " Ban user ",
            question: "Ban this user from the room?",
            about: user(user_id, user_name),
            go: " [Ban] ",
        },
        ReasonConfirmKind::Kick {
            user_id, user_name, ..
        } => Words {
            title: " Remove from room ",
            question: "Remove this member from the room?",
            about: user(user_id, user_name),
            go: " [Remove] ",
        },
        ReasonConfirmKind::Unban {
            user_id, user_name, ..
        } => Words {
            title: " Unban user ",
            question: "Let this user back into the room?",
            about: user(user_id, user_name),
            go: " [Unban] ",
        },
    }
}

#[cfg(test)]
mod tests;
