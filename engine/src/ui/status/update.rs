//! The browser's offer to load the page anew, for an update or because the sync keeps failing,
//! and what the line says while an update is under way.

use super::buttons::{
    monitor_buttons, monitor_right_edge, right_buttons, right_edge_after_buttons,
};
use super::notice::wrap_two_lines;
use super::terminal::prefix_width;
use crate::app::{App, UpdateBanner};
use crate::text::{truncate, width};
use crate::theme::Role;
use crate::ui::hit::HitId;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

pub(super) const RELOAD_PILL: &str = " Reload ";

const UPDATE_OFFER: &str = "Update available";

const UPDATE_OFFER_SHORT: &str = "New build";

/// The browser's offer to load the page anew when the sync keeps failing there.
const SYNC_RELOAD: &str = "Sync keeps failing";

const SYNC_RELOAD_SHORT: &str = "Sync stuck";

/// The update waits for what a reload would lose: a send on its way, but also a recovery
/// key being given, a voice message recorded here, a room archive being made.
pub(super) const UPDATE_AFTER_SEND: &str = "Updating when it is safe…";

pub(super) const UPDATE_AFTER_SEND_SHORT: &str = "Updating soon…";

pub(super) const UPDATE_UPDATING: &str = "Updating…";

pub(super) enum UpdateBannerLayout {
    Inline,
    WithPrefix,
    FullRow { lines: Vec<String>, pill: bool },
}

/// What an offer with the Reload pill says: an update's, or the sync's (long, short).
pub(super) fn offer_words(banner: UpdateBanner) -> (&'static str, &'static str) {
    if banner == UpdateBanner::SyncReload {
        (SYNC_RELOAD, SYNC_RELOAD_SHORT)
    } else {
        (UPDATE_OFFER, UPDATE_OFFER_SHORT)
    }
}

pub(super) fn update_banner_layout(
    app: &App,
    area_width: u16,
    max_rows: u16,
) -> Option<UpdateBannerLayout> {
    if app.toast.is_some() || app.banner() == UpdateBanner::None || area_width == 0 {
        return None;
    }
    let buttons = right_buttons(app);
    let right = right_edge_after_buttons(area_width, &buttons);
    let full = usize::from(area_width);
    match app.banner() {
        UpdateBanner::None => None,
        UpdateBanner::Offer | UpdateBanner::SyncReload => {
            let (offer, offer_short) = offer_words(app.banner());
            let pill_w = width(RELOAD_PILL);
            let needed = width(offer) + 2 + pill_w;
            if prefix_width(app, right) + needed <= usize::from(right) {
                return Some(UpdateBannerLayout::Inline);
            }
            if prefix_width(app, area_width) + needed <= full {
                return Some(UpdateBannerLayout::WithPrefix);
            }
            Some(full_row_update_offer(full, (offer, offer_short)))
        }
        UpdateBanner::AfterSending => {
            let needed = width(UPDATE_AFTER_SEND);
            if prefix_width(app, right) + needed <= usize::from(right) {
                return Some(UpdateBannerLayout::Inline);
            }
            if prefix_width(app, area_width) + needed <= full {
                return Some(UpdateBannerLayout::WithPrefix);
            }
            Some(full_row_update_after_send(full, max_rows))
        }
        UpdateBanner::Updating => {
            let needed = width(UPDATE_UPDATING);
            if prefix_width(app, right) + needed <= usize::from(right) {
                return Some(UpdateBannerLayout::Inline);
            }
            if prefix_width(app, area_width) + needed <= full {
                return Some(UpdateBannerLayout::WithPrefix);
            }
            Some(full_row_update_updating(full, max_rows))
        }
    }
}

fn full_row_update_offer(full: usize, (offer, offer_short): (&str, &str)) -> UpdateBannerLayout {
    let pill_w = width(RELOAD_PILL);
    let line = if 1 + width(offer) + 2 + pill_w <= full {
        format!(" {offer}  ")
    } else if 1 + width(offer_short) + 2 + pill_w <= full {
        format!(" {offer_short}  ")
    } else if 1 + width(offer_short) + 1 + pill_w <= full {
        format!(" {offer_short} ")
    } else if full > pill_w + 2 {
        format!(" {} ", truncate(offer_short, full - pill_w - 2))
    } else {
        String::new()
    };
    UpdateBannerLayout::FullRow {
        lines: vec![line],
        pill: full >= pill_w,
    }
}

fn full_row_update_after_send(full: usize, max_rows: u16) -> UpdateBannerLayout {
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    let lines = if width(UPDATE_AFTER_SEND) <= inner_w {
        vec![UPDATE_AFTER_SEND.to_owned()]
    } else if max_rows <= 1 {
        vec![truncate(UPDATE_AFTER_SEND_SHORT, inner_w)]
    } else {
        wrap_two_lines(UPDATE_AFTER_SEND, inner_w, max_rows)
    };
    UpdateBannerLayout::FullRow { lines, pill: false }
}

fn full_row_update_updating(full: usize, max_rows: u16) -> UpdateBannerLayout {
    let pad = usize::from(full >= 3) * 2;
    let inner_w = full.saturating_sub(pad).max(1);
    UpdateBannerLayout::FullRow {
        lines: wrap_two_lines(UPDATE_UPDATING, inner_w, max_rows),
        pill: false,
    }
}

pub(super) fn render_full_row_update(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    lines: Vec<String>,
    pill: bool,
) {
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let banner_style = theme.style(Role::Banner);
    if pill {
        let line = lines.into_iter().next().unwrap_or_default();
        let row_rect = Rect::new(area.x, area.y, area.width, 1);
        let mut spans = Vec::new();
        let used = width(&line) as u16;
        if !line.is_empty() {
            spans.push(Span::styled(line, banner_style));
        }
        let pill_x = area.x + used;
        let pill_w = width(RELOAD_PILL) as u16;
        if pill_x + pill_w <= area.right() {
            let pill_style = theme
                .style(Role::Pill)
                .add_modifier(ratatui::style::Modifier::BOLD);
            spans.push(Span::styled(RELOAD_PILL, pill_style));
            app.hits
                .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::UpdateReload);
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
        return;
    }
    let pad = area.width >= 3;
    for (idx, line) in lines.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let mut spans = Vec::new();
        if pad {
            spans.push(Span::styled(" ", status));
        }
        if !line.is_empty() {
            spans.push(Span::styled(line.clone(), banner_style));
        }
        crate::ui::draw_line(frame.buffer_mut(), row_rect, &Line::from(spans));
    }
}

pub(super) fn monitor_update_layout(
    app: &App,
    area_width: u16,
    max_rows: u16,
) -> Option<UpdateBannerLayout> {
    if app.toast.is_some() || app.banner() == UpdateBanner::None || area_width == 0 {
        return None;
    }
    let buttons = monitor_buttons(app);
    let right = usize::from(monitor_right_edge(area_width, &buttons));
    let full = usize::from(area_width);
    match app.banner() {
        UpdateBanner::None => None,
        UpdateBanner::Offer | UpdateBanner::SyncReload => {
            let (offer, offer_short) = offer_words(app.banner());
            if 1 + width(offer) + 2 + width(RELOAD_PILL) <= right {
                Some(UpdateBannerLayout::Inline)
            } else {
                Some(full_row_update_offer(full, (offer, offer_short)))
            }
        }
        UpdateBanner::AfterSending => {
            if width(UPDATE_AFTER_SEND) < right {
                Some(UpdateBannerLayout::Inline)
            } else {
                Some(full_row_update_after_send(full, max_rows))
            }
        }
        UpdateBanner::Updating => {
            if width(UPDATE_UPDATING) < right {
                Some(UpdateBannerLayout::Inline)
            } else {
                Some(full_row_update_updating(full, max_rows))
            }
        }
    }
}
