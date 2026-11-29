//! Phone key bar drawn in the grid (`Esc Tab Ctrl Alt ← ↑ ↓ → ☰ [Send]`).
//!
//! Shown only when `App::key_bar_visible()` is true (coarse-pointer browsers or
//! `mr.keybar=always`). Always sits directly above the composer box whenever the chat
//! fits it (popups included, so the composer keeps its full box and border), or directly
//! above the status line on views without a composer (room list, login, no chat, or tiny
//! landscape screens).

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
        | BarKey::Palette
        | BarKey::Paste => theme.style(Role::Reaction),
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

/// Viewport width at or above which the Submit chip gets one-space horizontal padding
/// (`" Send "`, `" Open profile "`, …) consistently across all views.
const PAD_SUBMIT_WIDTH: usize = 42;

/// Viewport width at or above which the four arrow chips get one-space horizontal padding
/// (`" ← "`, `" ↑ "`, `" ↓ "`, `" → "`) consistently across all views.
const PAD_ARROWS_WIDTH: usize = 50;

/// Computes horizontal placement for all visible keys inside `area` (`width` columns).
///
/// The nine fixed keys (`Esc Tab Ctrl Alt ← ↑ ↓ → ☰`, with `☰` width 2) occupy 27 columns
/// unpadded and 35 columns when arrows are padded (`width >= 50`). When a text target is
/// focused (`paste == true`), a `Paste` key (falling back to `Pst` when `"Paste"` does
/// not fit, and omitted if even `"Pst"` does not fit — long-press remains) sits
/// immediately left of Submit at the right thumb edge. When a multi-word Submit label
/// would not fit alongside the fixed keys, Submit falls back to its first word
/// (`"Start"`, `"Open"`, `"Create"`) rather than dropping any fixed key.
fn layout_keys(
    area: Rect,
    submit: Option<(&'static str, bool)>,
    paste: bool,
    theme: &Theme,
    latch: crate::keybar::ModifierLatch,
) -> Vec<PlacedKey> {
    let raw_submit = submit.map(|(label, _)| label);
    let submit_enabled = submit.is_some_and(|(_, enabled)| enabled);
    let avail = usize::from(area.width);

    let unpadded_fixed_total: usize = BarKey::FIXED
        .iter()
        .map(|k| width(k.fixed_label()))
        .sum::<usize>()
        + BarKey::FIXED.len().saturating_sub(1);
    let padded_fixed_total = unpadded_fixed_total + 8;

    let paste_narrow_reserve = if paste { 1 + width("Pst") } else { 0 };
    let paste_full_reserve = if paste { 1 + width("Paste") } else { 0 };

    // Choose Submit text first against unpadded fixed keys so short two-word labels such
    // as "Log in" stay intact, then fit "Paste", else "Pst", else omit Paste (leaving
    // long-press Paste available). Enable optional padding only once full labels fit.
    let chosen_submit = raw_submit.map(|label| {
        if unpadded_fixed_total + 1 + width(label) > avail {
            label.split_whitespace().next().unwrap_or(label)
        } else {
            label
        }
    });
    let chosen_submit_w = chosen_submit.map_or(0, |lbl| 1 + width(lbl));

    let paste_label: Option<&'static str> = if paste {
        if unpadded_fixed_total + paste_full_reserve + chosen_submit_w <= avail {
            Some("Paste")
        } else if unpadded_fixed_total + paste_narrow_reserve + chosen_submit_w <= avail {
            Some("Pst")
        } else {
            None
        }
    } else {
        None
    };
    let paste_reserve = paste_label.map_or(0, |lbl| 1 + width(lbl));

    let pad_arrows =
        avail >= PAD_ARROWS_WIDTH && padded_fixed_total + paste_reserve + chosen_submit_w <= avail;

    let fixed_entries: Vec<(BarKey, String, usize, Style)> = BarKey::FIXED
        .iter()
        .copied()
        .map(|key| {
            let lbl = key.fixed_label();
            let text = match key {
                BarKey::Left | BarKey::Up | BarKey::Down | BarKey::Right if pad_arrows => {
                    format!(" {lbl} ")
                }
                BarKey::Esc
                | BarKey::Tab
                | BarKey::Ctrl
                | BarKey::Alt
                | BarKey::Left
                | BarKey::Up
                | BarKey::Down
                | BarKey::Right
                | BarKey::Palette
                | BarKey::Paste
                | BarKey::Submit => lbl.to_owned(),
            };
            let w = width(&text);
            let style = key_style(theme, key, latch, submit_enabled);
            (key, text, w, style)
        })
        .collect();
    let fixed_total: usize = fixed_entries.iter().map(|(_, _, w, _)| *w).sum::<usize>()
        + fixed_entries.len().saturating_sub(1);

    let submit_item = chosen_submit.map(|chosen| {
        let pad_submit = avail >= PAD_SUBMIT_WIDTH
            && fixed_total + paste_reserve + 1 + width(chosen) + 2 <= avail;
        let text = if pad_submit {
            format!(" {chosen} ")
        } else {
            chosen.to_owned()
        };
        let w = width(&text);
        let style = key_style(theme, BarKey::Submit, latch, submit_enabled);
        (BarKey::Submit, text, w, style)
    });

    let paste_item = paste_label.map(|lbl| {
        let text = lbl.to_owned();
        let w = width(&text);
        let style = key_style(theme, BarKey::Paste, latch, submit_enabled);
        (BarKey::Paste, text, w, style)
    });

    // Reserve [Paste] + [Submit] at the right thumb edge so fixed keys flow left-to-right
    // and the right-edge action keys anchor flush right.
    let mut placed: Vec<PlacedKey> = Vec::with_capacity(fixed_entries.len() + 2);
    let submit_w = submit_item.as_ref().map_or(0, |(_, _, w, _)| *w);
    let paste_w = paste_item.as_ref().map_or(0, |(_, _, w, _)| *w);
    let right_group_w = match (paste_w, submit_w) {
        (0, 0) => 0,
        (0, s) => s,
        (p, 0) => p,
        (p, s) => p + 1 + s,
    };
    let right_reserve = if right_group_w > 0 && right_group_w + 1 < avail {
        right_group_w + 1
    } else {
        0
    };
    let fixed_limit = avail.saturating_sub(right_reserve);

    let mut x = 0usize;
    for (idx, (key, text, w, style)) in fixed_entries.into_iter().enumerate() {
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

    let mut right_edge = area.right();
    let mut right_placed: Vec<PlacedKey> = Vec::with_capacity(2);
    if let Some((key, text, w, style)) = submit_item
        && w <= avail
        && (x == 0 || x + 1 + w <= usize::from(right_edge.saturating_sub(area.x)))
    {
        right_edge = right_edge.saturating_sub(w as u16);
        right_placed.push(PlacedKey {
            key,
            text,
            x: right_edge,
            w: w as u16,
            style,
        });
    }
    if let Some((key, text, w, style)) = paste_item {
        let gap_before_submit = u16::from(!right_placed.is_empty());
        let avail_before = usize::from(
            right_edge
                .saturating_sub(gap_before_submit)
                .saturating_sub(area.x),
        );
        if w <= avail_before && (x == 0 || x + 1 + w <= avail_before) {
            right_edge = right_edge
                .saturating_sub(gap_before_submit)
                .saturating_sub(w as u16);
            right_placed.push(PlacedKey {
                key,
                text,
                x: right_edge,
                w: w as u16,
                style,
            });
        }
    }
    // Push right-edge keys in left-to-right order (Paste then Submit) so hit-splitting sees
    // ascending x coordinates.
    right_placed.reverse();
    placed.extend(right_placed);

    placed
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let row_bg = app.theme.style(Role::Text);
    // Clear any cells or DIM modifiers left from an overlay or dimmed backdrop on this row.
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.buffer_mut().set_style(area, row_bg);
    frame.render_widget(
        Line::from(Span::styled(" ".repeat(usize::from(area.width)), row_bg)),
        area,
    );
    app.hits.add(area, HitId::Overlay);

    let submit = app.keybar_submit();
    let paste = app.text_paste_available();
    let placed = layout_keys(area, submit, paste, &app.theme, app.key_bar_latch);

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
            } else if matches!(item.key, BarKey::Paste | BarKey::Submit) {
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
            } else if matches!(next.key, BarKey::Paste | BarKey::Submit) {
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
