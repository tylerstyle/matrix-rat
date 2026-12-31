//! The buttons in Room info: those at the end of a row, which act on it ([`draw_pill_buttons`]),
//! and those of a page of the settings, which Tab goes through ([`slot_pills`]).

use ratatui::Frame;
use ratatui::layout::Rect;

use super::hit;
use crate::app::App;
use crate::manage::Click;
use crate::text::width;
use crate::theme::Theme;
use crate::ui::pills::{Pill, pill_row};

pub(super) fn buttons_width(buttons: &[(&str, Click)]) -> usize {
    buttons.iter().map(|(label, _)| width(label) + 1).sum()
}

pub(in crate::ui) fn tight_pills_width(pills: &[(&str, Click)]) -> usize {
    if pills.is_empty() {
        0
    } else {
        pills.iter().map(|(l, _)| width(l)).sum::<usize>() + pills.len() - 1
    }
}

/// The buttons of a row of a list, at the end of the last `buttons_width` columns of `rect`,
/// one column apart.
pub(super) fn draw_pill_buttons(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    buttons_width: usize,
    buttons: &[(&str, Click)],
) {
    let left = (rect.width).saturating_sub(buttons_width as u16);
    let close = tight_pills_width(buttons) as u16;
    let area = Rect {
        x: rect.x + left,
        width: close.min(rect.width - left),
        ..rect
    };
    let pills: Vec<Pill> = buttons
        .iter()
        .map(|&(label, click)| Pill::new(label, hit(click)))
        .collect();
    pill_row(frame, &mut app.hits, theme, area, &pills);
}

/// The buttons of a setting's page, each with the number of its place in the order of Tab.
pub(super) fn draw_slot_buttons(
    frame: &mut Frame,
    app: &mut App,
    theme: &Theme,
    rect: Rect,
    focus: usize,
    busy: bool,
    buttons: &[(usize, &str)],
) {
    let pills = slot_pills(focus, busy, buttons);
    pill_row(frame, &mut app.hits, theme, rect, &pills);
}

pub(super) fn slot_pills<'a>(
    focus: usize,
    busy: bool,
    buttons: &[(usize, &'a str)],
) -> Vec<Pill<'a>> {
    let pill = |&(slot, label): &(usize, &'a str)| {
        let pill = Pill::with_focus(label, hit(Click::SettingSlot(slot)), focus == slot);
        Pill {
            hit: pill.hit.filter(|_| !busy),
            ..pill
        }
    };
    buttons.iter().map(pill).collect()
}
