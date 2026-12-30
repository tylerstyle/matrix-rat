//! The window an emoji is picked in: a line to search, the groups, and the emoji of all groups.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::hit::{HitId, InputTarget};
use super::modal::{popup, row};
use crate::app::App;
use crate::emoji::EmojiCategory;
use crate::images::EMOTE_CELLS;
use crate::modal::{
    CUSTOM_CELL, CUSTOM_CELL_TOUCH, EMOJI_CELL, EMOJI_CELL_TOUCH, EMOJI_ROW_HEIGHT_TOUCH,
    EmojiPicker, GridRowKind, Pick,
};
use crate::text::{split_at_width, truncate};
use crate::theme::Role;

/// Maximum desktop outer width for the emoji picker: `inner.width = 51` gives 17 emoji
/// columns (`17 * EMOJI_CELL == 51`) and fits all 11 category tabs (`Recent`, `Custom`,
/// 9 Unicode groups) plus the longest category label (`"Smileys & Emotion"`) without
/// truncation.
pub(crate) const EMOJI_POPUP_MAX_WIDTH: u16 = 55;
/// Maximum desktop outer height for the emoji picker: `inner.height = 14` gives room for
/// the search row, category tabs, hairline rule, continuous sectioned grid, and preview
/// footer while bounding a desktop page cleanly.
pub(crate) const EMOJI_POPUP_MAX_HEIGHT: u16 = 16;

/// Responsive outer size `(width, height)` for the emoji picker popup, or `None` when
/// the viewport is too small to draw it meaningfully.
pub(crate) fn emoji_popup_size(area: Rect, touch: bool) -> Option<(u16, u16)> {
    let width = if touch {
        area.width.saturating_sub(2).min(72)
    } else {
        ((u32::from(area.width) * 60) / 100)
            .clamp(48, u32::from(EMOJI_POPUP_MAX_WIDTH))
            .min(u32::from(area.width.saturating_sub(2))) as u16
    };
    let height = if touch {
        area.height.saturating_sub(1).min(24)
    } else {
        ((u32::from(area.height) * 60) / 100)
            .clamp(15, u32::from(EMOJI_POPUP_MAX_HEIGHT))
            .min(u32::from(area.height.saturating_sub(1))) as u16
    };
    (width >= 12 && height >= 3).then_some((width, height))
}

/// Computes the visible category-bar pills inside `width` columns, scrolling when needed
/// so `active` stays in view. Returns `(left_overflow, right_overflow, pills)` where each
/// pill is `(category, rel_x, pill_width)`.
pub(crate) fn category_bar_layout(
    cats: &[EmojiCategory],
    active: EmojiCategory,
    width: u16,
    touch: bool,
) -> (bool, bool, Vec<(EmojiCategory, u16, u16)>) {
    if cats.is_empty() || width == 0 {
        return (false, false, Vec::new());
    }
    let pill_w = |cat: EmojiCategory| -> u16 {
        let icon_w = crate::text::width(cat.icon()) as u16;
        if touch { icon_w.max(3) } else { icon_w }
    };
    let gap: u16 = if width >= 32 || touch { 1 } else { 0 };
    let span_width = |start: usize, end: usize| -> u16 {
        let mut total = 0u16;
        for (i, &cat) in cats[start..end].iter().enumerate() {
            if i > 0 {
                total = total.saturating_add(gap);
            }
            total = total.saturating_add(pill_w(cat));
        }
        total
    };
    if span_width(0, cats.len()) <= width {
        let mut x = 0u16;
        let mut items = Vec::with_capacity(cats.len());
        for &cat in cats {
            let w = pill_w(cat);
            items.push((cat, x, w));
            x = x.saturating_add(w).saturating_add(gap);
        }
        return (false, false, items);
    }

    let active_idx = cats.iter().position(|&c| c == active).unwrap_or(0);
    // Pick the earliest start index whose visible slice still includes `active_idx`,
    // reserving 1 column for `‹` when `start > 0` and 1 column for `›` when `end < len`.
    let mut chosen: Option<(usize, usize)> = None;
    for start in 0..=active_idx {
        let left_res = u16::from(start > 0);
        let mut end = start;
        while end < cats.len() {
            let next_end = end + 1;
            let right_res = u16::from(next_end < cats.len());
            let avail = width.saturating_sub(left_res + right_res);
            if span_width(start, next_end) <= avail {
                end = next_end;
            } else {
                break;
            }
        }
        if end > active_idx {
            chosen = Some((start, end));
            break;
        }
    }

    let Some((start, end)) = chosen else {
        // Ultra-narrow fallback: show the active tab alone if it fits without arrows.
        let w = pill_w(cats[active_idx]);
        if w <= width {
            return (false, false, vec![(cats[active_idx], 0, w)]);
        }
        return (false, false, Vec::new());
    };

    let left_more = start > 0;
    let right_more = end < cats.len();
    let mut x = u16::from(left_more);
    let mut items = Vec::with_capacity(end - start);
    for &cat in &cats[start..end] {
        let w = pill_w(cat);
        items.push((cat, x, w));
        x = x.saturating_add(w).saturating_add(gap);
    }
    (left_more, right_more, items)
}

pub(super) fn emoji(frame: &mut Frame, app: &mut App, area: Rect, picker: &mut EmojiPicker) {
    // On the browser, the native HTML `#emoji-overlay` replaces the ASCII box; keep the
    // dimmed backdrop, swallow clicks outside, and request only the custom pack pictures
    // reported as visible (or near view) by the browser DOM.
    if app.platform.is_browser() {
        super::dim_backdrop(frame, app, area, None);
        app.hits.add(area, HitId::Backdrop);
        if let Some(visible) = &picker.browser_visible_emotes {
            app.images.request_emotes(
                visible
                    .iter()
                    .take(crate::modal::MAX_BROWSER_PICKER_EMOTE_REQUESTS)
                    .filter_map(|&idx| {
                        let Pick::Custom(at) = picker.results.get(idx).copied()? else {
                            return None;
                        };
                        Some(picker.custom.get(at)?.url.as_str())
                    }),
            );
        }
        return;
    }
    // Sits above the composer's right end, next to the button that opens it.
    // Clean Option A top-tab TUI: keeps 55×16 cap on desktop and fits 80×24 with its hint
    // line, with underline active tabs, hairline rule, continuous sectioned grid, per-pack
    // `[● all rooms]` headers, soft highlight, slim scrollbar, and 1-line preview footer.
    let touch = app.coarse_pointer;
    let anchor = app.composer_view.area;
    let Some((width, height)) = emoji_popup_size(area, touch) else {
        return;
    };
    let right = if anchor.width > 0 {
        (anchor.right() + 5).min(area.right())
    } else {
        area.right()
    };
    let bottom = if anchor.height > 0 {
        anchor
            .y
            .saturating_sub(1)
            .max(area.y + height)
            .min(area.bottom())
    } else {
        area.bottom()
    };
    let rect = Rect::new(
        right.saturating_sub(width).max(area.x),
        bottom.saturating_sub(height).max(area.y),
        width,
        height,
    );
    let has_global_target = picker.selected_global_target().is_some();
    let footer = match (picker.react_to.is_some(), has_global_target) {
        (true, true) => "Enter react · Tab all rooms · Esc close",
        (true, false) => "Alt-←→ section · Enter react · Esc close",
        (false, true) => "Enter insert · Tab all rooms · Esc close",
        (false, false) => "Enter insert · Shift+Enter more · Esc close",
    };
    let inner = popup(
        frame,
        app,
        area,
        rect,
        if picker.react_to.is_some() {
            "React"
        } else {
            "Emoji"
        },
        footer,
    );
    let theme = &app.theme;
    if inner.height == 0 || inner.width < EMOJI_CELL {
        return;
    }

    // Row 0: search field.
    let search = row(inner, 0);
    let max_cols = (search.width as usize).saturating_sub(3);
    let view = picker.query.view(max_cols, false);
    let line = if picker.query.is_empty() {
        Line::from(vec![
            Span::styled("⌕ ", theme.style(Role::StatusKey)),
            Span::styled("Search…", theme.style(Role::Placeholder)),
        ])
    } else {
        Line::from(vec![
            Span::styled("⌕ ", theme.style(Role::StatusKey)),
            Span::raw(view.text),
        ])
    };
    crate::ui::draw_line(frame.buffer_mut(), search, &line);
    frame.set_cursor_position(Position::new(
        (search.x + 2 + view.cursor_col as u16).min(search.right().saturating_sub(1)),
        search.y,
    ));
    app.hits.add(
        Rect::new(search.x, search.y, 2.min(search.width), 1),
        HitId::InputLabel(InputTarget::EmojiQuery),
    );
    app.hits.add(
        Rect::new(search.x + 2, search.y, search.width.saturating_sub(2), 1),
        HitId::Input(InputTarget::EmojiQuery),
    );

    let cat_h: u16 = if touch { EMOJI_ROW_HEIGHT_TOUCH } else { 1 };
    let min_grid_h: u16 = if touch { EMOJI_ROW_HEIGHT_TOUCH } else { 1 };
    let show_info = inner.height >= 3;
    let show_cats = inner.height >= 1 + cat_h + min_grid_h + u16::from(show_info);
    let show_rule = show_cats && inner.height >= 1 + cat_h + 1 + min_grid_h + u16::from(show_info);
    if show_cats {
        // Category bar: underline + accent active tab (never solid Role::Pill fill).
        let cat_bar = Rect::new(inner.x, inner.y + 1, inner.width, cat_h);
        let cats = picker.categories();
        let (left_more, right_more, tabs) =
            category_bar_layout(cats, picker.category, cat_bar.width, touch);
        if left_more {
            frame.render_widget(
                Line::from(Span::styled("‹", theme.style(Role::Muted))),
                Rect::new(cat_bar.x, cat_bar.y, 1, 1),
            );
        }
        let mut tabs_right = cat_bar.x;
        for (cat, rel_x, pill_w) in tabs {
            let tab_rect = Rect::new(cat_bar.x + rel_x, cat_bar.y, pill_w, cat_h);
            let draw_row = Rect::new(tab_rect.x, tab_rect.y, tab_rect.width, 1);
            let active = !picker.is_searching() && cat == picker.category;
            let style = if active {
                theme
                    .style(Role::TitleFocused)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                theme.style(Role::Muted)
            };
            let icon = cat.icon();
            let icon_w = crate::text::width(icon) as u16;
            let text = if pill_w > icon_w && icon_w == 1 {
                format!(" {icon} ")
            } else {
                icon.to_owned()
            };
            crate::ui::draw_line(
                frame.buffer_mut(),
                draw_row,
                &Line::from(Span::styled(text, style)),
            );
            // After drawing: rendering a wide glyph resets the style of its second column.
            if active {
                frame.buffer_mut().set_style(draw_row, style);
            }
            if let Some(all_idx) = EmojiCategory::ALL.iter().position(|&c| c == cat) {
                app.hits.add(tab_rect, HitId::EmojiCategory(all_idx));
            }
            tabs_right = tab_rect.right();
        }
        if right_more {
            frame.render_widget(
                Line::from(Span::styled("›", theme.style(Role::Muted))),
                Rect::new(cat_bar.right().saturating_sub(1), cat_bar.y, 1, 1),
            );
        } else {
            // On wider viewports, show the active section name (or "Search" while
            // searching across all categories) beside the tabs.
            let active_label = if picker.is_searching() {
                "Search"
            } else {
                picker.category.label()
            };
            let label_w = crate::text::width(active_label) as u16;
            if tabs_right.saturating_add(2).saturating_add(label_w) <= cat_bar.right() {
                let label_rect = Rect::new(
                    cat_bar.right().saturating_sub(label_w),
                    cat_bar.y,
                    label_w,
                    1,
                );
                frame.render_widget(
                    Line::from(Span::styled(active_label, theme.style(Role::Muted))),
                    label_rect,
                );
            }
        }
    }

    if show_rule {
        let rule_row = row(inner, 1 + cat_h);
        frame.render_widget(
            Line::from(Span::styled(
                "─".repeat(usize::from(rule_row.width)),
                theme.style(Role::Border),
            )),
            rule_row,
        );
    }

    let grid_top = 1 + if show_cats { cat_h } else { 0 } + u16::from(show_rule);
    let grid_height = inner.height.saturating_sub(grid_top + u16::from(show_info));
    if grid_height == 0 {
        return;
    }
    let grid = Rect::new(inner.x, inner.y + grid_top, inner.width, grid_height);
    picker.kitty_custom_tiles = app.images.is_kitty();
    picker.emoji_cell = if touch { EMOJI_CELL_TOUCH } else { EMOJI_CELL };
    picker.custom_cell = if picker.kitty_custom_tiles {
        picker.emoji_cell
    } else if touch {
        CUSTOM_CELL_TOUCH
    } else {
        CUSTOM_CELL
    };
    picker.cell_height = if touch { EMOJI_ROW_HEIGHT_TOUCH } else { 1 };
    picker.columns = (grid.width / picker.emoji_cell).max(1) as usize;
    picker.custom_columns = (grid.width / picker.custom_cell).max(1) as usize;
    picker.grid_height = grid.height;
    picker.rows = (grid.height / picker.cell_height).max(1) as usize;

    let layout = picker.grid_layout();
    let max_scroll = picker.max_scroll_for_height(&layout, grid.height);
    if let Some(sec_idx) = picker.reveal_header.take() {
        picker.reveal = false;
        if let Some(header_row) = layout
            .iter()
            .position(|row| matches!(row.kind, GridRowKind::Header(idx) if idx == sec_idx))
        {
            picker.scroll = header_row.min(max_scroll);
        }
    } else if picker.reveal {
        picker.reveal = false;
        if let Some(sel_row) = layout.iter().position(|r| match r.kind {
            GridRowKind::Items { start, end, .. } => (start..end).contains(&picker.selected),
            GridRowKind::Header(_) => false,
        }) {
            if sel_row < picker.scroll {
                picker.scroll = if sel_row > 0
                    && matches!(
                        layout.get(sel_row - 1).map(|r| &r.kind),
                        Some(GridRowKind::Header(_))
                    ) {
                    sel_row - 1
                } else {
                    sel_row
                };
            } else {
                while picker.scroll < sel_row {
                    let span_h: u16 = layout[picker.scroll..=sel_row]
                        .iter()
                        .map(|r| r.height)
                        .fold(0u16, u16::saturating_add);
                    if span_h <= grid.height {
                        break;
                    }
                    picker.scroll += 1;
                }
            }
        }
    }
    picker.scroll = picker.scroll.min(max_scroll);

    if picker.results.is_empty() {
        frame.render_widget(
            Line::from(Span::styled("no emoji found", theme.style(Role::Muted))),
            grid,
        );
    }

    let mut pictures: Vec<(Rect, String)> = Vec::new();
    let mut wanted: Vec<String> = Vec::new();
    let mut y = grid.y;
    for vis_row in layout.iter().skip(picker.scroll) {
        if y >= grid.bottom() {
            break;
        }
        if y.saturating_add(vis_row.height) > grid.bottom() && y > grid.y {
            break;
        }
        let row_h = vis_row.height.min(grid.bottom().saturating_sub(y));
        match vis_row.kind {
            GridRowKind::Header(sec_idx) => {
                let header_rect = Rect::new(grid.x, y, grid.width, 1);
                if let Some(sec) = picker.sections().get(sec_idx) {
                    let title_style = theme.style(Role::Muted).add_modifier(Modifier::BOLD);
                    if let Some(target) = &sec.pack_target {
                        let toggle = if target.is_enabled_globally {
                            "[● all rooms]"
                        } else {
                            "[○ all rooms]"
                        };
                        let toggle_w = crate::text::width(toggle);
                        if usize::from(header_rect.width) >= toggle_w + 2 {
                            let title_max =
                                usize::from(header_rect.width).saturating_sub(toggle_w + 1);
                            let shown_title = truncate(&sec.title, title_max);
                            let gap = usize::from(header_rect.width)
                                .saturating_sub(crate::text::width(&shown_title) + toggle_w);
                            let toggle_style = if target.is_enabled_globally {
                                theme.style(Role::StatusKey)
                            } else {
                                theme.style(Role::Muted)
                            };
                            crate::ui::draw_line(
                                frame.buffer_mut(),
                                header_rect,
                                &Line::from(vec![
                                    Span::styled(shown_title, title_style),
                                    Span::raw(" ".repeat(gap)),
                                    Span::styled(toggle, toggle_style),
                                ]),
                            );
                            let pill_rect = Rect::new(
                                header_rect.right().saturating_sub(toggle_w as u16),
                                header_rect.y,
                                toggle_w as u16,
                                1,
                            );
                            app.hits.add(pill_rect, HitId::EmojiPackGlobal(sec_idx));
                        } else {
                            crate::ui::draw_line(
                                frame.buffer_mut(),
                                header_rect,
                                &Line::from(Span::styled(
                                    truncate(&sec.title, usize::from(header_rect.width)),
                                    title_style,
                                )),
                            );
                        }
                    } else {
                        crate::ui::draw_line(
                            frame.buffer_mut(),
                            header_rect,
                            &Line::from(Span::styled(
                                truncate(&sec.title, usize::from(header_rect.width)),
                                title_style,
                            )),
                        );
                    }
                }
            }
            GridRowKind::Items {
                start, end, cell, ..
            } => {
                for n in start..end {
                    let Some(pick) = picker.results.get(n) else {
                        continue;
                    };
                    let x = ((n - start) as u16).saturating_mul(cell);
                    let cell_rect =
                        Rect::new(grid.x + x, y, cell.min(grid.width.saturating_sub(x)), row_h);
                    if cell_rect.width == 0 || cell_rect.height == 0 {
                        continue;
                    }
                    let draw_row = Rect::new(cell_rect.x, cell_rect.y, cell_rect.width, 1);
                    match pick {
                        Pick::Unicode(emoji) => {
                            if touch && cell_rect.width >= 4 {
                                frame.render_widget(
                                    Line::from(format!(" {}", emoji.as_str())),
                                    draw_row,
                                );
                            } else {
                                crate::ui::draw_line(
                                    frame.buffer_mut(),
                                    draw_row,
                                    &Line::from(emoji.as_str()),
                                );
                            }
                        }
                        Pick::Custom(at) => {
                            let Some(custom) = picker.custom.get(*at) else {
                                continue;
                            };
                            if picker.kitty_custom_tiles {
                                let ready = app.images.emote_ready(&custom.url);
                                let draw_x = if touch && cell_rect.width >= 4 {
                                    cell_rect.x + 1
                                } else {
                                    cell_rect.x
                                };
                                let tile_rect = Rect::new(
                                    draw_x,
                                    cell_rect.y,
                                    EMOTE_CELLS.0.min(cell_rect.right().saturating_sub(draw_x)),
                                    EMOTE_CELLS.1,
                                );
                                if ready {
                                    crate::ui::draw_line(
                                        frame.buffer_mut(),
                                        tile_rect,
                                        &Line::from(crate::rich::EMOTE_BOX),
                                    );
                                    pictures.push((tile_rect, custom.url.clone()));
                                } else {
                                    let (fallback, _) = split_at_width(
                                        &custom.shortcode,
                                        usize::from(tile_rect.width),
                                    );
                                    let shown = if crate::text::width(fallback) == 0 {
                                        "▫"
                                    } else {
                                        fallback
                                    };
                                    crate::ui::draw_line(
                                        frame.buffer_mut(),
                                        tile_rect,
                                        &Line::from(Span::styled(shown, theme.style(Role::Muted))),
                                    );
                                }
                                wanted.push(custom.url.clone());
                            } else {
                                let name = format!(":{}:", custom.shortcode);
                                let room = usize::from(cell_rect.width.saturating_sub(1));
                                frame.render_widget(
                                    Line::from(Span::styled(
                                        truncate(&name, room),
                                        theme.style(Role::Text),
                                    )),
                                    draw_row,
                                );
                            }
                        }
                    }
                    // After drawing: rendering a wide glyph resets the style of its second column.
                    if n == picker.selected {
                        frame.buffer_mut().set_style(
                            cell_rect,
                            theme
                                .style(Role::MessageSelected)
                                .add_modifier(Modifier::BOLD),
                        );
                    }
                    app.hits.add(cell_rect, HitId::Emoji(n));
                }
            }
        }
        y = y.saturating_add(row_h);
    }

    // Slim vertical scrollbar in the right padding column when content exceeds viewport.
    if max_scroll > 0 && grid.height > 0 && inner.right() < rect.right().saturating_sub(1) {
        let bar_x = inner.right();
        let track_h = usize::from(grid.height);
        let thumb_h = (track_h * track_h / layout.len().max(1)).clamp(1, track_h);
        let thumb_pos = (picker.scroll * (track_h - thumb_h)) / max_scroll;
        for row_off in 0..track_h {
            let (glyph, role) = if (thumb_pos..thumb_pos + thumb_h).contains(&row_off) {
                ("┃", Role::Muted)
            } else {
                (" ", Role::Text)
            };
            frame.render_widget(
                Line::from(Span::styled(glyph, theme.style(role))),
                Rect::new(bar_x, grid.y + row_off as u16, 1, 1),
            );
        }
    }

    // Pictures last, over the highlight: it stays behind their transparent parts.
    for (tile_rect, url) in pictures {
        super::image::draw_emote(frame, &mut app.images, theme, &url, tile_rect, false);
    }
    if !wanted.is_empty() {
        app.images.request_emotes(wanted.iter().map(String::as_str));
    }

    if show_info && let Some(selected) = picker.selected() {
        let mut name = match selected {
            Pick::Unicode(emoji) => match emoji.shortcode() {
                Some(code) => format!("{} {}  :{code}:", emoji.as_str(), emoji.name()),
                None => format!("{} {}", emoji.as_str(), emoji.name()),
            },
            Pick::Custom(at) => picker
                .custom
                .get(at)
                .map(|custom| format!(":{}:  {}", custom.shortcode, custom.pack_name))
                .unwrap_or_default(),
        };
        if picker.is_recent(picker.selected) {
            name.push_str(" · recent");
        }
        let info_rect = row(inner, inner.height - 1);
        crate::ui::draw_line(
            frame.buffer_mut(),
            info_rect,
            &Line::from(Span::styled(
                truncate(&name, usize::from(info_rect.width)),
                theme.style(Role::Muted),
            )),
        );
    }
}
