//! Lines between the title and the messages: a call, a room that was replaced by another one.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::action::Action;
use crate::text::{truncate, width};
use crate::theme::{Role, Theme};
use crate::ui::hit::{HitId, HitMap};
use crate::ui::pills::{Pill, pill_row};

/// Human-readable banner wording for an active room call.
pub fn format_call_banner(participants: usize) -> String {
    match participants {
        1 => "call in progress · 1 person".to_owned(),
        n => format!("call in progress · {n} people"),
    }
}

/// The line about a call, with the button that opens it, and the one that declines it while it
/// rings.
pub(super) fn draw_call_banner(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    rect: Rect,
    text: &str,
    decline: bool,
) {
    let mut pills = vec![Pill::new(" Open call ", HitId::Do(Action::OpenCall))];
    if decline {
        pills.push(Pill::new(" Decline ", HitId::Do(Action::DeclineCall)));
    }
    draw_banner(frame, hits, theme, rect, text, &pills, 0);
}

/// The banner over a replaced room: where it continues and, when it names a room, the button
/// that goes there.
pub(super) fn draw_replaced_banner(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    rect: Rect,
    text: &str,
    go: bool,
) {
    if go {
        let pill = Pill::new(" Go to new room ", HitId::Do(Action::GoToNewRoom));
        // A few letters of the text, or none.
        draw_banner(frame, hits, theme, rect, text, &[pill], 8);
    } else {
        let text = truncate(text, rect.width.into());
        frame.render_widget(
            Line::from(Span::styled(text, theme.style(Role::Banner))),
            rect,
        );
    }
}

/// A line above the messages: `text`, and `pills` at its right end; on a narrow screen, where
/// the text would have fewer than `least` columns, the buttons alone.
fn draw_banner(
    frame: &mut Frame,
    hits: &mut HitMap,
    theme: &Theme,
    rect: Rect,
    text: &str,
    pills: &[Pill],
    least: u16,
) {
    let labels: usize = pills.iter().map(|pill| width(pill.label)).sum();
    let buttons = (labels + pills.len() - 1) as u16;
    if rect.width < buttons + least {
        pill_row(frame, hits, theme, rect, pills);
        return;
    }
    let right_pad = u16::from(rect.width >= buttons + least + 3);
    let at = Rect {
        x: rect.right() - right_pad - buttons,
        width: buttons,
        ..rect
    };
    let before = Rect {
        width: at.x - rect.x,
        ..rect
    };
    let text = truncate(text, before.width.saturating_sub(1).into());
    frame.render_widget(
        Line::from(Span::styled(text, theme.style(Role::Banner))),
        before,
    );
    pill_row(frame, hits, theme, at, pills);
}

#[cfg(test)]
mod tests;
