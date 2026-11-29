//! Phone key bar drawn in the grid (`Esc Tab Ctrl Alt ← ↑ ↓ → ☰ [Send]`).
//!
//! Shown only when `App::key_bar_visible()` is true (coarse-pointer browsers or
//! `mr.keybar=always`). Always sits directly above the composer box when one is drawn, or
//! directly above the status line on full-screen / no-composer views (room list, login,
//! settings, palette, help, viewer).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::hit::HitId;
use crate::app::App;
use crate::keybar::{BarKey, LatchState};
use crate::text::width;
use crate::theme::{Role, Theme};

/// One placed key on the key-bar row.
struct PlacedKey {
    key: BarKey,
    text: String,
    x: u16,
    w: u16,
    style: Style,
}

fn key_style(
    theme: &Theme,
    key: BarKey,
    latch: crate::keybar::ModifierLatch,
    submit_enabled: bool,
) -> Style {
    match key {
        BarKey::Ctrl => modifier_style(theme, latch.ctrl),
        BarKey::Alt => modifier_style(theme, latch.alt),
        BarKey::Submit => {
            if submit_enabled {
                theme.style(Role::Pill)
            } else {
                theme.style(Role::Muted)
            }
        }
        BarKey::Esc
        | BarKey::Tab
        | BarKey::Left
        | BarKey::Up
        | BarKey::Down
        | BarKey::Right
        | BarKey::Palette => theme.style(Role::Reaction),
    }
}

fn modifier_style(theme: &Theme, state: LatchState) -> Style {
    match state {
        LatchState::Off => theme.style(Role::Reaction),
        LatchState::Latched => theme.style(Role::Pill),
        LatchState::Locked => theme
            .style(Role::StatusKey)
            .add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
    }
}

/// Computes horizontal placement for all visible keys inside `area` (`width` columns).
///
/// Fits all 10 full labels (`Esc Tab Ctrl Alt ← ↑ ↓ → ☰ Send` / `Log in`) down to 34–36
/// columns without truncating labels; on wider viewports (42+ columns, e.g. 390 px phones
/// and landscape) pads arrow/submit chips for easier thumb targets and anchors the submit
/// button flush to the right edge.
fn layout_keys(
    area: Rect,
    submit: Option<(&'static str, bool)>,
    theme: &Theme,
    latch: crate::keybar::ModifierLatch,
) -> Vec<PlacedKey> {
    let submit_label = submit.map(|(label, _)| label);
    let submit_enabled = submit.is_some_and(|(_, enabled)| enabled);
    let mut entries: Vec<(BarKey, &str)> = BarKey::FIXED
        .iter()
        .map(|&k| (k, k.fixed_label()))
        .collect();
    if let Some(label) = submit_label {
        entries.push((BarKey::Submit, label));
    }

    let min_labels: usize = entries.iter().map(|(_, lbl)| width(lbl)).sum();
    let min_total = min_labels + entries.len().saturating_sub(1);
    let avail = usize::from(area.width);

    // Choose comfortable chip padding when the row has room, collapsing cleanly on
    // narrow 36–40 col phones so every full label still fits intact.
    let pad_arrows = avail >= min_total + 10;
    let pad_submit = submit_label.is_some() && avail >= min_total + 2;

    let mut items: Vec<(BarKey, String, usize, Style)> = entries
        .into_iter()
        .map(|(key, lbl)| {
            let text = match key {
                BarKey::Left | BarKey::Up | BarKey::Down | BarKey::Right if pad_arrows => {
                    format!(" {lbl} ")
                }
                BarKey::Submit if pad_submit => format!(" {lbl} "),
                BarKey::Esc
                | BarKey::Tab
                | BarKey::Ctrl
                | BarKey::Alt
                | BarKey::Left
                | BarKey::Up
                | BarKey::Down
                | BarKey::Right
                | BarKey::Palette
                | BarKey::Submit => lbl.to_owned(),
            };
            let w = width(&text);
            let style = key_style(theme, key, latch, submit_enabled);
            (key, text, w, style)
        })
        .collect();

    // If the submit button is present and fits, reserve its slot at the right edge so the
    // left group flows left-to-right and Submit anchors at the right thumb position.
    let mut submit_item = if submit_label.is_some() {
        items.pop()
    } else {
        None
    };

    // Determine right boundary available for the 9 fixed keys.
    let mut placed: Vec<PlacedKey> = Vec::with_capacity(items.len() + 1);
    let submit_reserve = submit_item
        .as_ref()
        .map_or(0, |(_, _, w, _)| if *w + 1 < avail { *w + 1 } else { 0 });
    let fixed_limit = avail.saturating_sub(submit_reserve);

    let mut x = 0usize;
    for (idx, (key, text, w, style)) in items.into_iter().enumerate() {
        let gap = usize::from(idx > 0);
        if x + gap + w > fixed_limit {
            break;
        }
        x += gap;
        placed.push(PlacedKey {
            key,
            text,
            x: area.x + x as u16,
            w: w as u16,
            style,
        });
        x += w;
    }

    if let Some((key, text, w, style)) = submit_item.take()
        && w <= avail
    {
        let submit_x = if x == 0 || x + 1 + w <= avail {
            area.right() - w as u16
        } else {
            // Extreme narrow fallback (< 32 cols): skip submit if it would collide.
            return placed;
        };
        placed.push(PlacedKey {
            key,
            text,
            x: submit_x,
            w: w as u16,
            style,
        });
    }

    placed
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let row_bg = app.theme.style(Role::Text);
    frame.buffer_mut().set_style(area, row_bg);
    // Clear any cells left from an overlay or dimmed backdrop on this row.
    frame.render_widget(
        Line::from(Span::styled(" ".repeat(usize::from(area.width)), row_bg)),
        area,
    );

    let submit = app.text_submit();
    let placed = layout_keys(area, submit, &app.theme, app.key_bar_latch);

    // Render each key chip.
    for item in &placed {
        frame.render_widget(
            Line::from(Span::styled(item.text.as_str(), item.style)),
            Rect::new(item.x, area.y, item.w, 1),
        );
    }

    // Register hit-map rects, splitting single-cell gaps between neighbouring keys so
    // taps anywhere across the keys land cleanly on the nearest key.
    for (idx, item) in placed.iter().enumerate() {
        let left = if idx == 0 {
            item.x
        } else {
            let prev_right = placed[idx - 1].x + placed[idx - 1].w;
            let gap = item.x.saturating_sub(prev_right);
            if gap <= 1 {
                item.x
            } else if item.key == BarKey::Submit {
                item.x.saturating_sub(1)
            } else {
                prev_right + gap / 2
            }
        };
        let right = if idx + 1 == placed.len() {
            (item.x + item.w).min(area.right())
        } else {
            let next = &placed[idx + 1];
            let gap = next.x.saturating_sub(item.x + item.w);
            if gap <= 1 {
                next.x
            } else if next.key == BarKey::Submit {
                item.x + item.w + 1
            } else {
                item.x + item.w + gap / 2
            }
        };
        if right > left {
            app.hits.add(
                Rect::new(left, area.y, right - left, 1),
                HitId::KeyBar(item.key),
            );
        }
    }
}
