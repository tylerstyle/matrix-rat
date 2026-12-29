//! The status line in the browser: centred on a phone, from the left beside the buttons on a
//! bigger screen. What does not fit is said shorter, then left out from the end.

use super::buttons::{button_width, draw_button, monitor_buttons};
use super::items::{ActivitySegs, browser_monitor_items, browser_phone_items, segs_width};
use super::notice::{FullWidthNotice, monitor_notice_layout, render_wrapped_notice};
use super::toast::{OPEN_PILL, has_toast_room, monitor_full_width_toast, render_full_width_toast};
use super::update::{
    RELOAD_PILL, UPDATE_AFTER_SEND, UPDATE_AFTER_SEND_SHORT, UPDATE_UPDATING, UpdateBannerLayout,
    monitor_update_layout, offer_words, render_full_row_update,
};
use crate::app::{App, UpdateBanner};
use crate::text::{truncate, width};
use crate::theme::Role;
use crate::ui::hit::HitId;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

struct ChosenItem {
    segs: ActivitySegs,
    hit: Option<HitId>,
}

fn pack_activity_items(
    items: impl IntoIterator<Item = (ActivitySegs, Option<HitId>)>,
    avail: usize,
) -> (Vec<ChosenItem>, usize) {
    let mut chosen = Vec::new();
    let mut used = 0usize;
    for (idx, (segs, hit)) in items.into_iter().enumerate() {
        let w = segs_width(&segs);
        if idx == 0 {
            if w <= avail {
                used = w;
                chosen.push(ChosenItem { segs, hit });
            } else {
                let truncated = truncate_segs(&segs, avail);
                used = segs_width(&truncated);
                chosen.push(ChosenItem {
                    segs: truncated,
                    hit,
                });
                break;
            }
        } else if used + 2 + w <= avail {
            used += 2 + w;
            chosen.push(ChosenItem { segs, hit });
        } else {
            break;
        }
    }
    (chosen, used)
}

const MIN_ACTIVITY_HIT_W: u16 = 5;

/// Computes non-overlapping, row-clamped horizontal hit spans `(x, width)` for packed
/// activity items laid out left-to-right with gaps between them.
///
/// Every item takes at least 1 cell into adjacent gaps or free space on each side and
/// grows symmetrically to at least [`MIN_ACTIVITY_HIT_W`] cells where space allows,
/// clamped to `row_left..row_right` and never crossing the midpoint of a neighbour's gap.
fn packed_item_hit_rects(
    spans: &[(u16, u16)],
    row_left: u16,
    row_right: u16,
) -> Vec<Option<(u16, u16)>> {
    let mut out = Vec::with_capacity(spans.len());
    for (idx, &(x, w)) in spans.iter().enumerate() {
        if w == 0 || x >= row_right || row_left >= row_right {
            out.push(None);
            continue;
        }
        let end = x.saturating_add(w).min(row_right);
        let vis_w = end.saturating_sub(x);
        if vis_w == 0 {
            out.push(None);
            continue;
        }
        let min_l = if idx == 0 {
            row_left
        } else {
            let (prev_x, prev_w) = spans[idx - 1];
            let prev_end = prev_x.saturating_add(prev_w).min(row_right);
            prev_end
                .saturating_add(x.saturating_sub(prev_end) / 2)
                .max(row_left)
        };
        let max_r = if idx + 1 == spans.len() {
            row_right
        } else {
            let (next_x, _) = spans[idx + 1];
            end.saturating_add(next_x.saturating_sub(end) / 2)
                .min(row_right)
        };
        let pad = MIN_ACTIVITY_HIT_W.saturating_sub(vis_w).div_ceil(2).max(1);
        let mut l = x.saturating_sub(pad).max(min_l);
        let mut r = end.saturating_add(pad).min(max_r);
        let cur_w = r.saturating_sub(l);
        if cur_w < MIN_ACTIVITY_HIT_W {
            let need = MIN_ACTIVITY_HIT_W - cur_w;
            let grow_r = need.min(max_r.saturating_sub(r));
            r += grow_r;
            let still = need - grow_r;
            let grow_l = still.min(l.saturating_sub(min_l));
            l -= grow_l;
        }
        let hit_w = r.saturating_sub(l);
        out.push((hit_w > 0).then_some((l, hit_w)));
    }
    out
}

fn render_packed_items(
    frame: &mut Frame,
    app: &mut App,
    chosen: Vec<ChosenItem>,
    start_x: u16,
    y: u16,
    hit_bounds: (u16, u16),
    rect: Rect,
) {
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let mut spans = Vec::new();
    let mut item_spans = Vec::with_capacity(chosen.len());
    let mut item_hits = Vec::with_capacity(chosen.len());
    let mut x = start_x;
    if start_x > rect.x {
        spans.push(Span::styled(
            " ".repeat((start_x - rect.x) as usize),
            status,
        ));
    }
    for (idx, item) in chosen.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  ", status));
            x = x.saturating_add(2);
        }
        let item_w = segs_width(&item.segs) as u16;
        for (text, role) in item.segs {
            let mut style = theme.style(role);
            if role == Role::Pill {
                style = style.add_modifier(ratatui::style::Modifier::BOLD);
            }
            spans.push(Span::styled(text, style));
        }
        item_spans.push((x, item_w));
        item_hits.push(item.hit);
        x = x.saturating_add(item_w);
    }
    let (row_left, row_right) = hit_bounds;
    for (hit_rect, hit_id) in packed_item_hit_rects(&item_spans, row_left, row_right)
        .into_iter()
        .zip(item_hits)
    {
        if let (Some((hx, hw)), Some(hit_id)) = (hit_rect, hit_id) {
            app.hits.add(Rect::new(hx, y, hw, 1), hit_id);
        }
    }
    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
}

fn truncate_segs(segs: &[(String, Role)], max_w: usize) -> Vec<(String, Role)> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for (text, role) in segs {
        if used >= max_w {
            break;
        }
        let rem = max_w - used;
        let w = width(text);
        if w <= rem {
            out.push((text.clone(), *role));
            used += w;
        } else {
            let cut = truncate(text, rem);
            if !cut.is_empty() {
                out.push((cut, *role));
            }
            break;
        }
    }
    out
}

pub(super) fn browser_height(app: &App, area_width: u16, area_height: u16) -> u16 {
    if app.key_bar || area_height < 5 {
        return 1;
    }
    if let Some(layout) = monitor_full_width_toast(app, area_width, 2) {
        return u16::try_from(layout.lines.len()).unwrap_or(1).clamp(1, 2);
    }
    if let Some(UpdateBannerLayout::FullRow { lines, .. }) =
        monitor_update_layout(app, area_width, 2)
    {
        return u16::try_from(lines.len()).unwrap_or(1).clamp(1, 2);
    }
    match monitor_notice_layout(app, area_width, 2) {
        Some(FullWidthNotice::Wrapped { lines, .. }) => {
            u16::try_from(lines.len()).unwrap_or(1).clamp(1, 2)
        }
        Some(FullWidthNotice::WithPrefix) | None => 1,
    }
}

pub(super) fn draw_browser(frame: &mut Frame, app: &mut App, area: Rect) {
    app.toast_truncated = false;
    frame
        .buffer_mut()
        .set_style(area, app.theme.style(Role::Status));
    if app.key_bar {
        draw_browser_phone(frame, app, area);
    } else {
        draw_browser_monitor(frame, app, area);
    }
}

fn draw_browser_phone(frame: &mut Frame, app: &mut App, area: Rect) {
    let area = Rect::new(area.x, area.y, area.width, 1);
    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let full = usize::from(area.width);
    let side_pad = if full >= 20 {
        2
    } else if full >= 3 {
        1
    } else {
        0
    };
    let inner_w = full.saturating_sub(side_pad * 2).max(1);

    if let Some((text, _)) = &app.toast {
        let open_room = has_toast_room(app);
        let pill_w = if open_room { width(OPEN_PILL) } else { 0 };
        let show_pill = open_room && inner_w > pill_w + 4;
        let pill_space = if show_pill { pill_w + 1 } else { 0 };
        let inner_pad = usize::from(inner_w >= 4) * 2;
        let text_budget = inner_w.saturating_sub(pill_space + inner_pad).max(1);
        let shown = truncate(text, text_budget);
        let truncated = width(text) > text_budget;
        app.toast_truncated = truncated;
        let toast_str = if inner_w >= 4 {
            format!(" {shown} ")
        } else {
            shown
        };
        let toast_w = width(&toast_str);
        let total_w = toast_w + pill_space;
        let start_x = area.x + (full.saturating_sub(total_w) / 2) as u16;
        let mut spans = vec![Span::styled(toast_str, theme.style(Role::Toast))];
        if truncated && toast_w > 0 {
            let hit_w = (toast_w as u16).min(area.right().saturating_sub(start_x));
            if hit_w > 0 {
                app.hits
                    .add(Rect::new(start_x, area.y, hit_w, 1), HitId::ToastDetails);
            }
        }
        if show_pill {
            let pill_x = start_x + toast_w as u16 + 1;
            if pill_x + pill_w as u16 <= area.right() {
                spans.push(Span::styled(" ", status));
                spans.push(Span::styled(
                    OPEN_PILL,
                    theme
                        .style(Role::Pill)
                        .add_modifier(ratatui::style::Modifier::BOLD),
                ));
                app.hits
                    .add(Rect::new(pill_x, area.y, pill_w as u16, 1), HitId::Toast);
            }
        }
        let rect = Rect::new(
            start_x,
            area.y,
            (total_w as u16).min(area.right().saturating_sub(start_x)),
            1,
        );
        crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
        return;
    }

    if app.banner() != UpdateBanner::None {
        match app.banner() {
            UpdateBanner::None => {}
            UpdateBanner::Offer | UpdateBanner::SyncReload => {
                let (offer, offer_short) = offer_words(app.banner());
                let pill_w = width(RELOAD_PILL);
                let pick = |budget: usize| -> Option<String> {
                    if width(offer) + 2 + pill_w <= budget {
                        Some(format!("{offer}  "))
                    } else if width(offer_short) + 2 + pill_w <= budget {
                        Some(format!("{offer_short}  "))
                    } else if width(offer_short) + 1 + pill_w <= budget {
                        Some(format!("{offer_short} "))
                    } else if budget > pill_w + 1 {
                        Some(format!("{} ", truncate(offer_short, budget - pill_w - 1)))
                    } else if budget >= pill_w {
                        Some(String::new())
                    } else {
                        None
                    }
                };
                if let Some(prefix) = pick(inner_w).or_else(|| pick(full)) {
                    let prefix_w = width(&prefix);
                    let total_w = prefix_w + pill_w;
                    let start_x = area.x + (full.saturating_sub(total_w) / 2) as u16;
                    let mut spans = Vec::new();
                    if !prefix.is_empty() {
                        spans.push(Span::styled(prefix, theme.style(Role::Banner)));
                    }
                    let pill_x = start_x + prefix_w as u16;
                    if pill_x + pill_w as u16 <= area.right() {
                        spans.push(Span::styled(
                            RELOAD_PILL,
                            theme
                                .style(Role::Pill)
                                .add_modifier(ratatui::style::Modifier::BOLD),
                        ));
                        app.hits.add(
                            Rect::new(pill_x, area.y, pill_w as u16, 1),
                            HitId::UpdateReload,
                        );
                    }
                    let rect = Rect::new(
                        start_x,
                        area.y,
                        (total_w as u16).min(area.right().saturating_sub(start_x)),
                        1,
                    );
                    crate::ui::draw_line(frame.buffer_mut(), rect, &Line::from(spans));
                }
            }
            UpdateBanner::AfterSending => {
                let text = if width(UPDATE_AFTER_SEND) <= inner_w {
                    UPDATE_AFTER_SEND.to_owned()
                } else {
                    truncate(UPDATE_AFTER_SEND_SHORT, inner_w)
                };
                draw_centered_banner(frame, theme, area, &text);
            }
            UpdateBanner::Updating => {
                let text = truncate(UPDATE_UPDATING, inner_w);
                draw_centered_banner(frame, theme, area, &text);
            }
        }
        return;
    }

    let items = browser_phone_items(app);
    if items.is_empty() {
        return;
    }
    let (chosen, used) = pack_activity_items(
        items.into_iter().map(|item| (item.short, item.hit)),
        inner_w,
    );
    let start_x = area.x + (full.saturating_sub(used) / 2) as u16;
    let rect = Rect::new(
        start_x,
        area.y,
        (used as u16).min(area.right().saturating_sub(start_x)),
        1,
    );
    render_packed_items(
        frame,
        app,
        chosen,
        start_x,
        area.y,
        (area.x, area.right()),
        rect,
    );
}

fn draw_centered_banner(frame: &mut Frame, theme: &crate::theme::Theme, area: Rect, text: &str) {
    let text_w = width(text);
    let full = usize::from(area.width);
    let start_x = area.x + (full.saturating_sub(text_w) / 2) as u16;
    let rect = Rect::new(
        start_x,
        area.y,
        (text_w as u16).min(area.right().saturating_sub(start_x)),
        1,
    );
    frame.render_widget(
        Line::from(Span::styled(text.to_owned(), theme.style(Role::Banner))),
        rect,
    );
}

fn draw_browser_monitor(frame: &mut Frame, app: &mut App, area: Rect) {
    if let Some(layout) = monitor_full_width_toast(app, area.width, area.height) {
        render_full_width_toast(frame, app, area, layout);
        return;
    }
    let banner_layout = monitor_update_layout(app, area.width, area.height);
    if let Some(UpdateBannerLayout::FullRow { lines, pill }) = banner_layout {
        render_full_row_update(frame, app, area, lines, pill);
        return;
    }
    let notice_layout = monitor_notice_layout(app, area.width, area.height);
    if let Some(FullWidthNotice::Wrapped {
        mark,
        text_role,
        lines,
        hit,
        item_hits,
    }) = notice_layout
    {
        render_wrapped_notice(frame, app, area, mark, text_role, &lines, hit, &item_hits);
        return;
    }

    let hide_buttons = matches!(notice_layout, Some(FullWidthNotice::WithPrefix));
    let mut right = area.right();
    if !hide_buttons {
        let buttons = monitor_buttons(app);
        for (button, label, text) in buttons.iter().rev() {
            let w = button_width(label, text);
            if right < area.x + w + 20 {
                break;
            }
            right -= w;
            draw_button(
                frame,
                &app.theme,
                &mut app.hits,
                Rect::new(right, area.y, w, 1),
                (*button, label, text),
            );
        }
    }

    let theme = &app.theme;
    let status = theme.style(Role::Status);
    let left_area = Rect::new(area.x, area.y, right.saturating_sub(area.x), 1);

    if let Some((text, _)) = &app.toast {
        let mut spans = vec![Span::styled(format!(" {text} "), theme.style(Role::Toast))];
        if has_toast_room(app) {
            let pill_x = area.x + spans.iter().map(|s| width(&s.content) as u16).sum::<u16>() + 1;
            let pill_w = width(OPEN_PILL) as u16;
            if pill_x + pill_w <= right {
                spans.push(Span::styled(" ", status));
                spans.push(Span::styled(
                    OPEN_PILL,
                    theme
                        .style(Role::Pill)
                        .add_modifier(ratatui::style::Modifier::BOLD),
                ));
                app.hits
                    .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::Toast);
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), left_area, &Line::from(spans));
        return;
    }

    if app.banner() != UpdateBanner::None {
        let mut spans = vec![Span::styled(" ", status)];
        match app.banner() {
            UpdateBanner::None => {}
            UpdateBanner::Offer | UpdateBanner::SyncReload => {
                let (offer, _) = offer_words(app.banner());
                let label = format!("{offer}  ");
                let pill_x = area.x + 1 + width(&label) as u16;
                let pill_w = width(RELOAD_PILL) as u16;
                spans.push(Span::styled(label, theme.style(Role::Banner)));
                if pill_x + pill_w <= right {
                    spans.push(Span::styled(
                        RELOAD_PILL,
                        theme
                            .style(Role::Pill)
                            .add_modifier(ratatui::style::Modifier::BOLD),
                    ));
                    app.hits
                        .add(Rect::new(pill_x, area.y, pill_w, 1), HitId::UpdateReload);
                }
            }
            UpdateBanner::AfterSending => {
                spans.push(Span::styled(UPDATE_AFTER_SEND, theme.style(Role::Banner)));
            }
            UpdateBanner::Updating => {
                spans.push(Span::styled(UPDATE_UPDATING, theme.style(Role::Banner)));
            }
        }
        crate::ui::draw_line(frame.buffer_mut(), left_area, &Line::from(spans));
        return;
    }

    let items = browser_monitor_items(app);
    if items.is_empty() || left_area.width <= 1 {
        return;
    }
    let avail = usize::from(left_area.width).saturating_sub(1);
    let mut forms: Vec<ActivitySegs> = items.iter().map(|it| it.long.clone()).collect();
    let total_w = |forms: &[ActivitySegs]| -> usize {
        forms.iter().map(|s| segs_width(s)).sum::<usize>() + forms.len().saturating_sub(1) * 2
    };
    if total_w(&forms) > avail {
        for idx in (0..items.len()).rev() {
            forms[idx] = items[idx].short.clone();
            if total_w(&forms) <= avail {
                break;
            }
        }
    }

    let (chosen, _) = pack_activity_items(
        forms
            .into_iter()
            .zip(items)
            .map(|(segs, it)| (segs, it.hit)),
        avail,
    );
    render_packed_items(
        frame,
        app,
        chosen,
        area.x + 1,
        area.y,
        (area.x, right),
        left_area,
    );
}

#[cfg(test)]
mod tests;
