//! The buttons at the right end of the status line (help, settings, theme, and the palette),
//! and how much room they leave for the rest. They give way when something needs the width.

use crate::action::Action;
use crate::app::App;
use crate::text::width;
use crate::theme::Role;
use crate::ui::hit::{Button, HitId};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

pub(super) fn right_buttons(app: &App) -> [(Button, String, String); 3] {
    let key_or_empty = |action| app.keymap.label_for(action).unwrap_or("").to_owned();
    [
        (
            Button::Help,
            key_or_empty(Action::ToggleHelp),
            "help".to_owned(),
        ),
        (
            Button::Settings,
            key_or_empty(Action::OpenSettings),
            "settings".to_owned(),
        ),
        (
            Button::Theme,
            key_or_empty(Action::CycleTheme),
            app.theme.name.clone(),
        ),
    ]
}

pub(super) fn right_edge_after_buttons(
    area_width: u16,
    buttons: &[(Button, String, String); 3],
) -> u16 {
    let mut right = area_width;
    for (_, label, text) in buttons.iter().rev() {
        let w = button_width(label, text);
        if right < w + 20 {
            break;
        }
        right -= w;
    }
    right
}

pub(super) fn button_width(label: &str, text: &str) -> u16 {
    let key_cols = if label.is_empty() {
        0
    } else {
        width(label) + 1
    };
    (key_cols + width(text) + 2) as u16
}

pub(super) fn draw_button(
    frame: &mut Frame,
    theme: &crate::theme::Theme,
    hits: &mut crate::ui::hit::HitMap,
    rect: Rect,
    (button, label, text): (Button, &str, &str),
) {
    let mut spans = Vec::new();
    if !label.is_empty() {
        spans.push(Span::styled(
            format!(" {label}"),
            theme.style(Role::StatusKey),
        ));
    }
    spans.push(Span::styled(format!(" {text} "), theme.style(Role::Status)));
    let line = Line::from(spans);
    crate::ui::draw_line(frame.buffer_mut(), rect, &line);
    hits.add(rect, HitId::Button(button));
}

pub(super) fn monitor_buttons(app: &App) -> [(Button, String, String); 4] {
    let key_or_empty = |action| app.keymap.label_for(action).unwrap_or("").to_owned();
    [
        (
            Button::Palette,
            key_or_empty(Action::OpenPalette),
            "commands".to_owned(),
        ),
        (
            Button::Help,
            key_or_empty(Action::ToggleHelp),
            "help".to_owned(),
        ),
        (
            Button::Settings,
            key_or_empty(Action::OpenSettings),
            "settings".to_owned(),
        ),
        (
            Button::Theme,
            key_or_empty(Action::CycleTheme),
            app.theme.name.clone(),
        ),
    ]
}

pub(super) fn monitor_right_edge(area_width: u16, buttons: &[(Button, String, String); 4]) -> u16 {
    let mut right = area_width;
    for (_, label, text) in buttons.iter().rev() {
        let w = button_width(label, text);
        if right < w + 20 {
            break;
        }
        right -= w;
    }
    right
}
