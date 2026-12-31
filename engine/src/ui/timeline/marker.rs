//! What stands after a message's text: that it was edited, is pinned, waits or was not sent,
//! and what is wrong with its encryption.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::row::INDENT;
use crate::model::{ChangesWaiting, Message, SendState, Shield};
use crate::text::{truncate, width, wrap};
use crate::theme::Role;

/// Warning sign placed next to a sender's name for an unrecognised sender mismatch.
/// Plain U+26A0 without VS16 so its display width is 1 cell across terminals and web.
pub(super) const MISMATCH_MARK: &str = "\u{26a0}";

/// What is shown after a message's text, each part in its own role: "(edited)" and
/// the other badges, "sending" or "not sent", and a change of ours to it that could not
/// be sent. Empty for nothing.
/// `repeated_shield`: the message before it, from the same sender, carries the same
/// shield, which is then not said again. [`Shield::SenderMismatch`] is omitted here
/// because its warning sign is shown next to the sender's name instead.
pub(super) fn marker(message: &Message, repeated_shield: bool) -> Vec<(String, Role)> {
    let shield = message
        .shield
        .filter(|shield| !repeated_shield && *shield != Shield::SenderMismatch);
    let mut parts = Vec::new();
    match (message.state, message.edited, message.pinned) {
        // Behind something in the room that could not be sent: it goes once that is
        // tried again or discarded.
        (SendState::Sending, _, _) if message.held => {
            parts.push(("◌ waiting".to_owned(), Role::Muted));
        }
        (SendState::Sending, _, _) => parts.push((message.sending_label(), Role::Muted)),
        (SendState::Failed, _, _) => parts.push((message.failed_label(), Role::Error)),
        (SendState::Sent, edited, pinned) => {
            let role = match shield {
                Some(shield) if shield.serious() => Role::Error,
                Some(_) => Role::Muted,
                None if pinned => Role::StatusKey,
                None => Role::Muted,
            };
            let badges: Vec<&str> = shield
                .map(|shield| shield.label())
                .into_iter()
                .chain(pinned.then_some("(pinned)"))
                .chain(message.saved.then_some("(saved)"))
                .chain(edited.then_some("(edited)"))
                .collect();
            if !badges.is_empty() {
                parts.push((badges.join(" "), role));
            }
        }
    }
    let not_sent = |what: &str, why: &str| {
        if why.is_empty() {
            format!("✕ {what} not sent")
        } else {
            format!("✕ {what} not sent: {why}")
        }
    };
    if let Some(why) = &message.edit_error {
        parts.push((not_sent("edit", why), Role::Error));
    }
    if let Some(why) = &message.delete_error {
        parts.push((not_sent("deletion", why), Role::Error));
    }
    if let Some(why) = &message.reaction_error {
        parts.push((not_sent("reaction", why), Role::Error));
    }
    if let Some(why) = &message.vote_error {
        parts.push((not_sent("vote", why), Role::Error));
    }
    let waiting = message.waits.labels();
    parts.extend(waiting.map(|label| (label.to_owned(), Role::Muted)));
    parts
}

/// How wide the parts of a marker are, joined by spaces.
pub(super) fn marker_width(parts: &[(String, Role)]) -> usize {
    parts.iter().map(|(part, _)| width(part)).sum::<usize>() + parts.len().saturating_sub(1)
}

/// The parts of a marker after what a row holds, each after a space.
pub(super) fn push_marker(
    spans: &mut Vec<Span<'static>>,
    parts: Vec<(String, Role)>,
    style: impl Fn(Role) -> Style,
) {
    for (part, role) in parts {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(part, style(role)));
    }
}

/// The parts of a marker on rows of their own, joined by spaces.
///
/// When any part carries [`Role::Error`] (e.g. `"✕ not sent: …"` or a failed edit/delete
/// reason), the marker wraps onto further rows at `body_width` so the full failure reason
/// stays readable on narrow screens. So it does when a change of ours waits. Other badges stay
/// on one truncated row.
pub(super) fn marker_lines(
    parts: Vec<(String, Role)>,
    body_width: usize,
    style: impl Fn(Role) -> Style,
) -> Vec<Line<'static>> {
    let to_be_read =
        |(part, role): &(String, Role)| *role == Role::Error || ChangesWaiting::is_label(part);
    if !parts.iter().any(to_be_read) {
        let mut own = vec![Span::raw(INDENT)];
        let mut left = body_width;
        for (n, (part, role)) in parts.into_iter().enumerate() {
            if n > 0 && left > 1 {
                own.push(Span::raw(" "));
                left -= 1;
            }
            let part = truncate(&part, left);
            left -= width(&part);
            own.push(Span::styled(part, style(role)));
        }
        return vec![Line::from(own)];
    }

    let max_w = body_width.max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = vec![Span::raw(INDENT)];
    let mut used = 0usize;

    for (part, role) in parts {
        let part_w = width(&part);
        let sep = usize::from(used > 0);
        if used + sep + part_w <= max_w {
            if used > 0 {
                current.push(Span::raw(" "));
                used += 1;
            }
            current.push(Span::styled(part, style(role)));
            used += part_w;
        } else if part_w <= max_w {
            if used > 0 {
                lines.push(Line::from(std::mem::replace(
                    &mut current,
                    vec![Span::raw(INDENT)],
                )));
            }
            current.push(Span::styled(part, style(role)));
            used = part_w;
        } else {
            if used > 0 {
                lines.push(Line::from(std::mem::replace(
                    &mut current,
                    vec![Span::raw(INDENT)],
                )));
                used = 0;
            }
            let wrapped = wrap(&part, max_w);
            let last_idx = wrapped.len().saturating_sub(1);
            for (idx, chunk) in wrapped.into_iter().enumerate() {
                let chunk_w = width(&chunk);
                current.push(Span::styled(chunk, style(role)));
                if idx < last_idx {
                    lines.push(Line::from(std::mem::replace(
                        &mut current,
                        vec![Span::raw(INDENT)],
                    )));
                    used = 0;
                } else {
                    used = chunk_w;
                }
            }
        }
    }
    if used > 0 || lines.is_empty() {
        lines.push(Line::from(current));
    }
    lines
}

#[cfg(test)]
mod tests;
