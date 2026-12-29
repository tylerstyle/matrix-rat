//! The buttons at the right end of the status line (help, settings, theme, and the palette),
//! and how much room they leave for the rest. They give way when something needs the width.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::row::Row;
use crate::action::Action;
use crate::app::App;
use crate::text::width;
use crate::theme::{Role, Theme};
use crate::ui::hit::{Button, HitId, HitMap};

/// The columns that the buttons leave free at least.
const LEFT_FREE: u16 = 20;

struct StatusButton {
    button: Button,
    /// The key that does the same; empty where it has none.
    key: String,
    words: String,
}

impl StatusButton {
    fn new(app: &App, button: Button, action: Action, words: &str) -> Self {
        Self {
            button,
            key: app.keymap.label_for(action).unwrap_or("").to_owned(),
            words: words.to_owned(),
        }
    }

    fn width(&self) -> u16 {
        let key = match width(&self.key) {
            0 => 0,
            key => key + 1,
        };
        (key + width(&self.words) + 2) as u16
    }

    /// Draws the button so that it ends before the column `right`, and gives the one it begins
    /// at.
    fn draw(
        &self,
        frame: &mut Frame,
        theme: &Theme,
        hits: &mut HitMap,
        (right, y): (u16, u16),
    ) -> u16 {
        let rect = Rect::new(right - self.width(), y, self.width(), 1);
        let mut row = Row::new(theme, rect);
        if !self.key.is_empty() {
            row.write(format!(" {}", self.key), Role::StatusKey);
        }
        row.write(format!(" {} ", self.words), Role::Status);
        row.draw(frame);
        hits.add(rect, HitId::Button(self.button));
        rect.x
    }
}

/// The buttons that have room, from the last on.
pub(super) struct RightEnd {
    buttons: Vec<StatusButton>,
    /// The columns to the left of them, counted from the beginning of the line.
    pub(super) free: u16,
}

pub(super) fn right_end(app: &App, line_width: u16) -> RightEnd {
    let mut all = Vec::with_capacity(4);
    // The terminal offers the palette only where its hints leave room: `palette_in_the_rest`.
    if app.platform.is_browser() {
        all.push(palette(app, "commands"));
    }
    all.extend([
        StatusButton::new(app, Button::Help, Action::ToggleHelp, "help"),
        StatusButton::new(app, Button::Settings, Action::OpenSettings, "settings"),
        StatusButton::new(app, Button::Theme, Action::CycleTheme, &app.theme.name),
    ]);
    let mut end = RightEnd {
        buttons: Vec::with_capacity(all.len()),
        free: line_width,
    };
    for button in all.into_iter().rev() {
        let width = button.width();
        if end.free < width + LEFT_FREE {
            break;
        }
        end.free -= width;
        end.buttons.push(button);
    }
    end
}

impl RightEnd {
    /// Draws the buttons at the right end of `area`, the whole line.
    pub(super) fn draw(&self, frame: &mut Frame, theme: &Theme, hits: &mut HitMap, area: Rect) {
        let mut right = area.right();
        for button in &self.buttons {
            right = button.draw(frame, theme, hits, (right, area.y));
        }
    }
}

/// The button that opens the palette.
fn palette(app: &App, words: &str) -> StatusButton {
    StatusButton::new(app, Button::Palette, Action::OpenPalette, words)
}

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
