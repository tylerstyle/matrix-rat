//! Drawing. Each frame also rebuilds the hit map used for mouse handling.

#[cfg(any(test, feature = "fuzzing"))]
mod asked;
pub(crate) mod attach;
mod audio;
mod collect;
mod complete;
pub(crate) mod composer;
mod crash;
mod details;
mod devices;
mod doctor;
mod gallery;
mod global_search;
mod grant;
#[cfg(test)]
pub(crate) mod help;
#[cfg(not(test))]
mod help;
pub mod hit;
#[cfg(test)]
mod html_cells;
mod identity;
pub(crate) mod image;
pub(crate) mod jumbo;
mod keybar;
mod keybinds;
mod keywords;
mod menu;
mod modal;
mod nochat;
mod palette;
mod people;
mod poll;
mod qr_login;
mod roominfo;
mod rooms_bar;
#[cfg(test)]
pub(crate) mod rows_in_view;
mod saved;
mod search;
mod sidebar;
mod status;
mod stickers;
mod threads;
mod timeline;
mod verify;

pub use composer::Mic;
#[cfg(test)]
pub use composer::SYMBOLS;
pub use jumbo::JumboPlacement;
pub(crate) use status::sync_status_label;
#[cfg(test)]
pub(crate) use status::timeline_open_hint;
#[cfg(test)]
pub(crate) use timeline::COLOUR_TRIES;
pub use timeline::RowCache;

#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use asked::question_words;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType};

use crate::action::Pane;
use crate::app::App;
use crate::theme::Role;
use hit::HitId;

/// Below this width the room list and the chat are shown one at a time.
pub const NARROW_WIDTH: u16 = 60;

/// Whether one pane fills the window: it is narrow, or the user put the room list away.
pub fn one_pane(app: &App, width: u16) -> bool {
    width < NARROW_WIDTH || app.sidebar.hidden
}
pub const SIDEBAR_MIN: u16 = 16;

/// Minimum vertical height (in rows) a popup needs above the key bar so `modal::centered`
/// (`height >= 5` inside `area.height - 1`) draws visibly.
const POPUP_MIN_HEIGHT: u16 = 6;
/// Minimum height of the composer box (1 text row + top/bottom borders) when shrunk to
/// make room for a popup above the phone key bar.
const COMPOSER_MIN_HEIGHT: u16 = 3;

/// Tall phone key bar height (3 rows = 54 px, matching the 3-row single-line composer).
const KEYBAR_TALL_HEIGHT: u16 = 3;

/// Vertical slice reserved for the phone key bar and its inert top/bottom margin rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeybarBand {
    top_margin: u16,
    keybar_h: u16,
    bot_margin: u16,
}

impl KeybarBand {
    const FULL: Self = Self {
        top_margin: 1,
        keybar_h: KEYBAR_TALL_HEIGHT,
        bot_margin: 1,
    };
    const NO_TOP: Self = Self {
        top_margin: 0,
        keybar_h: KEYBAR_TALL_HEIGHT,
        bot_margin: 1,
    };
    const TALL_ONLY: Self = Self {
        top_margin: 0,
        keybar_h: KEYBAR_TALL_HEIGHT,
        bot_margin: 0,
    };
    const COMPACT: Self = Self {
        top_margin: 0,
        keybar_h: 1,
        bot_margin: 0,
    };
    const BOTTOM_TALL: Self = Self {
        top_margin: 1,
        keybar_h: KEYBAR_TALL_HEIGHT,
        bot_margin: 0,
    };

    const fn total(self) -> u16 {
        self.top_margin + self.keybar_h + self.bot_margin
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveKeybar {
    band_top: u16,
    kb: Rect,
}

/// Picks the largest key-bar band that fits above the chat composer while leaving room
/// for the timeline (at least 3 message rows + 2 borders for the 3-row bands) or an open
/// popup. Returns `None` when even the 1-row band would starve the timeline or popup.
#[expect(clippy::too_many_arguments)]
fn select_chat_keybar_band(
    app: &App,
    narrow: bool,
    chat_width: u16,
    main_h: u16,
    show_keybar: bool,
    composer_h: u16,
    overlay_open: bool,
    min_overlay_h: u16,
) -> Option<KeybarBand> {
    const CANDIDATES: [KeybarBand; 4] = [
        KeybarBand::FULL,
        KeybarBand::NO_TOP,
        KeybarBand::TALL_ONLY,
        KeybarBand::COMPACT,
    ];
    for band in CANDIDATES {
        let band_h = band.total();
        let bar_h = rooms_bar::height(
            app,
            narrow,
            Rect::new(0, 0, chat_width, main_h),
            show_keybar,
            band_h,
        );
        let avail_chat = main_h.saturating_sub(bar_h);
        let fits = if overlay_open {
            let space_above = main_h.saturating_sub(composer_h + band_h);
            space_above >= min_overlay_h && avail_chat > composer_h + band_h
        } else if band_h >= KEYBAR_TALL_HEIGHT {
            avail_chat >= composer_h + band_h + 5
        } else {
            avail_chat > composer_h + band_h
        };
        if fits {
            return Some(band);
        }
    }
    None
}

fn bottom_keybar_band(screen_height: u16, status_h: u16) -> KeybarBand {
    if screen_height >= status_h + 10 {
        KeybarBand::BOTTOM_TALL
    } else {
        KeybarBand::COMPACT
    }
}

fn draw_inert_margin(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let style = app.theme.style(Role::Text);
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.buffer_mut().set_style(area, style);
    let blank = " ".repeat(usize::from(area.width));
    for y in area.y..area.bottom() {
        frame.render_widget(
            Line::from(Span::styled(blank.as_str(), style)),
            Rect::new(area.x, y, area.width, 1),
        );
    }
    app.hits.add(area, HitId::Overlay);
}

/// Whether the phone key bar (and its companion composer Send block) is shown on `screen`.
pub(super) fn show_keybar(app: &App, screen: Rect) -> bool {
    app.key_bar && screen.height >= status::height(app, screen.width, screen.height) + 3
}

/// One non-overlapping cell rectangle covered by the browser's single-layer backdrop dim
/// (`#backdrop`). Produced during [`draw`] on [`Platform::Browser`](crate::platform::Platform::Browser)
/// so popups dim the grid without restyling thousands of cells with `Modifier::DIM`.
/// Always empty on native terminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackdropRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl BackdropRect {
    pub(crate) const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(crate) const fn from_rect(rect: Rect) -> Self {
        Self::new(rect.x, rect.y, rect.width, rect.height)
    }

    /// Whether grid cell `(col, row)` falls inside this dimmed rectangle.
    pub const fn contains(self, col: u16, row: u16) -> bool {
        col >= self.x
            && col < self.x.saturating_add(self.width)
            && row >= self.y
            && row < self.y.saturating_add(self.height)
    }

    /// Whether any cell of the `width` by `height` cells at `(x, y)` is in it: none is
    /// where either of the two has no cells.
    pub(crate) const fn overlaps(self, x: u16, y: u16, width: u16, height: u16) -> bool {
        self.width > 0
            && self.height > 0
            && width > 0
            && height > 0
            && x < self.x.saturating_add(self.width)
            && self.x < x.saturating_add(width)
            && y < self.y.saturating_add(self.height)
            && self.y < y.saturating_add(height)
    }
}

/// Subtracts `cutout` from every rectangle in `rects`, splitting any overlapping
/// rectangle into up to four non-overlapping strips (top, bottom, left, right).
fn subtract_backdrop(rects: &mut Vec<BackdropRect>, cutout: Rect) {
    if cutout.is_empty() || rects.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(rects.len() + 3);
    for rect in rects.drain(..) {
        let r = Rect::new(rect.x, rect.y, rect.width, rect.height);
        let inter = r.intersection(cutout);
        if inter.is_empty() {
            out.push(rect);
            continue;
        }
        if inter.y > r.y {
            out.push(BackdropRect::new(r.x, r.y, r.width, inter.y - r.y));
        }
        if inter.bottom() < r.bottom() {
            out.push(BackdropRect::new(
                r.x,
                inter.bottom(),
                r.width,
                r.bottom() - inter.bottom(),
            ));
        }
        if inter.x > r.x {
            out.push(BackdropRect::new(r.x, inter.y, inter.x - r.x, inter.height));
        }
        if inter.right() < r.right() {
            out.push(BackdropRect::new(
                inter.right(),
                inter.y,
                r.right() - inter.right(),
                inter.height,
            ));
        }
    }
    *rects = out;
}

/// Dims `area` behind a popup or overlay (leaving `keep`, if any, bright).
///
/// On native terminals (`Platform::Terminal`), sets `Modifier::DIM` on every cell in
/// `area` (the caller then clears and draws `keep` on top).
///
/// In the browser (`Platform::Browser`), records non-overlapping dimmed cell rectangles
/// on [`App::backdrop_dim`] instead of restyling every grid cell with `Modifier::DIM`, so
/// opening or closing a popup avoids touching thousands of DOM cells on large viewports.
pub(super) fn dim_backdrop(frame: &mut Frame, app: &mut App, area: Rect, keep: Option<Rect>) {
    if !app.platform.is_browser() {
        frame.buffer_mut().set_style(
            area,
            ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::DIM),
        );
        return;
    }
    let area = area.intersection(frame.area());
    if area.is_empty() {
        return;
    }
    subtract_backdrop(&mut app.backdrop_dim, area);
    app.backdrop_dim.push(BackdropRect::from_rect(area));
    if let Some(keep) = keep {
        subtract_backdrop(&mut app.backdrop_dim, keep.intersection(area));
    }
}

/// Removes `cutout` from any browser backdrop dim rectangles recorded this frame.
pub(super) fn undim_backdrop(app: &mut App, cutout: Rect) {
    if app.platform.is_browser() && !app.backdrop_dim.is_empty() && !cutout.is_empty() {
        subtract_backdrop(&mut app.backdrop_dim, cutout);
    }
}

/// Pushes `rect` (clamped to `bounds`) into `cutouts`, splitting existing entries around
/// `rect` via [`subtract_backdrop`] so cutouts remain strictly pairwise disjoint.
pub(super) fn push_overlay_cutout(cutouts: &mut Vec<BackdropRect>, bounds: Rect, rect: Rect) {
    let rect = rect.intersection(bounds);
    if rect.is_empty() {
        return;
    }
    subtract_backdrop(cutouts, rect);
    cutouts.push(BackdropRect::from_rect(rect));
}

/// Records `rect` as a cutout punched out of `#avatars` around a non-dimming browser
/// overlay (context menu, Quick-React Pill, completion popup, timeline corner pill).
///
/// No-ops on native terminals or while [`image::background_covered`] is true so callers
/// need no platform/coverage guard. Existing cutouts are split around `rect` via
/// [`subtract_backdrop`] before pushing, guaranteeing strictly disjoint rectangles so
/// CSS `path(evenodd, ...)` never cancels overlapping subpaths into an unclipped island.
pub(super) fn add_overlay_cutout(frame: &Frame, app: &mut App, rect: Rect) {
    if !app.platform.is_browser() || image::background_covered(app) {
        return;
    }
    push_overlay_cutout(&mut app.overlay_cutouts, frame.area(), rect);
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    app.check_question();
    app.hits.clear();
    app.backdrop_dim.clear();
    app.overlay_cutouts.clear();
    app.browser_quick_react = None;
    app.images.begin_frame();
    // The composer says where it is when it is drawn. In a frame without it (the room
    // list alone, or too little room) what it said for an earlier, perhaps larger,
    // window must not place the emoji picker or a menu.
    app.composer_view.area = Rect::default();
    app.composer_view.cursor = None;
    let area = frame.area();
    app.screen = area;
    frame
        .buffer_mut()
        .set_style(area, app.theme.style(Role::Text));

    let overlay_open =
        app.modal.is_some() || app.help_open || app.images.viewer_open() || app.video_open();
    // Anchored context menus (`Modal::Menu`) and standalone Quick-React Pill
    // (`Modal::QuickReact`) point at a fixed screen coordinate: shrinking the composer
    // would shift the timeline underneath the anchor.
    let shrinks_composer = overlay_open
        && !matches!(
            &app.modal,
            Some(crate::modal::Modal::Menu(_) | crate::modal::Modal::QuickReact(_))
        );
    let narrow = one_pane(app, area.width);
    let chat_visible = !app.chat_closed() && (!narrow || app.focus != Pane::Sidebar);
    let status_h = status::height(app, area.width, area.height);
    let show_keybar = show_keybar(app, area);
    let chat_width = if narrow {
        area.width
    } else {
        let width = app
            .sidebar
            .width
            .clamp(SIDEBAR_MIN, max_sidebar(area.width));
        area.width.saturating_sub(width)
    };
    let chat_band = if show_keybar && chat_visible {
        let main_h = area.height.saturating_sub(status_h);
        // While a non-anchored popup is open on a phone screen, shrink the composer to its
        // 1-text-row minimum first; if the space left above the key bar is still too small
        // for the popup (e.g. landscape + Gboard ~ 100x8), degrade the band and finally
        // fall back to placing the 1-row key bar directly above the status line.
        let composer_h = if shrinks_composer {
            COMPOSER_MIN_HEIGHT
        } else {
            composer::height(app, composer::box_width(chat_width, show_keybar))
        };
        let min_overlay_h = if shrinks_composer {
            POPUP_MIN_HEIGHT
        } else if overlay_open {
            3
        } else {
            0
        };
        select_chat_keybar_band(
            app,
            narrow,
            chat_width,
            main_h,
            show_keybar,
            composer_h,
            overlay_open,
            min_overlay_h,
        )
    } else {
        None
    };
    // Reserve space above the status line ONLY when no chat composer fits the key bar
    // (room list, no chat, or a short viewport like landscape + soft keyboard + multi-line
    // draft). When the chat fits the key bar, the bar stays above the composer in every
    // layout, popups included — the composer keeps its full box and bottom border, and
    // popups cover the timeline above the band.
    let bottom_band =
        (show_keybar && chat_band.is_none()).then(|| bottom_keybar_band(area.height, status_h));

    let [main, bottom_band_area, status_area] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(bottom_band.map_or(0, KeybarBand::total)),
        Constraint::Length(status_h),
    ])
    .areas(area);

    let (sidebar_area, chat_area) = if narrow {
        // With no chat open the room list is the one pane there is.
        if app.focus == Pane::Sidebar || app.chat_closed() {
            (Some(main), None)
        } else {
            (None, Some(main))
        }
    } else {
        let width = app
            .sidebar
            .width
            .clamp(SIDEBAR_MIN, max_sidebar(area.width));
        let [side, chat] =
            Layout::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(main);
        (Some(side), Some(chat))
    };

    let mut chat_keybar: Option<ActiveKeybar> = None;
    if let Some(area) = sidebar_area {
        sidebar::draw(frame, app, area);
        if !narrow {
            // The room list's right border doubles as the resize handle.
            let handle = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
            app.hits.add(handle, HitId::Splitter);
        }
    }
    if let Some(area) = chat_area
        && app.chat_closed()
    {
        nochat::draw(frame, app, area);
    } else if let Some(area) = chat_area {
        // With the room list out of sight, the first line is the way back to it.
        let bar = rooms_bar::height(
            app,
            narrow,
            area,
            show_keybar,
            chat_band.map_or(0, KeybarBand::total),
        );
        let [bar_area, area] =
            Layout::vertical([Constraint::Length(bar), Constraint::Fill(1)]).areas(area);
        if bar > 0 {
            rooms_bar::draw(frame, app, bar_area);
        }
        let composer_height = if shrinks_composer && show_keybar {
            COMPOSER_MIN_HEIGHT
        } else {
            composer::height(app, composer::box_width(area.width, show_keybar))
        };
        let band = chat_band
            .filter(|b| area.height > composer_height + b.total())
            .unwrap_or(KeybarBand {
                top_margin: 0,
                keybar_h: 0,
                bot_margin: 0,
            });
        let [
            timeline_area,
            top_margin_area,
            keybar_area,
            bot_margin_area,
            composer_area,
        ] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(band.top_margin),
            Constraint::Length(band.keybar_h),
            Constraint::Length(band.bot_margin),
            Constraint::Length(composer_height),
        ])
        .areas(area);
        // The composer first: where its cursor is decides where the completion popup
        // goes over the timeline, and the timeline's pictures keep clear of it.
        composer::draw(frame, app, composer_area);
        let band_top = if band.top_margin > 0 {
            top_margin_area.y
        } else {
            keybar_area.y
        };
        let keybar_top = (band.keybar_h > 0).then_some(band_top);
        let popup = complete::area(app, area, frame.area(), composer_area.y, keybar_top);
        if let Some(popup_rect) = popup {
            add_overlay_cutout(frame, app, popup_rect);
        }
        timeline::draw(frame, app, timeline_area, popup);
        if band.keybar_h > 0 {
            draw_inert_margin(frame, app, top_margin_area);
            draw_inert_margin(frame, app, bot_margin_area);
            chat_keybar = Some(ActiveKeybar {
                band_top,
                kb: keybar_area,
            });
            if !overlay_open {
                keybar::draw(frame, app, keybar_area);
            }
        }
        complete::draw(frame, app, area, composer_area.y, keybar_top);
    }
    status::draw(frame, app, status_area);
    let pinned_status_hits = [
        (HitId::UpdateReload, app.hits.rect_of(HitId::UpdateReload)),
        (HitId::WorkerRestart, app.hits.rect_of(HitId::WorkerRestart)),
    ];
    let bottom_active = bottom_band.map(|b_band| {
        let [top_margin_area, bottom_kb_area] = Layout::vertical([
            Constraint::Length(b_band.top_margin),
            Constraint::Length(b_band.keybar_h),
        ])
        .areas(bottom_band_area);
        draw_inert_margin(frame, app, top_margin_area);
        ActiveKeybar {
            band_top: bottom_band_area.y,
            kb: bottom_kb_area,
        }
    });
    let active_keybar = chat_keybar.or(bottom_active);
    let overlay_area = match active_keybar {
        Some(active) => Rect::new(
            area.x,
            area.y,
            area.width,
            active.band_top.saturating_sub(area.y),
        ),
        None => area,
    };
    app.video_bottom_rows = area.height.saturating_sub(overlay_area.height);
    image::draw_viewer(frame, app, overlay_area);
    if app.video_open() {
        if !app.platform.is_browser() {
            frame.buffer_mut().set_style(
                overlay_area,
                ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::DIM),
            );
        }
        app.hits.add(overlay_area, HitId::Backdrop);
    }
    if app.help_open {
        help::draw(frame, app, overlay_area);
    }
    modal::draw(frame, app, overlay_area);
    if overlay_open && let Some(active) = active_keybar {
        // Cover everything below `overlay_area` (the key-bar margins, composer box, any
        // sidebar rows beside it, and the status line) with the same backdrop as desktop
        // (dimmed and non-live) so tapping under a popup cannot focus the composer or
        // trigger status buttons, while keeping the key bar bright and tappable above
        // the composer box (or above the status line when no composer fits it).
        let has_backdrop = app.images.viewer_open()
            || app.video_open()
            || app.help_open
            || matches!(
                &app.modal,
                Some(modal) if !matches!(
                    modal,
                    crate::modal::Modal::Menu(_) | crate::modal::Modal::QuickReact(_)
                )
            );
        let dims_backdrop = app.images.viewer_open()
            || app.video_open()
            || app.help_open
            || matches!(
                &app.modal,
                Some(modal) if !matches!(
                    modal,
                    crate::modal::Modal::Menu(_)
                        | crate::modal::Modal::QuickReact(_)
                        | crate::modal::Modal::Search(_)
                )
            );
        let below = Rect::new(
            area.x,
            overlay_area.bottom(),
            area.width,
            area.bottom().saturating_sub(overlay_area.bottom()),
        );
        if dims_backdrop {
            dim_backdrop(frame, app, below, Some(active.kb));
        }
        if has_backdrop {
            app.hits.add(below, HitId::Backdrop);
        }
        // `keybar::draw` covers the bar rows with `HitId::Overlay` before chip hits so
        // empty cells between/around tiles never fall through to `Backdrop`.
        keybar::draw(frame, app, active.kb);
    } else if let Some(active) = bottom_active {
        keybar::draw(frame, app, active.kb);
    }
    for (hit_id, rect) in pinned_status_hits {
        if let Some(pill_rect) = rect
            && app
                .hits
                .at_rect(pill_rect.x, pill_rect.y)
                .is_some_and(|(_, id)| id == HitId::Backdrop)
        {
            if app.platform.is_browser() {
                undim_backdrop(app, status_area);
            } else {
                let buf = frame.buffer_mut();
                for col in status_area.x..status_area.right() {
                    for row in status_area.y..status_area.bottom() {
                        if app
                            .hits
                            .at_rect(col, row)
                            .is_some_and(|(_, id)| id == HitId::Backdrop)
                            && let Some(cell) = buf.cell_mut((col, row))
                        {
                            cell.modifier.remove(ratatui::style::Modifier::DIM);
                        }
                    }
                }
            }
            app.hits.add(pill_rect, hit_id);
        }
    }
    jumbo::settle(frame, app);
    image::verify(frame, app);
    app.question_frame_done();
    app.notice_is_drawn();
}

pub fn max_sidebar(screen_width: u16) -> u16 {
    (screen_width / 2).max(SIDEBAR_MIN)
}

/// Wraps a choice row (`mark` + `text`) into `(prefix, part)` lines that fit `room`
/// columns without truncating: line 0 carries `mark` and continuation lines indent by
/// `width(mark)` spaces.
pub(super) fn wrap_choice(mark: &str, text: &str, room: usize) -> Vec<(String, String)> {
    let mark_w = crate::text::width(mark);
    let indent = " ".repeat(mark_w);
    let avail = room.saturating_sub(mark_w).max(1);
    let parts = crate::text::wrap_at_spaces(text, avail);
    parts
        .into_iter()
        .enumerate()
        .map(|(idx, part)| {
            let prefix = if idx == 0 {
                mark.to_owned()
            } else {
                indent.clone()
            };
            (prefix, part)
        })
        .collect()
}

/// Draws `line` on the first row of `area`, each span starting where the one before it
/// ended on the screen. ratatui's own drawing of a `Line` moves on by `Span::width`,
/// which takes some neighbours as one column that are drawn in two (Arabic lam-alef,
/// letters with a joiner between them; see [`crate::text::width`]): the next span
/// covered the end of the one before, and sat left of where its clicks were taken.
/// Lines aligned to the centre or the right that do not fit are left to ratatui, which
/// cuts them from the left.
pub(crate) fn draw_line(buffer: &mut ratatui::buffer::Buffer, area: Rect, line: &Line<'_>) {
    use ratatui::layout::Alignment;
    use ratatui::widgets::Widget;
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return;
    }
    let area = Rect { height: 1, ..area };
    let width = crate::text::line_width(line);
    if width == 0 {
        return;
    }
    let room = usize::from(area.width);
    let indent = match line.alignment {
        Some(Alignment::Left) | None => 0,
        _ if width > room => {
            line.render(area, buffer);
            return;
        }
        Some(Alignment::Center) => (room - width) / 2,
        Some(Alignment::Right) => room - width,
    };
    // As ratatui does: the line's own style under all of the row, then each span's.
    buffer.set_style(area, line.style);
    let indent = u16::try_from(indent).unwrap_or(area.width);
    buffer.set_line(
        area.x.saturating_add(indent),
        area.y,
        line,
        area.width.saturating_sub(indent),
    );
}

/// The bordered frame of a pane. The digit in the title is its `Alt-<n>` shortcut.
fn pane_block(app: &App, pane: Pane, title: &str) -> Block<'static> {
    let focused = app.focus == pane;
    let (border, title_style) = if focused {
        (Role::BorderFocused, Role::TitleFocused)
    } else {
        (Role::Border, Role::Title)
    };
    let digit = match pane {
        Pane::Sidebar => 1,
        Pane::Timeline => 2,
        Pane::Composer => 3,
    };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(app.theme.style(border))
        .title(Line::from(Span::styled(
            format!(" {digit} {title} "),
            app.theme.style(title_style),
        )))
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::action::{Action, Pane};
    use crate::app::App;
    use crate::app::question::About;
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};

    /// The sidebar drew a room's row with ratatui's `Line`, which counts "لا" as one
    /// column though it takes two cells: the call mark after the name began early and
    /// covered the end of the name (found in review).
    #[test]
    fn a_mark_after_an_arabic_room_name_in_the_sidebar_leaves_the_name_whole() {
        let mut app = App::demo();
        let open = app.open_index().expect("a room is open");
        app.rooms[open].name = "لا لا".into();
        app.rooms[open].call_participants = 1;
        let (width, height) = (120, 30);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("لا لا ● call")),
            "{rows:#?}"
        );
    }

    /// Each span starts where the one before it ended on the screen, also after "لا",
    /// which ratatui's `Line` counts as one column; the line's style is under all of the
    /// row, and a centred line is centred by the columns it takes.
    #[test]
    fn a_line_is_drawn_span_after_span_by_the_cells_they_take() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::{Color, Style};
        use ratatui::text::{Line, Span};
        let cells = |buffer: &Buffer| -> Vec<String> {
            buffer
                .content()
                .iter()
                .map(|cell| cell.symbol().to_owned())
                .collect()
        };
        let area = Rect::new(0, 0, 6, 1);
        let line =
            Line::from(vec![Span::raw("لا"), Span::raw("x")]).style(Style::new().bg(Color::Red));
        let mut buffer = Buffer::empty(area);
        super::draw_line(&mut buffer, area, &line);
        assert_eq!(cells(&buffer), ["ل", "ا", "x", " ", " ", " "]);
        assert!(buffer.content().iter().all(|cell| cell.bg == Color::Red));
        let mut buffer = Buffer::empty(area);
        super::draw_line(&mut buffer, area, &line.clone().centered());
        assert_eq!(cells(&buffer), [" ", "ل", "ا", "x", " ", " "]);
        // Cut where the buffer ends; an area outside it draws nothing.
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        super::draw_line(&mut buffer, Rect::new(0, 0, 9, 3), &line);
        assert_eq!(cells(&buffer), ["ل", "ا"]);
        super::draw_line(&mut buffer, Rect::new(5, 5, 9, 3), &line);
        assert_eq!(cells(&buffer), ["ل", "ا"]);
    }

    fn key(code: KeyCode) -> InputEvent {
        key_mod(code, KeyModifiers::NONE)
    }

    fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, mods))
    }

    fn render(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    /// The screen as an SVG picture, for the README: every cell with its colours, so
    /// it looks like the terminal without needing one.
    fn svg(app: &mut App, width: u16, height: u16) -> String {
        use ratatui::style::{Color, Modifier};
        use std::fmt::Write as _;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        const CELL_W: f32 = 8.4;
        const CELL_H: f32 = 18.0;
        let hex = |color: Color, base: &str| match color {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            _ => base.to_owned(),
        };
        // The theme's own background and text colour stand in wherever a cell
        // leaves them unset.
        let text = app.theme.style(crate::theme::Role::Text);
        let base_bg = hex(text.bg.unwrap_or(Color::Reset), "#16161d");
        let base_fg = hex(text.fg.unwrap_or(Color::Reset), "#dcd7ba");
        let (base_bg, base_fg) = (base_bg.as_str(), base_fg.as_str());
        let (w, h) = (f32::from(width) * CELL_W, f32::from(height) * CELL_H);
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w:.0} {h:.0}\" \
             font-family=\"ui-monospace, 'JetBrains Mono', 'DejaVu Sans Mono', Menlo, Consolas, monospace\" \
             font-size=\"14\">\n<clipPath id=\"screen\"><rect width=\"{w:.0}\" height=\"{h:.0}\" rx=\"8\"/></clipPath>\n\
             <g clip-path=\"url(#screen)\">\n<rect width=\"100%\" height=\"100%\" fill=\"{base_bg}\"/>\n"
        );
        for y in 0..height {
            // Backgrounds first, as runs of equal colour.
            let mut x = 0;
            while x < width {
                let cell = &buffer[(x, y)];
                let reversed = cell.modifier.contains(Modifier::REVERSED);
                let bg = if reversed {
                    hex(cell.fg, base_fg)
                } else {
                    hex(cell.bg, base_bg)
                };
                let start = x;
                while x < width && {
                    let c = &buffer[(x, y)];
                    let r = c.modifier.contains(Modifier::REVERSED);
                    (if r {
                        hex(c.fg, base_fg)
                    } else {
                        hex(c.bg, base_bg)
                    }) == bg
                } {
                    x += 1;
                }
                if bg != base_bg {
                    let _ = writeln!(
                        out,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{CELL_H}\" fill=\"{bg}\"/>",
                        f32::from(start) * CELL_W,
                        f32::from(y) * CELL_H,
                        f32::from(x - start) * CELL_W + 0.2,
                    );
                }
            }
            // Then the text, as runs of equal style; a run is stretched to exactly its
            // cells, so columns line up whatever font the viewer has.
            let mut x = 0;
            while x < width {
                let cell = &buffer[(x, y)];
                let style = (cell.fg, cell.bg, cell.modifier);
                let start = x;
                let mut text = String::new();
                let mut cells = 0u16;
                while x < width {
                    let c = &buffer[(x, y)];
                    if (c.fg, c.bg, c.modifier) != style {
                        break;
                    }
                    let symbol = c.symbol();
                    // Lines and blocks are drawn, not typed: fonts differ too much.
                    if let Some(drawn) = shape(symbol, f32::from(x) * CELL_W, f32::from(y) * CELL_H)
                    {
                        if !text.is_empty() {
                            break;
                        }
                        let reversed = c.modifier.contains(Modifier::REVERSED);
                        let fg = if reversed {
                            hex(c.bg, base_bg)
                        } else {
                            hex(c.fg, base_fg)
                        };
                        let opacity = if c.modifier.contains(Modifier::DIM) {
                            " opacity=\"0.55\""
                        } else {
                            ""
                        };
                        let _ =
                            writeln!(out, "<g fill=\"{fg}\" stroke=\"{fg}\"{opacity}>{drawn}</g>");
                        x += 1;
                        cells = 0;
                        break;
                    }
                    let wide = crate::text::width(symbol) > 1;
                    // A wide character stands alone, so it cannot shift its neighbours.
                    if wide && !text.is_empty() {
                        break;
                    }
                    text.push_str(symbol);
                    let step = crate::text::width(symbol).max(1) as u16;
                    cells += step;
                    x += step;
                    if wide {
                        break;
                    }
                }
                if text.trim().is_empty() {
                    continue;
                }
                let reversed = style.2.contains(Modifier::REVERSED);
                let fg = if reversed {
                    hex(style.1, base_bg)
                } else {
                    hex(style.0, base_fg)
                };
                let escaped = text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let weight = if style.2.contains(Modifier::BOLD) {
                    " font-weight=\"bold\""
                } else {
                    ""
                };
                let slant = if style.2.contains(Modifier::ITALIC) {
                    " font-style=\"italic\""
                } else {
                    ""
                };
                let opacity = if style.2.contains(Modifier::DIM) {
                    " opacity=\"0.55\""
                } else {
                    ""
                };
                let decoration = if style.2.contains(Modifier::CROSSED_OUT) {
                    " text-decoration=\"line-through\""
                } else if style.2.contains(Modifier::UNDERLINED) {
                    " text-decoration=\"underline\""
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "<text x=\"{:.1}\" y=\"{:.1}\" textLength=\"{:.1}\" lengthAdjust=\"spacingAndGlyphs\" \
                     xml:space=\"preserve\" fill=\"{fg}\"{weight}{slant}{opacity}{decoration}>{escaped}</text>",
                    f32::from(start) * CELL_W,
                    f32::from(y) * CELL_H + 13.5,
                    f32::from(cells) * CELL_W,
                );
            }
        }
        out.push_str("</g>\n</svg>\n");
        out
    }

    /// Box-drawing and block characters as SVG shapes within their cell.
    fn shape(symbol: &str, x: f32, y: f32) -> Option<String> {
        const W: f32 = 8.4;
        const H: f32 = 18.0;
        let (cx, cy) = (x + W / 2.0, y + H / 2.0);
        let (l, r, t, b) = (x - 0.1, x + W + 0.1, y - 0.1, y + H + 0.1);
        let line = |x1: f32, y1: f32, x2: f32, y2: f32, width: f32| {
            format!(
                "<path d=\"M{x1:.1} {y1:.1} L{x2:.1} {y2:.1}\" stroke-width=\"{width}\" fill=\"none\"/>"
            )
        };
        let rect = |x: f32, y: f32, w: f32, h: f32| {
            format!(
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" stroke=\"none\"/>"
            )
        };
        // A rounded corner: from one edge's middle to the centre region and on.
        let corner = |from: (f32, f32), to: (f32, f32)| {
            format!(
                "<path d=\"M{:.1} {:.1} Q{cx:.1} {cy:.1} {:.1} {:.1}\" stroke-width=\"1\" fill=\"none\"/>",
                from.0, from.1, to.0, to.1
            )
        };
        Some(match symbol {
            "─" => line(l, cy, r, cy, 1.0),
            "│" => line(cx, t, cx, b, 1.0),
            "┃" => line(cx, t, cx, b, 2.2),
            "╭" | "┌" => corner((cx, b), (r, cy)),
            "╮" | "┐" => corner((l, cy), (cx, b)),
            "╰" | "└" => corner((cx, t), (r, cy)),
            "╯" | "┘" => corner((l, cy), (cx, t)),
            "├" => format!("{}{}", line(cx, t, cx, b, 1.0), line(cx, cy, r, cy, 1.0)),
            "┤" => format!("{}{}", line(cx, t, cx, b, 1.0), line(l, cy, cx, cy, 1.0)),
            "▌" => rect(x, y, W / 2.0, H),
            "▐" => rect(x + W / 2.0, y, W / 2.0, H),
            "▀" => rect(x, y, W + 0.2, H / 2.0),
            "▄" => rect(x, y + H / 2.0, W + 0.2, H / 2.0),
            "█" => rect(x, y, W + 0.2, H),
            _ => return None,
        })
    }

    /// Writes the pictures the README shows. Run after changing the look:
    /// `cargo test write_screenshots -- --ignored`
    #[test]
    #[ignore = "writes docs/screenshots"]
    fn write_screenshots() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/screenshots");
        std::fs::create_dir_all(&dir).unwrap();

        // The main view, with room previews and a picture.
        let mut app = App::demo();
        app.room_previews = true;
        let design = app.rooms.iter().position(|r| r.name == "design").unwrap();
        render(&mut app, 110, 34);
        app.perform(Action::OpenRoom(design));
        std::fs::write(dir.join("chat.svg"), svg(&mut app, 110, 34)).unwrap();

        // The command palette.
        let mut app = App::demo();
        app.room_previews = true;
        render(&mut app, 110, 34);
        app.perform(Action::OpenPalette);
        for c in "th".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        std::fs::write(dir.join("palette.svg"), svg(&mut app, 110, 34)).unwrap();

        // A thread, in another theme.
        let mut app = App::demo();
        app.room_previews = true;
        app.perform(Action::CycleTheme);
        let rat = app
            .rooms
            .iter()
            .position(|r| r.name == "matrix-rat")
            .unwrap();
        render(&mut app, 110, 34);
        app.perform(Action::OpenRoom(rat));
        render(&mut app, 110, 34);
        // Up selects the newest message; walk up to the one that started a thread.
        for _ in 0..12 {
            app.on_event(key(KeyCode::Up));
            let selected = app
                .timeline
                .selected
                .and_then(|i| app.rooms[rat].messages.get(i));
            if selected.is_some_and(|m| m.thread.is_some()) {
                break;
            }
        }
        app.on_event(key(KeyCode::Char('t')));
        assert!(app.threads.open.is_some(), "the demo has a thread to show");
        std::fs::write(dir.join("theme.svg"), svg(&mut app, 110, 34)).unwrap();

        // A narrow window: going to the room list shows it in place of the chat, and
        // opening a room puts the list away again, with the rooms bar above the chat.
        let (narrow, tall) = (NARROW_SHOT_WIDTH, 30);
        let mut app = App::demo();
        app.room_previews = true;
        render(&mut app, narrow, tall);
        let open = app.active;
        app.perform(Action::Focus(Pane::Sidebar));
        let list = render(&mut app, narrow, tall);
        assert!(!list.contains("☰ Rooms"), "the room list fills the window");
        std::fs::write(dir.join("narrow-rooms.svg"), svg(&mut app, narrow, tall)).unwrap();
        app.perform(Action::OpenRoom(open));
        let chat = render(&mut app, narrow, tall);
        assert!(
            chat.contains("☰ Rooms"),
            "the rooms bar shows above the chat"
        );
        std::fs::write(dir.join("narrow-chat.svg"), svg(&mut app, narrow, tall)).unwrap();
    }

    /// Narrow enough that one pane fills the window (below [`super::NARROW_WIDTH`]).
    const NARROW_SHOT_WIDTH: u16 = 56;
    const _: () = assert!(NARROW_SHOT_WIDTH < super::NARROW_WIDTH);

    #[test]
    fn main_screen() {
        let mut app = App::demo();
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn message_selected_and_reply() {
        let mut app = App::demo();
        app.perform(Action::SelectOlder);
        app.perform(Action::SelectOlder);
        app.perform(Action::Reply);
        app.composer.insert("Nice, congrats!\nSecond line");
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn narrow_shows_one_pane() {
        let mut app = App::demo();
        insta::assert_snapshot!("narrow_chat", render(&mut app, 50, 20));
        app.perform(Action::Focus(Pane::Sidebar));
        insta::assert_snapshot!("narrow_rooms", render(&mut app, 50, 20));
    }

    /// The demo with no chat open, as after Esc in the composer.
    fn closed_app() -> App {
        let mut app = App::demo();
        render(&mut app, 100, 30);
        app.perform(Action::Back);
        assert!(app.chat_closed());
        app
    }

    #[test]
    fn no_chat_open() {
        let mut app = closed_app();
        insta::assert_snapshot!("no_chat_open", render(&mut app, 100, 30));
    }

    #[test]
    fn no_chat_open_at_80x24() {
        let mut app = closed_app();
        insta::assert_snapshot!("no_chat_open_80x24", render(&mut app, 80, 24));
    }

    #[test]
    fn no_chat_open_in_a_narrow_window() {
        // One pane at a time: the room list is the one there is.
        let mut app = closed_app();
        insta::assert_snapshot!("no_chat_open_narrow", render(&mut app, 50, 20));
    }

    #[test]
    fn no_chat_open_in_a_low_or_tiny_window() {
        let mut app = closed_app();
        // Too low for the name: the keys alone, as many as fit.
        let low = render(&mut app, 100, 6);
        assert!(low.contains("open the selected room"), "{low}");
        assert!(!low.contains("all keys"), "{low}");
        // Nothing breaks in a window too small for anything.
        for (width, height) in [(61, 3), (60, 2), (64, 4), (20, 5), (1, 1)] {
            render(&mut app, width, height);
        }
    }

    #[test]
    fn no_chat_open_names_the_keys_as_they_are_bound() {
        let mut app = closed_app();
        let screen = render(&mut app, 100, 30);
        for line in [
            " Enter  open the selected room",
            "Ctrl-K  find a room",
            "Ctrl-P  command palette",
            "    F1  all keys",
        ] {
            assert!(screen.contains(line), "{line:?} not in:\n{screen}");
        }
        // Other keys, and none at all for the help: its line is not shown.
        let config = crate::config::Config::parse(
            "[keys.global]\npalette = \"f9\"\nhelp = \"none\"\n\
             [keys.sidebar]\nsidebar_open = \"o\"\nhelp = \"none\"\n",
        )
        .unwrap();
        app.keymap = crate::keymap::Keymap::from_config(&config).0;
        let screen = render(&mut app, 100, 30);
        assert!(
            screen.contains("     o  open the selected room"),
            "{screen}"
        );
        assert!(screen.contains("    F9  command palette"), "{screen}");
        assert!(!screen.contains("all keys"), "{screen}");
    }

    #[test]
    fn the_room_list_can_be_put_away_in_a_wide_window() {
        let mut app = App::demo();
        let wide = render(&mut app, 100, 20);
        assert!(wide.contains("1 Rooms") && wide.contains("2 #"));
        // Put away: the chat has the whole width.
        app.perform(Action::ToggleSidebar);
        let chat = render(&mut app, 100, 20);
        assert!(!chat.contains("1 Rooms") && chat.contains("2 #"), "{chat}");
        // Going to the list shows it in the chat's place; opening a room brings the
        // chat back.
        app.perform(Action::Focus(Pane::Sidebar));
        let rooms = render(&mut app, 100, 20);
        assert!(
            rooms.contains("1 Rooms") && !rooms.contains("2 #"),
            "{rooms}"
        );
        app.perform(Action::Focus(Pane::Composer));
        assert!(!render(&mut app, 100, 20).contains("1 Rooms"));
        // Put away while the list has the focus: the focus goes to the composer.
        app.perform(Action::ToggleSidebar);
        app.perform(Action::Focus(Pane::Sidebar));
        app.perform(Action::ToggleSidebar);
        assert_eq!(app.focus, Pane::Composer);
        app.perform(Action::ToggleSidebar);
        assert!(render(&mut app, 100, 20).contains("1 Rooms"));
    }

    #[test]
    fn help_overlay() {
        let mut app = App::demo();
        app.perform(Action::ToggleHelp);
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn room_filter() {
        let mut app = App::demo();
        app.perform(Action::FocusRoomFilter);
        for c in "ma".chars() {
            app.type_char(c);
        }
        insta::assert_snapshot!(render(&mut app, 100, 16));
    }

    #[test]
    fn sidebar_cursor_on_open_and_other_room() {
        let mut app = App::demo();
        app.perform(Action::Focus(Pane::Sidebar));
        insta::assert_snapshot!("sidebar_cursor_on_open_room", render(&mut app, 100, 16));
        app.perform(Action::SidebarDown);
        insta::assert_snapshot!("sidebar_cursor_on_other_room", render(&mut app, 100, 16));
    }

    #[test]
    fn settings_menu() {
        let mut app = App::demo();
        render(&mut app, 100, 30);
        app.perform(Action::OpenSettings);
        insta::assert_snapshot!(render(&mut app, 100, 30));
        // A low window drops the blank lines but keeps every row.
        insta::assert_snapshot!("settings_menu_low", render(&mut app, 70, 18));
    }

    #[test]
    fn settings_on_a_small_terminal_keep_the_hint_and_say_what_is_out_of_sight() {
        use crate::modal::Modal;
        let mut app = App::demo();
        render(&mut app, 80, 24);
        app.perform(Action::OpenSettings);
        // With the dark and light slots shown there are more rows than lines.
        if let Some(Modal::Settings(menu)) = &mut app.modal {
            menu.show_theme_pair = true;
        }
        let top = render(&mut app, 80, 24);
        // The hint of the selected row is there, and a mark for rows further down.
        assert!(top.contains("▼"), "{top}");
        assert!(!top.contains("▲"), "{top}");
        let hint = match &app.modal {
            Some(Modal::Settings(menu)) => menu.current().hint_with(app.platform, &app.keymap),
            _ => panic!("no settings"),
        };
        let first_words: String = hint
            .split_whitespace()
            .take(3)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            top.contains(&first_words),
            "hint missing: {first_words}\n{top}"
        );
        insta::assert_snapshot!("settings_small_top", top);
        // At the last row: Log out is in view, the mark points up, and asking to
        // confirm fits its column.
        if let Some(Modal::Settings(menu)) = &mut app.modal {
            menu.go(crate::lists::Move::Up);
        }
        app.set_window_asks(Some(About::Logout));
        let bottom = render(&mut app, 80, 24);
        assert!(bottom.contains("▲") && !bottom.contains("▼"), "{bottom}");
        assert!(
            bottom.contains("Enter again logs out · Esc stays"),
            "{bottom}"
        );
        insta::assert_snapshot!("settings_small_bottom", bottom);
    }

    #[test]
    fn the_setting_for_animated_pictures_and_its_hint_fit_a_low_and_a_narrow_window() {
        use crate::modal::{Modal, Setting};
        for width in [80, 41] {
            let mut app = App::demo();
            render(&mut app, width, 24);
            app.perform(Action::OpenSettings);
            let Some(Modal::Settings(menu)) = &mut app.modal else {
                panic!("no settings");
            };
            let steps = Setting::ALL.len();
            let reached = (0..steps).any(|_| {
                menu.go(crate::lists::Move::Down);
                menu.current() == Setting::AnimatedImages
            });
            assert!(reached);
            insta::assert_snapshot!(
                format!("settings_animated_pictures_{width}x24"),
                render(&mut app, width, 24)
            );
        }
    }

    /// The text of cells `xs` of row `y`, as it reads on the screen: the cell a wide symbol
    /// (the key bar's ☰ say) covers is left out.
    fn cells_text(buffer: &ratatui::buffer::Buffer, y: u16, xs: std::ops::Range<u16>) -> String {
        let mut out = String::new();
        let mut covered = 0;
        for x in xs {
            if covered > 0 {
                covered -= 1;
                continue;
            }
            let symbol = buffer[(x, y)].symbol();
            covered = crate::text::width(symbol).saturating_sub(1);
            out.push_str(symbol);
        }
        out
    }

    /// The user's name is drawn as a name, whatever it begins with.
    #[test]
    fn a_name_that_begins_like_a_state_is_not_drawn_as_one() {
        use crate::modal::{Modal, Setting, SettingsMenu};
        use crate::theme::Role;
        for name in ["Alice", "notker", "signed outsider"] {
            let mut app = App::demo();
            app.user_id = Some("@alice:example.org".into());
            app.own_profile = Some(crate::matrix::OwnProfile {
                display_name: Some(name.into()),
                avatar: None,
                room_names: Default::default(),
            });
            app.modal = Some(Modal::Settings(SettingsMenu::select(
                Setting::Encryption,
                false,
            )));
            let (width, height) = (100, 70);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let index = Setting::ALL
                .iter()
                .position(|setting| *setting == Setting::Profile)
                .unwrap();
            let row = app
                .hits
                .rect_of(super::hit::HitId::Setting(index, 0))
                .unwrap();
            let text = cells_text(buffer, row.y, row.x..row.right());
            let at = row.x + text.find(name).expect("the name") as u16;
            assert_eq!(
                Some(buffer[(at, row.y)].fg),
                app.theme.style(Role::Text).fg,
                "{name}"
            );
        }
    }

    /// Each of the encryption row's texts: red for what the user has to do about it, grey for
    /// the rest, on its line and where it is wrapped. The words name neither.
    #[test]
    fn the_encryption_row_is_red_for_everything_that_needs_doing() {
        use crate::matrix::{DeviceTrust, Identity, RecoveryStatus, Security};
        use crate::modal::{Modal, Setting, SettingsMenu};
        use crate::theme::Role;
        let verified = Security {
            identity: Identity::Present,
            device: DeviceTrust::Verified,
            signing_keys: true,
            ..Security::default()
        };
        let unverified = Security {
            device: DeviceTrust::Unverified,
            ..verified
        };
        let rows = [
            (None, "unknown", Role::Muted),
            (Some(Security::default()), "checking…", Role::Muted),
            (Some(verified), "this device is verified", Role::Muted),
            (
                Some(Security {
                    identity: Identity::Missing,
                    ..unverified
                }),
                "not set up, Enter to set up",
                Role::Error,
            ),
            (
                Some(Security {
                    other_devices: true,
                    ..unverified
                }),
                "not verified, Enter to verify",
                Role::Error,
            ),
            (
                Some(Security {
                    recovery: RecoveryStatus::NotSetUp,
                    ..unverified
                }),
                "not verified, Enter for details",
                Role::Error,
            ),
            (
                Some(Security {
                    replaced: true,
                    ..unverified
                }),
                "your identity was replaced, Enter for details",
                Role::Error,
            ),
            (
                Some(Security {
                    signing_keys: false,
                    ..verified
                }),
                "verified, but without the signing keys, Enter to fix",
                Role::Error,
            ),
        ];
        let index = Setting::ALL
            .iter()
            .position(|setting| *setting == Setting::Encryption)
            .unwrap();
        for (security, text, role) in rows {
            for width in [100, 40] {
                let mut app = App::demo();
                app.verify.security = security;
                assert_eq!(app.setting_value(Setting::Encryption), text);
                app.modal = Some(Modal::Settings(SettingsMenu::select(
                    Setting::Logout,
                    false,
                )));
                let mut terminal = Terminal::new(TestBackend::new(width, 90)).unwrap();
                terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
                let buffer = terminal.backend().buffer();
                let row = app
                    .hits
                    .rect_of(super::hit::HitId::Setting(index, 0))
                    .unwrap();
                // Its last word, wherever that is: on the row, or on the lines below it.
                let last = text.rsplit(' ').next().unwrap();
                let (x, y) = (row.y..row.y + 4)
                    .find_map(|y| {
                        let line = cells_text(buffer, y, row.x..row.right());
                        line.find(last)
                            .map(|at| (row.x + crate::text::width(&line[..at]) as u16, y))
                    })
                    .unwrap_or_else(|| panic!("{text}\n{}", render(&mut app, width, 90)));
                assert_eq!(
                    buffer[(x, y)].fg,
                    app.theme.style(role).fg.unwrap(),
                    "{text}, {width} wide"
                );
            }
        }
    }

    /// Every hint the settings can show is whole in the two lines it has, as ratatui
    /// wraps it in the box at its full width: down to its last words, which are often
    /// what leaves the machine or how a value is cleared.
    #[test]
    fn every_settings_hint_is_whole_in_its_two_lines() {
        use crate::modal::{Modal, Setting, SettingsMenu};
        // Room for the box at its full width and every row: the hint gets its two
        // lines.
        let (width, height) = (100, 70);
        let mut checked = 0;
        for show_theme_pair in [false, true] {
            for setting in Setting::ALL {
                let menu = SettingsMenu::select(setting, show_theme_pair);
                if !menu.shows(setting) {
                    continue;
                }
                let mut app = App::demo();
                app.modal = Some(Modal::Settings(menu));
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
                let buffer = terminal.backend().buffer();
                let text =
                    |y: u16, xs: std::ops::Range<u16>| -> String { cells_text(buffer, y, xs) };
                // The box: its top border carries the title.
                let (top, left) = (0..height)
                    .find_map(|y| {
                        (0..width - 10)
                            .find(|&x| text(y, x..x + 10) == "╭ Settings")
                            .map(|x| (y, x))
                    })
                    .expect("the settings box");
                let right = (left + 1..width)
                    .find(|&x| buffer[(x, top)].symbol() == "╮")
                    .expect("its right corner");
                let bottom = (top + 1..height)
                    .find(|&y| buffer[(left, y)].symbol() == "╰")
                    .expect("its bottom");
                assert_eq!(right - left + 1, 62, "the box at its full width");
                // What is inside, row by row; the hint is at the end.
                let inside = (top + 1..bottom)
                    .map(|y| text(y, left + 1..right).trim().to_owned())
                    .filter(|row| !row.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let hint = setting.hint_with(app.platform, &app.keymap);
                assert!(
                    inside.ends_with(&*hint),
                    "{setting:?}: {hint}\n{}",
                    render(&mut app, width, height)
                );
                checked += 1;
            }
        }
        // The terminal hides the rows only the browser offers.
        assert_eq!(
            checked,
            (Setting::ALL.len() - crate::platform::BROWSER_ONLY_SETTINGS.len()) * 2 - 2
        );
        assert!(Setting::SummaryCommand.hint().contains("(/catchup N)"));
        // Also verify browser-specific hints fit cleanly inside the two hint lines.
        for setting in [
            Setting::Notifications,
            Setting::WindowTitle,
            Setting::Doctor,
            Setting::Connection,
            Setting::KeyBackup,
            Setting::PhoneEnter,
            Setting::RecordVoice,
        ] {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            let menu = SettingsMenu::select_on(setting, false, crate::platform::Platform::Browser);
            app.modal = Some(Modal::Settings(menu));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let text = |y: u16, xs: std::ops::Range<u16>| -> String { cells_text(buffer, y, xs) };
            let (top, left) = (0..height)
                .find_map(|y| {
                    (0..width - 10)
                        .find(|&x| text(y, x..x + 10) == "╭ Settings")
                        .map(|x| (y, x))
                })
                .expect("the settings box");
            let right = (left + 1..width)
                .find(|&x| buffer[(x, top)].symbol() == "╮")
                .expect("its right corner");
            let bottom = (top + 1..height)
                .find(|&y| buffer[(left, y)].symbol() == "╰")
                .expect("its bottom");
            let inside = (top + 1..bottom)
                .map(|y| text(y, left + 1..right).trim().to_owned())
                .filter(|row| !row.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let hint = setting.hint_with(crate::platform::Platform::Browser, &app.keymap);
            assert!(
                inside.ends_with(&*hint),
                "browser {setting:?}: {hint}\n{}",
                render(&mut app, width, height)
            );
        }
    }

    #[test]
    fn room_previews() {
        let mut app = App::demo();
        app.room_previews = true;
        app.rooms[2].preview = Some("bob: are you coming tonight? we start at eight".into());
        insta::assert_snapshot!(render(&mut app, 100, 30));
        // Narrow and low windows cut the lines but keep the pairs together.
        for (width, height) in [(40, 9), (24, 6), (12, 4)] {
            render(&mut app, width, height);
        }
    }

    #[test]
    fn keybinds_editor_and_vim_help() {
        let mut app = App::demo();
        app.perform(Action::OpenSettings);
        // Move to Setting::Keys and press Enter to open the key-bindings editor.
        app.perform(Action::Setting(crate::modal::Setting::Keys));
        insta::assert_snapshot!("keybinds_editor", render(&mut app, 100, 30));

        // Select "Next pane" (Tab) -> Capture -> press Ctrl-Q -> no, press Alt-E -> conflict prompt.
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        app.on_event(key_mod(KeyCode::Char('e'), KeyModifiers::ALT));
        insta::assert_snapshot!("keybinds_conflict", render(&mut app, 100, 30));

        // Switch to vim preset, close editor, open F1 help overlay to inspect rendered vim bindings.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::ToggleHelp);
        insta::assert_snapshot!("keybinds_vim_help", render(&mut app, 100, 30));
    }

    #[test]
    fn detached_banner() {
        let mut app = App::demo();
        render(&mut app, 100, 30);
        app.timeline.detached = true;
        app.timeline.reached_end = false;
        app.perform(Action::SelectOlder);
        app.perform(Action::SelectOlder);
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn find_bar() {
        let mut app = App::demo();
        render(&mut app, 100, 30);
        app.perform(Action::Search);
        for c in "cache".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        insta::assert_snapshot!(render(&mut app, 100, 30));
        // Small windows: it shrinks, and below a minimum it is simply not drawn.
        for (width, height) in [(30, 8), (17, 5), (10, 3)] {
            render(&mut app, width, height);
        }
    }

    #[test]
    fn emoji_picker() {
        let mut app = App::demo();
        render(&mut app, 100, 30);
        app.perform(Action::OpenEmoji);
        for c in "cat".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn emoji_picker_custom() {
        use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};
        let mut app = App::demo();
        let emoji = |code: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: None,
            pack_name: "Rat pack".into(),
        };
        app.emotes.catalog = EmoteCatalog {
            packs: vec![EmotePack {
                id: "user".into(),
                name: "Rat pack".into(),
                emojis: ["ratwave", "ratparty", "blobrat", "a_very_long_rat_name"]
                    .map(emoji)
                    .to_vec(),
                stickers: Vec::new(),
                ..EmotePack::default()
            }],
        };
        // On an 80x24 terminal, reacting to a message via the full picker: custom pack
        // header, then custom emoji by name, then Unicode sections.
        render(&mut app, 80, 24);
        app.timeline.selected = Some(1);
        app.perform(Action::React);
        app.on_event(key(KeyCode::Char('+')));
        // Drawn once, so that the arrows know the grid: down to the second row of
        // custom emoji.
        render(&mut app, 80, 24);
        app.on_event(key(KeyCode::Down));
        insta::assert_snapshot!(render(&mut app, 80, 24));
    }

    #[test]
    fn message_kinds() {
        use crate::model::{Message, MsgKind, SendState};
        let mut app = App::demo();
        let base = |sender: &str, body: &str| Message {
            sender: sender.into(),
            time: "12:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        };
        let room = &mut app.rooms[0];
        room.typing = None;
        room.messages = vec![
            Message {
                kind: MsgKind::System,
                ..base("", "alice created the room")
            },
            base("alice", "A normal message."),
            Message {
                kind: MsgKind::Emote,
                ..base("bob", "waves")
            },
            Message {
                kind: MsgKind::Redacted,
                ..base("bob", "Message deleted")
            },
            Message {
                kind: MsgKind::Undecryptable,
                ..base("bob", "Unable to decrypt (waiting for keys)")
            },
            Message {
                kind: MsgKind::ReadMarker,
                ..Message::default()
            },
            Message {
                reply_to: Some((String::new(), "an earlier message".into())),
                ..base("alice", "A reply.")
            },
            Message {
                state: SendState::Sending,
                own: true,
                ..base("you", "On its way")
            },
            Message {
                state: SendState::Failed,
                own: true,
                ..base("you", "Did not make it")
            },
        ];
        insta::assert_snapshot!(render(&mut app, 70, 26));
    }

    #[test]
    fn notice_messages_and_themes() {
        use crate::model::{Message, MsgKind};

        // Demo bridged room (`carol`, bridged via Signal) includes a bridge notice.
        let mut app = App::demo();
        let carol_idx = app
            .rooms
            .iter()
            .position(|r| r.name == "carol")
            .expect("demo carol room");
        // The bridge's notice after carol's message, just before the ones added here.
        app.rooms[carol_idx].messages.swap(0, 1);
        app.rooms[carol_idx].messages[1].day = "Today".into();
        app.rooms[carol_idx].messages[1].time = "09:05".into();
        app.show_room(carol_idx);
        // Add a second consecutive bridge notice (grouped) and a user message followed by
        // a `/notice` from the same sender (breaks grouping) and another normal message.
        app.rooms[carol_idx].messages.extend([
            Message {
                sender: "Signal bridge".into(),
                sender_id: Some("@signalbot:example.org".into()),
                time: "09:06".into(),
                day: "Today".into(),
                body: "Reconnected to Signal.".into(),
                kind: MsgKind::Notice,
                ..Message::default()
            },
            Message {
                sender: "you".into(),
                sender_id: Some("@you:example.org".into()),
                time: "09:10".into(),
                day: "Today".into(),
                body: "Checking the bridge now.".into(),
                own: true,
                ..Message::default()
            },
            Message {
                sender: "you".into(),
                sender_id: Some("@you:example.org".into()),
                time: "09:11".into(),
                day: "Today".into(),
                body: "Maintenance complete.".into(),
                kind: MsgKind::Notice,
                own: true,
                ..Message::default()
            },
            Message {
                sender: "you".into(),
                sender_id: Some("@you:example.org".into()),
                time: "09:12".into(),
                day: "Today".into(),
                body: "Back to normal chat.".into(),
                own: true,
                ..Message::default()
            },
        ]);
        // Normalize sender_id on the demo bridge notice so the two bridge notices group.
        app.rooms[carol_idx].messages[1].sender_id = Some("@signalbot:example.org".into());

        insta::assert_snapshot!("notices_bridged_80x24", render(&mut app, 80, 24));
        insta::assert_snapshot!("notices_bridged_40", render(&mut app, 40, 24));

        // Across every built-in theme (including high-contrast and terminal) and NO_COLOR:
        // the `· notice` mark is always rendered (italic) and the notice body uses Role::Muted.
        use crate::theme::{Role, Theme};
        use ratatui::style::{Color, Modifier};
        let mut themes: Vec<(String, Theme)> = Theme::builtin_names()
            .into_iter()
            .map(|name| {
                let theme = Theme::builtin(&name).unwrap();
                (name, theme)
            })
            .collect();
        let mut no_color = Theme::builtin("rat-dark").unwrap();
        no_color.strip_colors();
        themes.push(("no-color".to_owned(), no_color));

        for (name, theme) in themes {
            let mut themed = App::demo();
            themed.theme = theme.clone();
            themed.show_room(carol_idx);
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|f| super::draw(f, &mut themed)).unwrap();
            let buf = terminal.backend().buffer();
            let screen = format!("{}", terminal.backend());
            assert!(
                screen.contains("· notice"),
                "theme {name} missing notice mark:\n{screen}"
            );
            // Locate the notice body cell ("Warning:") and verify it uses Role::Muted.
            let mut found_body = false;
            let mut found_mark = false;
            for y in 0..buf.area.height {
                let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                if let Some(byte) = row.find("Warning:") {
                    let col = crate::text::width(&row[..byte]) as u16;
                    let cell = &buf[(col, y)];
                    assert_eq!(
                        cell.fg,
                        theme.style(Role::Muted).fg.unwrap_or(Color::Reset),
                        "theme {name} notice body fg mismatch"
                    );
                    if name != "no-color" {
                        assert_ne!(
                            cell.fg,
                            theme.style(Role::Text).fg.unwrap_or(Color::Reset),
                            "theme {name} notice body should differ from normal text"
                        );
                    }
                    found_body = true;
                }
                if let Some(byte) = row.find("· notice") {
                    let col = crate::text::width(&row[..byte]) as u16;
                    let cell = &buf[(col, y)];
                    assert!(
                        cell.modifier.contains(Modifier::ITALIC),
                        "theme {name} notice mark should stay italic (incl. NO_COLOR)"
                    );
                    found_mark = true;
                }
            }
            assert!(
                found_body && found_mark,
                "theme {name}: body={found_body} mark={found_mark}"
            );
        }

        // Very narrow pane: drops the timestamp before dropping `· notice`.
        let mut narrow = App::demo();
        narrow.show_room(carol_idx);
        let text = render(&mut narrow, 28, 24);
        assert!(text.contains("· notice"), "{text}");
    }

    /// Changes of ours that could not be sent: an edit, a deletion, a reaction; and a
    /// message held up behind them.
    #[test]
    fn failed_changes() {
        use crate::model::{DeletedBy, Deletion, Message, MsgKind, Reaction, SendState};
        let mut app = App::demo();
        let mine = |body: &str| Message {
            sender: "you".into(),
            own: true,
            time: "12:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        };
        let room = &mut app.rooms[0];
        room.typing = None;
        room.messages = vec![
            Message {
                edited: true,
                edit_error: Some("not allowed in this room".into()),
                ..mine("Fixed the typo")
            },
            Message {
                kind: MsgKind::Redacted,
                deleted: Some(Deletion {
                    reason: None,
                    by: DeletedBy::Sender,
                }),
                delete_error: Some(String::new()),
                ..mine("Message deleted")
            },
            Message {
                reactions: vec![Reaction {
                    key: "👍".into(),
                    count: 1,
                    own: true,
                    failed: true,
                }],
                ..mine("Ship it")
            },
            Message {
                state: SendState::Sending,
                held: true,
                ..mine("And one more")
            },
        ];
        insta::assert_snapshot!(render(&mut app, 110, 16));
    }

    /// Deleted messages say why, and who deleted them when it was not the sender: by the
    /// sender, by a moderator with a reason, by a moderator without one, and by us.
    #[test]
    fn deleted_reasons() {
        use crate::model::{DeletedBy, Deletion, Message, MsgKind};
        let mut app = App::demo();
        let carol = || DeletedBy::Other {
            user_id: "@carol:example.org".into(),
            name: "carol".into(),
        };
        let deleted = |time: &str, reason: Option<&str>, by: DeletedBy| Message {
            sender: "bob".into(),
            sender_id: Some("@bob:example.org".into()),
            time: time.into(),
            day: "Today".into(),
            body: "Message deleted".into(),
            kind: MsgKind::Redacted,
            deleted: Some(Deletion {
                reason: reason.map(Into::into),
                by,
            }),
            ..Message::default()
        };
        let room = &mut app.rooms[0];
        room.typing = None;
        room.messages = vec![
            deleted("12:00", Some("sent to the wrong room"), DeletedBy::Sender),
            deleted("12:01", Some("spam link"), carol()),
            deleted("12:02", None, carol()),
            deleted("12:03", Some("off topic"), DeletedBy::Us),
        ];
        insta::assert_snapshot!(render(&mut app, 70, 20));
    }

    /// Several messages of one person in a row: each further one starts with
    /// a muted dot under the header's `●`, on its first line only. A reaction row between
    /// two of them changes nothing, a reply in a run has the dot in front of its quote,
    /// and after the "new" line the sender's header comes again. Without colours
    /// (`NO_COLOR`) and in 256 colours the dot is there all the same, and a selected
    /// message keeps it on its highlight.
    #[test]
    fn several_messages_in_a_row() {
        use crate::model::{Message, MsgKind, Reaction};
        use crate::theme::{Role, Theme};
        use ratatui::buffer::Cell;
        use ratatui::style::{Color, Modifier};
        let said = |sender: &str, body: &str| Message {
            id: body.into(),
            sender: sender.into(),
            time: "12:00".into(),
            day: "Today".into(),
            body: body.into(),
            ..Message::default()
        };
        let messages = vec![
            said("alice", "Three in a row: the first,"),
            said("alice", "the second,"),
            said(
                "alice",
                "and the third, long enough to be wrapped onto a second row.",
            ),
            Message {
                reactions: vec![Reaction {
                    key: "👍".into(),
                    count: 2,
                    own: false,
                    failed: false,
                }],
                ..said("bob", "A reaction under this one.")
            },
            said("bob", "The next one is still bob's."),
            Message {
                reply_to: Some(("alice".into(), "the second,".into())),
                ..said("bob", "A reply in the run.")
            },
            Message {
                kind: MsgKind::ReadMarker,
                ..Message::default()
            },
            said("bob", "After the new line, his header again."),
            said("bob", "And a dot."),
        ];
        // `colours`: what is done to the theme's colours at the start (as for
        // `NO_COLOR`, or a terminal with 256 colours).
        let app_with = |colours: fn(&mut Theme)| {
            let mut app = App::demo();
            colours(&mut app.theme);
            let room = &mut app.rooms[0];
            room.typing = None;
            room.messages = messages.clone();
            app
        };
        // The cell of the dot in front of `text`, as drawn.
        let dot_cell = |app: &mut App, text: &str| -> Cell {
            let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
            terminal.draw(|frame| super::draw(frame, app)).unwrap();
            let buffer = terminal.backend().buffer();
            let want: Vec<String> = format!("· {text}").chars().map(String::from).collect();
            for y in 0..buffer.area.height {
                let cells: Vec<&str> = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                for x in 0..cells.len().saturating_sub(want.len()) {
                    if want
                        .iter()
                        .zip(&cells[x..])
                        .all(|(want, cell)| want == cell)
                    {
                        return buffer[(x as u16, y)].clone();
                    }
                }
            }
            panic!("no dot in front of {text:?}");
        };
        let select = |app: &mut App, at: usize| {
            for _ in 0..messages.len() {
                if app.timeline.selected == Some(at) {
                    return;
                }
                app.perform(Action::SelectOlder);
            }
            assert_eq!(app.timeline.selected, Some(at));
        };

        let mut app = app_with(|_| {});
        let wide = render(&mut app, 80, 30);
        insta::assert_snapshot!("several_messages_in_a_row", wide);
        insta::assert_snapshot!("several_messages_in_a_row_narrow", render(&mut app, 40, 30));
        // Muted: the colour of the header's time.
        let timestamp = app.theme.style(Role::Timestamp).fg.unwrap();
        let dot = dot_cell(&mut app, "the second,");
        assert_eq!(dot.fg, timestamp);
        // Selected: on the highlight, still muted.
        select(&mut app, 1);
        let dot = dot_cell(&mut app, "the second,");
        assert_eq!(dot.fg, timestamp);
        assert_eq!(Some(dot.bg), app.theme.style(Role::MessageSelected).bg);

        // Without colours: the same screen, the dot in it.
        let mut app = app_with(Theme::strip_colors);
        assert_eq!(render(&mut app, 80, 30), wide);
        let dot = dot_cell(&mut app, "the second,");
        assert_eq!((dot.fg, dot.bg), (Color::Reset, Color::Reset));
        assert!(!dot.modifier.contains(Modifier::REVERSED));
        // A selected message is reversed, the dot with it.
        select(&mut app, 1);
        let dot = dot_cell(&mut app, "the second,");
        assert!(dot.modifier.contains(Modifier::REVERSED), "{dot:?}");

        // In 256 colours: the nearest of them.
        let mut app = app_with(Theme::downgrade_to_256);
        assert_eq!(render(&mut app, 80, 30), wide);
        let dot = dot_cell(&mut app, "the second,");
        assert!(matches!(dot.fg, Color::Indexed(_)), "{dot:?}");
    }

    #[test]
    fn formatted_messages() {
        use crate::model::Message;
        let mut app = App::demo();
        let html = |html: &str| Message {
            sender: "alice".into(),
            time: "12:00".into(),
            day: "Today".into(),
            body: "plain fallback".into(),
            html: Some(html.into()),
            ..Message::default()
        };
        let room = &mut app.rooms[0];
        room.typing = None;
        room.messages = vec![
            html(
                "Some <strong>bold</strong>, <em>italic</em>, <del>struck</del> and <code>code</code>.",
            ),
            html(
                "<blockquote><p>A quote that is long enough to need wrapping onto a second row here.</p></blockquote><p>And the answer.</p>",
            ),
            html("<ul><li>first</li><li>second</li></ul><ol><li>one</li><li>two</li></ol>"),
            html(
                "<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre>",
            ),
            html(
                "A <a href=\"https://example.org\">link</a> and a <span data-mx-spoiler>secret</span>.",
            ),
        ];
        insta::assert_snapshot!("formatted_covered", render(&mut app, 64, 30));
        // Selecting the message uncovers its spoiler.
        app.perform(Action::SelectOlder);
        insta::assert_snapshot!("formatted_revealed", render(&mut app, 64, 30));
    }

    #[test]
    fn table_messages() {
        use crate::model::Message;
        let msg = |html: &str| Message {
            sender: "alice".into(),
            time: "12:00".into(),
            day: "Today".into(),
            body: "plain table fallback".into(),
            html: Some(html.into()),
            ..Message::default()
        };

        // 80x24: aligned table with right-aligned numbers & inline formatting + wrapped multi-line table.
        let mut app = App::demo();
        app.rooms[0].typing = None;
        app.rooms[0].messages = vec![
            msg("<table>\
                    <thead><tr>\
                        <th>Client</th>\
                        <th align=\"center\">Status</th>\
                        <th align=\"right\">Ms</th>\
                    </tr></thead>\
                    <tbody>\
                        <tr><td><strong>Terminal</strong></td><td align=\"center\"><code>ok</code></td><td align=\"right\">12</td></tr>\
                        <tr><td><a href=\"https://example.org\">Browser</a></td><td align=\"center\"><em>ready</em></td><td align=\"right\">108</td></tr>\
                    </tbody>\
                </table>"),
            msg("<table>\
                    <thead><tr><th>ID</th><th>Notes</th></tr></thead>\
                    <tbody>\
                        <tr><td>1</td><td>Cells wrap cleanly inside their column when a note is longer than the pane</td></tr>\
                        <tr><td>2</td><td>Short</td></tr>\
                    </tbody>\
                </table>"),
        ];
        insta::assert_snapshot!("tables_80x24", render(&mut app, 80, 24));

        // 40-col phone width: compact 2-column table with CJK/emoji and empty cell still fits as a grid.
        let mut narrow_fit = App::demo();
        narrow_fit.rooms[0].typing = None;
        narrow_fit.rooms[0].messages = vec![msg("<table>\
                <thead><tr><th>項目</th><th>値</th></tr></thead>\
                <tbody>\
                    <tr><td>日本語</td><td>確認 🦀</td></tr>\
                    <tr><td>Empty</td><td></td></tr>\
                </tbody>\
            </table>")];
        insta::assert_snapshot!("tables_narrow_fits_40", render(&mut narrow_fit, 40, 24));

        // 40-col phone width: wide 4-column table with ragged row flips to "Header: value" blocks.
        let mut narrow_fallback = App::demo();
        narrow_fallback.rooms[0].typing = None;
        narrow_fallback.rooms[0].messages = vec![msg("<table>\
                <thead><tr><th>Server</th><th>Version</th><th>Memory</th><th>Notes</th></tr></thead>\
                <tbody>\
                    <tr><td><strong>Tuwunel</strong></td><td>2.1.0</td><td>640 MB</td><td>Live homeserver with Matrix v1.19</td></tr>\
                    <tr><td>Continuwuity</td><td>26.11</td></tr>\
                </tbody>\
            </table>")];
        insta::assert_snapshot!(
            "tables_narrow_fallback_40",
            render(&mut narrow_fallback, 40, 24)
        );

        // Huge table hitting column cap shows the truncation note cleanly at 80x24.
        let huge_cols = format!(
            "<table><thead><tr>{}</tr></thead><tbody><tr>{}</tr></tbody></table>",
            (1..=40)
                .map(|i| format!("<th>C{i}</th>"))
                .collect::<String>(),
            (1..=40)
                .map(|i| format!("<td>{i}</td>"))
                .collect::<String>(),
        );
        let mut huge_app = App::demo();
        huge_app.rooms[0].typing = None;
        huge_app.rooms[0].messages = vec![msg(&huge_cols)];
        let huge_text = render(&mut huge_app, 80, 24);
        assert!(huge_text.contains("8 more columns omitted"), "{huge_text}");
    }

    #[test]
    fn login_form() {
        let mut app = App::demo();
        app.rooms.clear();
        app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    /// The login screen with `homeserver` typed, as drawn.
    fn login_with(
        homeserver: &str,
        platform: crate::platform::Platform,
        size: (u16, u16),
    ) -> String {
        use crate::modal::Modal;
        let mut app = App::demo();
        app.set_platform(platform);
        app.rooms.clear();
        app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
        let Some(Modal::Login(form)) = &mut app.modal else {
            panic!("no login screen");
        };
        form.homeserver = crate::lineedit::LineEdit::from(homeserver.to_owned());
        render(&mut app, size.0, size.1)
    }

    #[test]
    fn a_homeserver_on_plain_http_elsewhere_is_said_to_let_others_read_the_password() {
        use crate::platform::Platform::Terminal;
        let long = "http:// lets others read your password and who you write to.";
        let short = "Others can read your password.";
        for (size, said) in [
            ((100, 30), long),
            ((80, 24), long),
            ((41, 24), short),
            ((36, 24), short),
            // No room for the whole form: said where a note goes.
            ((80, 12), long),
            ((41, 14), short),
        ] {
            for typed in ["http://matrix.example.org", " HTTP://192.0.2.7:8008/ "] {
                let screen = login_with(typed, Terminal, size);
                assert!(screen.contains(said), "{size:?} {typed}\n{screen}");
                assert!(screen.contains("Password"), "{size:?}\n{screen}");
                assert!(screen.contains("Log in"), "{size:?}\n{screen}");
            }
        }
        // Nothing else moves for it.
        let without = login_with("https://matrix.example.org", Terminal, (80, 24));
        let with = login_with("http://matrix.example.org", Terminal, (80, 24));
        let differ = without.lines().zip(with.lines()).filter(|(a, b)| a != b);
        assert_eq!(differ.count(), 2, "{with}");
    }

    #[test]
    fn a_homeserver_on_https_or_this_machine_has_no_line_about_http() {
        use crate::platform::Platform::{Browser, Terminal};
        for typed in [
            "",
            "matrix.org",
            "https://matrix.example.org",
            "http://localhost:8008",
            "http://127.0.0.1:8008",
            "http://[::1]:8008",
            "http://",
            "http",
        ] {
            for platform in [Terminal, Browser] {
                for size in [(80, 24), (41, 24), (80, 12)] {
                    let screen = login_with(typed, platform, size);
                    assert!(!screen.contains("thers"), "{typed}\n{screen}");
                    assert!(!screen.contains("https:// server"), "{typed}\n{screen}");
                }
            }
        }
    }

    /// The page's content security policy lets no request to a server on plain http out
    /// (`web/index.html`), so there the line says that. A page that came over plain http
    /// itself may have its server beside it.
    #[test]
    fn the_browser_app_says_that_it_reaches_no_homeserver_on_plain_http() {
        use crate::platform::Platform::Browser;
        for (size, said) in [
            ((80, 24), "The browser app can only reach https:// servers."),
            ((41, 24), "Needs an https:// server."),
        ] {
            let screen = login_with("http://matrix.example.org", Browser, size);
            assert!(screen.contains(said), "{screen}");
            assert!(!screen.contains("read your password"), "{screen}");
        }

        let mut app = App::demo();
        app.set_platform(Browser);
        app.set_browser_login_offered(false);
        app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
        let Some(crate::modal::Modal::Login(form)) = &mut app.modal else {
            panic!("no login screen");
        };
        form.homeserver = crate::lineedit::LineEdit::from("http://matrix.example.org".to_owned());
        let screen = render(&mut app, 80, 24);
        assert!(
            screen.contains("lets others read your password"),
            "{screen}"
        );
    }

    #[test]
    fn a_login_again_on_plain_http_has_the_line_of_the_login_screen() {
        use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
        use crate::platform::Platform::{self, Browser, Terminal};
        let again = |homeserver: &str, kind, platform: Platform, size: (u16, u16)| {
            let mut app = App::demo();
            app.set_platform(platform);
            app.rooms.clear();
            app.on_matrix(MatrixEvent::NeedReauth {
                target: ReauthTarget {
                    homeserver: homeserver.into(),
                    user_id: "@alice:example.org".into(),
                    device_id: "DEV1".into(),
                    kind,
                    client_id: None,
                },
                reason: "Session expired; log in again to keep this device.".into(),
            });
            render(&mut app, size.0, size.1)
        };
        let long = "http:// lets others read your password and who you write to.";
        let short = "Others can read your password.";
        for kind in [ReauthKind::Password, ReauthKind::Browser] {
            for (size, said) in [
                ((100, 30), long),
                ((80, 24), long),
                ((41, 24), short),
                ((36, 24), short),
                ((80, 12), long),
            ] {
                // (A page that has a session there came over plain http itself.)
                for platform in [Terminal, Browser] {
                    let screen = again("http://192.0.2.7:8008/", kind, platform, size);
                    assert!(screen.contains(said), "{size:?} {kind:?}\n{screen}");
                    assert!(screen.contains("@alice"), "{size:?}\n{screen}");
                    assert!(screen.contains("Log in"), "{size:?}\n{screen}");
                }
            }
            for safe in ["https://matrix.example.org/", "http://127.0.0.1:8008/"] {
                let screen = again(safe, kind, Terminal, (80, 24));
                assert!(!screen.contains("thers"), "{safe}\n{screen}");
            }
            // Nothing else moves for it.
            let without = again("https://matrix.example.org/", kind, Terminal, (80, 24));
            let with = again("http://matrix.example.org/", kind, Terminal, (80, 24));
            let differ = without.lines().zip(with.lines()).filter(|(a, b)| a != b);
            assert_eq!(differ.count(), 2, "{with}");
        }
    }

    #[test]
    fn reauth_login_modes_render_fixed_identity() {
        use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
        let mut app = App::demo();
        app.rooms.clear();

        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:example.org".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "Session expired; log in again to keep this device.".into(),
        });
        app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued: crate::matrix::Queued::Nothing,
            drafts: Vec::new(),
        });
        let rendered_pw = render(&mut app, 100, 30);
        insta::assert_snapshot!("reauth_form", rendered_pw);
        assert!(rendered_pw.contains("Re-authenticate session"));
        assert!(rendered_pw.contains("https://example.org"));
        assert!(rendered_pw.contains("@alice:example.org"));
        assert!(rendered_pw.contains("Password"));
        assert!(rendered_pw.contains("Log in"));
        assert!(!rendered_pw.contains("Log in with browser"));
        // Esc shows the offer to log out, which says what it loses; the focus stays. (The demo
        // itself has nothing to log out of.)
        let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
        app.connect_for_test(handle);
        app.on_event(key(KeyCode::Esc));
        insta::assert_snapshot!("reauth_form_offers_logout", render(&mut app, 100, 30));

        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://sso.example.org".into(),
                user_id: "@alice:sso.example.org".into(),
                device_id: "DEV2".into(),
                kind: ReauthKind::Browser,
                client_id: Some("cid".into()),
            },
            reason: "Session expired; approve in browser to keep this device.".into(),
        });
        let rendered_br = render(&mut app, 100, 30);
        assert!(rendered_br.contains("Re-authenticate session"));
        assert!(rendered_br.contains("@alice:sso.example.org"));
        assert!(rendered_br.contains("Log in with browser"));
        assert!(!rendered_br.contains("Password"));
    }

    #[test]
    fn command_palette() {
        let mut app = App::demo();
        app.perform(Action::OpenPalette);
        insta::assert_snapshot!(render(&mut app, 100, 30));
        insta::assert_snapshot!("command_palette_narrow", render(&mut app, 46, 16));
        for c in "rat".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        insta::assert_snapshot!("command_palette_filtered", render(&mut app, 100, 30));
    }

    #[test]
    fn global_search() {
        use crate::matrix::SearchHit;
        use crate::modal::Modal;

        let mut app = App::demo();
        app.perform(Action::SearchEverywhere);
        insta::assert_snapshot!("global_search_empty", render(&mut app, 100, 30));

        if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
            s.query.set("deadline");
            s.active_query = "deadline".into();
            s.hits = vec![
                SearchHit {
                    room_id: "!design:example.org".into(),
                    event_id: "$1".into(),
                    thread_root: None,
                    room_name: "Design".into(),
                    sender: "Nora".into(),
                    date: "Today".into(),
                    snippet: "We should keep the Friday deadline after all".into(),
                },
                SearchHit {
                    room_id: "!ops:example.org".into(),
                    event_id: "$2".into(),
                    thread_root: None,
                    room_name: "Ops & Releases".into(),
                    sender: "Ben".into(),
                    date: "12 Nov".into(),
                    snippet: "Wait until everyone signs off on the release checklist before moving the deadline into next week".into(),
                },
            ];
            s.place.selected = 0;
        }
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    /// The search box says how far the fetch of older messages has got.
    #[test]
    fn global_search_history() {
        use crate::matrix::{HistoryRun, MatrixEvent, SearchHit};
        use crate::modal::Modal;

        let mut app = App::demo();
        app.perform(Action::SearchEverywhere);
        app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Waiting));
        let shown = render(&mut app, 100, 30);
        assert!(
            shown.contains("Searches messages on this device "),
            "{shown}"
        );
        assert!(shown.contains("Fetching older messages…"), "{shown}");
        let running = HistoryRun::Running {
            back_to: "28 Aug".into(),
        };
        app.on_matrix(MatrixEvent::SearchHistory(running.clone()));
        insta::assert_snapshot!("global_search_history_running", render(&mut app, 100, 30));
        app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Done {
            back_to: "28 Aug".into(),
        }));
        insta::assert_snapshot!("global_search_history_done", render(&mut app, 100, 30));
        app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Stopped));
        let shown = render(&mut app, 100, 30);
        assert!(
            shown.contains("Fetching older messages stopped; it goes on at the next start"),
            "{shown}"
        );

        // Matches while fetching: the note row says so.
        app.on_matrix(MatrixEvent::SearchHistory(running));
        let hit = SearchHit {
            room_id: "!design:example.org".into(),
            event_id: "$1".into(),
            thread_root: None,
            room_name: "Design".into(),
            sender: "Nora".into(),
            date: "Today".into(),
            snippet: "We should keep the Friday deadline after all".into(),
        };
        if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
            s.query.set("deadline");
            s.active_query = "deadline".into();
            s.hits = vec![hit.clone()];
        }
        let shown = render(&mut app, 100, 30);
        assert!(
            shown.contains("Still fetching older messages: search again later for more"),
            "{shown}"
        );
        // The search's own note asks the user to do something: it wins.
        if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
            s.note = Some("Showing the newest 200 matches — refine your search".into());
        }
        let shown = render(&mut app, 100, 30);
        assert!(shown.contains("Showing the newest 200 matches"), "{shown}");
        assert!(!shown.contains("Still fetching"), "{shown}");
        // No matches while fetching.
        if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
            s.note = None;
            s.hits.clear();
        }
        let shown = render(&mut app, 100, 30);
        assert!(
            shown.contains("no matches yet; still fetching older messages"),
            "{shown}"
        );
        // Done: no note, a plain "no matches".
        app.on_matrix(MatrixEvent::SearchHistory(HistoryRun::Done {
            back_to: "28 Aug".into(),
        }));
        let shown = render(&mut app, 100, 30);
        assert!(shown.contains("  no matches "), "{shown}");
        if let Some(Modal::GlobalSearch(s)) = &mut app.modal {
            s.hits = vec![hit];
        }
        let shown = render(&mut app, 100, 30);
        assert!(!shown.contains("Still fetching"), "{shown}");
        // Logged out: back to what the box said before.
        app.reset_session();
        assert_eq!(app.history_run, HistoryRun::Off);
    }

    #[test]
    fn composer_completions() {
        let mut app = App::demo();
        for c in "hey @".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn every_key_in_the_help_can_be_reached() {
        let mut app = App::demo();
        let last = app.keymap.bindings().last().unwrap().description;
        // When tall enough, everything is there at once; smaller windows scroll.
        app.perform(Action::ToggleHelp);
        let text = render(&mut app, 100, 60);
        for binding in app.keymap.bindings() {
            assert!(
                text.contains(binding.description),
                "{}",
                binding.description
            );
        }
        assert!(text.contains("Ctrl-Q      Quit"));
        // (The footer's "wheel scrolls" is not the scroll hint.)
        assert!(!text.contains("↑↓ scroll"));
        // In smaller windows what does not fit is a few presses away, in both
        // layouts, and the way back as well.
        for (w, h) in [(100, 32), (100, 30), (100, 24), (80, 24), (60, 12)] {
            let mut app = App::demo();
            app.perform(Action::ToggleHelp);
            let text = render(&mut app, w, h);
            assert!(text.contains("↑↓ scroll"), "{w}x{h}");
            assert!(!text.contains(last), "{w}x{h}");
            let mut seen = text;
            for _ in 0..80 {
                app.on_event(key(KeyCode::Down));
                seen.push_str(&render(&mut app, w, h));
            }
            for binding in app.keymap.bindings() {
                assert!(
                    seen.contains(binding.description),
                    "{w}x{h}: {}",
                    binding.description
                );
            }
            assert!(render(&mut app, w, h).contains(last), "{w}x{h}");
            // Not scrolled past the end: one step up changes the view.
            let bottom = render(&mut app, w, h);
            app.on_event(key(KeyCode::Up));
            assert_ne!(render(&mut app, w, h), bottom, "{w}x{h}");
            app.on_event(key(KeyCode::Home));
            assert!(render(&mut app, w, h).contains("Next pane"), "{w}x{h}");
            // Opened again, it starts at the top.
            app.on_event(key(KeyCode::End));
            app.on_event(key(KeyCode::Esc));
            assert!(!app.help_open);
            app.perform(Action::ToggleHelp);
            assert_eq!(app.help_lines.scroll, 0);
        }
    }

    #[test]
    fn the_help_pages_by_what_is_in_sight_and_its_title_says_where_it_is() {
        for (w, h) in [(100, 24), (80, 24), (40, 30)] {
            let mut app = App::demo();
            app.perform(Action::ToggleHelp);
            // The first and the last line in sight, and how many there are.
            let mut lines = |code: Option<KeyCode>| -> (usize, usize, usize) {
                if let Some(code) = code {
                    app.on_event(key(code));
                }
                let text = render(&mut app, w, h);
                let (_, title) = text.split_once(" Keys · ").expect("the title says where");
                let (first, rest) = title.split_once('–').unwrap();
                let (last, rest) = rest.split_once(" of ").unwrap();
                let total = rest.split_once(' ').unwrap().0;
                let number = |text: &str| text.parse().unwrap();
                (number(first), number(last), number(total))
            };
            let (first, page, total) = lines(None);
            assert_eq!(first, 1, "{w}x{h}");
            assert!(page > 11 && total > page + 11, "{w}x{h}: {page} of {total}");
            // The last line of a page is the first of the next.
            let next = (page.min(total - page + 1), (2 * page - 1).min(total), total);
            assert_eq!(lines(Some(KeyCode::PageDown)), next, "{w}x{h}");
            assert_eq!(lines(Some(KeyCode::Down)).2, total, "{w}x{h}");
            lines(Some(KeyCode::Up));
            let end = (total - page + 1, total, total);
            assert_eq!(lines(Some(KeyCode::End)), end, "{w}x{h}");
            // Back by a page, not to the top.
            let before = (total - page + 1).saturating_sub(page - 1).max(1);
            let back = (before, before + page - 1, total);
            assert_eq!(lines(Some(KeyCode::PageUp)), back, "{w}x{h}");
            assert_eq!(lines(Some(KeyCode::End)), end, "{w}x{h}");
            assert_eq!(lines(Some(KeyCode::Home)), (1, page, total), "{w}x{h}");
        }
    }

    /// The context menu of one of our own messages, with Delete selected, which asks first, or
    /// not, and a title, hanging from the far corner.
    fn menu_modal(delete: bool) -> Option<crate::modal::Modal> {
        use crate::menu::{Anchor, Menu, MessageFacts, Target, message_items};
        let message = crate::model::Message {
            body: "hello".into(),
            own: true,
            ..Default::default()
        };
        let keys = crate::keymap::Keymap::default();
        let items = message_items(&message, MessageFacts::default(), &keys);
        let target = Target::Composer {
            room_id: "rust".into(),
        };
        let mut menu = Menu::new(target, "A title", items, Anchor::at(u16::MAX, u16::MAX))?;
        if delete {
            menu.selected = menu.items.iter().position(|item| item.label == "Delete")?;
        }
        Some(crate::modal::Modal::Menu(menu))
    }

    /// The popups `tiny_sizes_do_not_panic` draws: some in states of their own, then one
    /// of every kind (`modal::tests::every_popup`).
    fn tiny_size_modals() -> Vec<Option<crate::modal::Modal>> {
        use crate::modal::{EmojiPicker, LoginForm, Modal, RecoveryForm, SettingsMenu};
        let mut with_palette = App::demo();
        with_palette.perform(Action::OpenPalette);
        let palette_modal = with_palette.modal.take();
        let mut with_global_search = App::demo();
        with_global_search.perform(Action::SearchEverywhere);
        let global_search_modal = with_global_search.modal.take();
        use crate::manage::{InfoPopup, NewPopup, Stage};
        let mut create = NewPopup::new(Stage::Create);
        create.error = Some("an error".into());
        let mut with_info = App::demo();
        with_info.perform(Action::RoomInfo);
        let Some(Modal::RoomInfo(mut info)) = with_info.modal.take() else {
            panic!("room info did not open");
        };
        info.on_top = crate::manage::OnTop::Field(crate::manage::InfoRow::Topic, "a topic".into());
        let _: &InfoPopup = &info;
        let with_keybinds = Some(Modal::Keybinds(crate::keymap::Editor::new(
            &crate::keymap::Keymap::default(),
        )));
        let modals = [
            None,
            Some(Modal::Emoji(EmojiPicker::default())),
            Some(Modal::Settings(SettingsMenu::default())),
            Some(Modal::Login(LoginForm::new(Some("an error".into())))),
            Some(Modal::Login(LoginForm::reauth(
                crate::matrix::ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: "@alice:example.org".into(),
                    device_id: "DEV1".into(),
                    kind: crate::matrix::ReauthKind::Password,
                    client_id: None,
                },
                "Session expired.".into(),
            ))),
            Some(Modal::Login(LoginForm::reauth(
                crate::matrix::ReauthTarget {
                    homeserver: "https://sso.example.org".into(),
                    user_id: "@alice:sso.example.org".into(),
                    device_id: "DEV2".into(),
                    kind: crate::matrix::ReauthKind::Browser,
                    client_id: Some("cid".into()),
                },
                "Session expired.".into(),
            ))),
            Some(Modal::Recovery(RecoveryForm::default())),
            palette_modal,
            global_search_modal,
            with_keybinds,
            Some(Modal::New(Box::new(NewPopup::new(Stage::Choose)))),
            Some(Modal::New(Box::new(NewPopup::new(Stage::Browse)))),
            Some(Modal::New(Box::new(create))),
            Some(Modal::RoomInfo(info)),
            menu_modal(false),
            menu_modal(true),
            {
                let mut pinned =
                    crate::modal::PinnedPopup::open("!r:example.org".into(), "rust".into(), true);
                pinned.set_items(
                    vec![crate::model::PinnedMessage {
                        event_id: "$p1:example.org".into(),
                        sender: "carol".into(),
                        sender_id: Some("@carol:example.org".into()),
                        day: "Today".into(),
                        date: None,
                        time: "09:12".into(),
                        snippet: "Pinned message snippet".into(),
                        redacted: false,
                        undecryptable: false,
                        ignored: false,
                    }],
                    None,
                );
                Some(Modal::Pinned(pinned))
            },
            Some(Modal::Threads(crate::modal::ThreadsPopup::new(
                "rust".into(),
                "rust".into(),
                1,
                vec![crate::model::ThreadInfo {
                    root: "demo:0".into(),
                    sender: "alice".into(),
                    text: "A thread".into(),
                    replies: 2,
                    latest_sender: Some("bob".into()),
                    latest_when: Some("10:32".into()),
                    unread: true,
                    mine: false,
                }],
                false,
            ))),
            Some(Modal::ReasonConfirm(
                crate::modal::ReasonConfirmPopup::redact(
                    "!r:example.org".into(),
                    crate::model::ItemRef::Event("$p1:example.org".into()),
                    "carol".into(),
                    "Off-topic preview text".into(),
                    false,
                ),
            )),
            Some(Modal::ReasonConfirm(crate::modal::ReasonConfirmPopup::ban(
                "!r:example.org".into(),
                "@bob:example.org".into(),
                "bob".into(),
            ))),
            Some(Modal::CrashNote(crate::modal::CrashNotePopup::new(
                crate::crash::CrashNote::parse(&crate::crash::format_note(
                    crate::platform::Platform::Terminal,
                    crate::crash::CrashPart::Ui,
                    Some("717c556 (release)"),
                    Some("x86_64-unknown-linux-gnu"),
                    Some("engine/src/ui/timeline.rs"),
                    Some(412),
                    Some(1_797_430_925),
                ))
                .expect("valid crash note fixture"),
            ))),
        ];
        let every_kind = crate::modal::tests::every_popup().into_iter().map(Some);
        modals.into_iter().chain(every_kind).collect()
    }

    /// The popups of [`tiny_size_modals`] over the demo, each `false`; and, `true`, the
    /// popups whose rows come from the app, over an app that has some (see [`populate`]).
    fn tiny_size_scenes() -> Vec<(Option<crate::modal::Modal>, bool)> {
        use crate::modal::Modal;
        tiny_size_modals()
            .into_iter()
            .map(|modal| (modal, false))
            .chain(
                [
                    Modal::Identities(crate::identity::IdentitiesPopup::default()),
                    Modal::Saved(crate::saved::SavedPopup::list()),
                    Modal::Verify(crate::verify::VerifyPopup::flow()),
                ]
                .map(|modal| (Some(modal), true)),
            )
            .collect()
    }

    /// Gives the demo what some popups list: people whose identity changed, saved
    /// messages, and a verification at the comparing of its emoji.
    fn populate(app: &mut App) {
        use crate::identity::{ChangedPerson, Warning};
        use crate::matrix::{SasEmoji, VerifyStage, VerifyUpdate};
        let open = app.open_index().expect("a room is open");
        let watch = app.identities.watch(app.rooms[open].id.clone());
        let people = [
            ("@bob:example.org", "Bob", Warning::Changed),
            (
                "@carol:example.org",
                "Carol with a name too long for any row",
                Warning::Changed,
            ),
            ("@dave:example.org", "Dave", Warning::VerifiedChanged),
        ]
        .map(|(id, name, warning)| ChangedPerson::new(id.into(), Some(name), false, warning));
        app.identities.listed(watch, people.into(), 5);
        for index in 0..app.rooms[open].messages.len().min(4) {
            app.timeline.selected = Some(index);
            app.perform(Action::SaveForLater);
        }
        app.timeline.selected = None;
        assert!(app.bookmarks.store.len() > 1 && app.identities.people.len() == 3);
        let emoji = ["🐶", "🔑", "🎸", "☂️", "🚀", "🌵", "📕"].map(|symbol| SasEmoji {
            symbol: symbol.into(),
            name: "Umbrella with a long name".into(),
        });
        app.verify.flow = Some(VerifyUpdate {
            flow: 1,
            peer: "a phone with a long device name".into(),
            own: true,
            one_device: false,
            this_device: true,
            peer_verified: false,
            stage: VerifyStage::Compare {
                emoji: emoji.into(),
                decimals: (1234, 5678, 9012),
            },
        });
    }

    #[test]
    fn tiny_sizes_do_not_panic() {
        // Every size up to 30 by 12 (a layout subtraction that goes below zero shows at
        // one of them), then a few wide or flat ones.
        let sizes: Vec<(u16, u16)> = (0..=30)
            .flat_map(|w| (0..=12).map(move |h| (w, h)))
            .chain([(61, 5), (200, 2), (80, 24)])
            .collect();
        // Drawn only: the test backend cannot print a screen without columns.
        let draw = |app: &mut App, width: u16, height: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| super::draw(frame, app)).unwrap();
        };
        // Some 20,000 screens: the popups are shared out to a few threads, each making
        // its own (a panic in one fails the test when the scope ends).
        let threads = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(8);
        let crash_note_fixture = crate::crash::format_note(
            crate::platform::Platform::Terminal,
            crate::crash::CrashPart::Ui,
            Some("717c556 (release)"),
            Some("x86_64-unknown-linux-gnu"),
            Some("engine/src/ui/timeline.rs"),
            Some(412),
            Some(1_797_430_925),
        );
        std::thread::scope(|scope| {
            for first in 0..threads {
                let sizes = &sizes;
                let crash_note_fixture = &crash_note_fixture;
                scope.spawn(move || {
                    let scenes = tiny_size_scenes().into_iter().skip(first).step_by(threads);
                    for (modal, populated) in scenes {
                        let mut app = App::demo();
                        if modal.is_none() {
                            app.set_crash_note(Some(crash_note_fixture.clone()));
                        }
                        app.perform(Action::ToggleHelp);
                        if populated {
                            populate(&mut app);
                        }
                        app.modal = modal;
                        for &(w, h) in sizes {
                            // (Anew at every size: where there is no room for it, it is over.)
                            if let Some(crate::modal::Modal::Menu(menu)) = &app.modal
                                && let Some(run) = menu.asks_first(menu.selected)
                            {
                                app.set_window_asks(Some(About::Entry(run)));
                            }
                            draw(&mut app, w, h);
                            if app.modal.is_none() {
                                app.perform(Action::FocusNext);
                            }
                        }
                    }
                });
            }
        });
        // Also exercise the completion popup across all tiny sizes.
        let mut completed = App::demo();
        for c in "@".chars() {
            completed.on_event(key(KeyCode::Char(c)));
        }
        for &(w, h) in &sizes {
            draw(&mut completed, w, h);
        }
        // Also exercise the stepping picture viewer (timeline and gallery) across all tiny sizes.
        let mut tv_app = App::demo();
        tv_app.images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
        let mut room = crate::model::Room::new("!tiny", "Tiny", crate::model::RoomKind::Room);
        for id in ["p1", "p2"] {
            room.messages.push(crate::model::Message {
                id: id.into(),
                item: Some(crate::model::ItemRef::Event(format!("${id}"))),
                sender: "alice".into(),
                body: format!("🖼  {id}.png"),
                image: Some(crate::images::testing::remote_image(
                    &format!("mxc://example.org/{id}"),
                    Some((640, 480)),
                )),
                ..crate::model::Message::default()
            });
        }
        tv_app.rooms = vec![room];
        tv_app.active = 0;
        tv_app.timeline.selected = Some(1);
        tv_app.perform(Action::Open);
        assert!(tv_app.viewer_nav().is_some());
        for &(w, h) in &sizes {
            draw(&mut tv_app, w, h);
        }
        // Gallery viewer with video Play button + arrows across all tiny sizes.
        tv_app.on_event(key(KeyCode::Esc));
        tv_app.perform(Action::OpenGallery);
        tv_app.on_event(key(KeyCode::Enter));
        assert!(tv_app.viewer_nav().is_some_and(|n| n.from_gallery));
        for &(w, h) in &sizes {
            draw(&mut tv_app, w, h);
        }
    }

    #[test]
    fn triage_sidebar_spaces_low_priority_and_filters() {
        use crate::action::Action;
        use crate::matrix::SpaceSummary;
        use crate::model::{Room, RoomKind};

        let mut app = App::demo();
        let mut quiet = Room::new("!quiet:example.org", "archive", RoomKind::LowPriority);
        quiet.unread = 1;
        quiet.bold = true;
        let mut direct_low = Room::new("!dm_low:example.org", "erin", RoomKind::LowPriority);
        direct_low.direct = true;
        direct_low.unread = 2;
        direct_low.bold = true;
        app.rooms.push(quiet);
        app.rooms.push(direct_low);
        app.spaces = vec![
            SpaceSummary {
                id: "!work:example.org".into(),
                name: "Work".into(),
                level: 0,
                rooms: vec!["rust".into(), "bob".into(), "!dm_low:example.org".into()],
                ..Default::default()
            },
            SpaceSummary {
                id: "!misc:example.org".into(),
                name: "Misc".into(),
                level: 0,
                rooms: vec!["design".into(), "!quiet:example.org".into()],
                ..Default::default()
            },
        ];
        app.select_space(Some(0));
        app.perform(Action::FilterUnread);
        app.timeline.detached = true;
        app.timeline.detached_new = 3;
        app.timeline.reached_end = false;
        app.perform(Action::SelectOlder);
        app.perform(Action::SelectOlder);
        insta::assert_snapshot!(render(&mut app, 100, 30));
    }

    #[test]
    fn narrow_sidebar_quick_filters() {
        use crate::action::Action;

        let mut app = App::demo();
        app.sidebar.width = 16;
        app.perform(Action::FilterUnread);
        app.perform(Action::FilterPeople);
        insta::assert_snapshot!(render(&mut app, 80, 24));
    }

    /// A pinned list loaded before midnight, or kept in the worker's cache from the day
    /// before, names each message's day as it is when the list is drawn.
    #[test]
    fn the_pinned_list_names_the_day_as_it_is_when_drawn() {
        use crate::action::Action;
        use crate::modal::Modal;
        use crate::model::PinnedMessage;

        let today = jiff::civil::date(2026, 12, 16);
        let mut app = App::demo();
        app.date_clock = crate::dates::Clock::Fixed(today);
        app.on_tick();
        app.perform(Action::OpenPinned);
        let Some(Modal::Pinned(popup)) = &mut app.modal else {
            panic!("no pinned list");
        };
        popup.set_items(
            vec![PinnedMessage {
                event_id: "$1".into(),
                sender: "carol".into(),
                sender_id: Some("@carol:example.org".into()),
                day: String::new(),
                date: Some(today),
                time: "23:50".into(),
                snippet: "good night".into(),
                redacted: false,
                undecryptable: false,
                ignored: false,
            }],
            None,
        );
        let shown = render(&mut app, 100, 30);
        assert!(shown.contains("Today 23:50"), "{shown}");
        app.date_clock = crate::dates::Clock::Fixed(today.tomorrow().unwrap());
        app.on_tick();
        let shown = render(&mut app, 100, 30);
        assert!(shown.contains("Yesterday 23:50"), "{shown}");
        app.date_clock = crate::dates::Clock::Fixed(jiff::civil::date(2026, 12, 20));
        app.on_tick();
        let shown = render(&mut app, 100, 30);
        assert!(shown.contains("Wed 16 Dec 2026 23:50"), "{shown}");
    }

    #[test]
    fn moderation_modals_and_pinned_toast_snapshots() {
        use crate::action::Action;
        use crate::matrix::{MemberRole, RoomDetails, RoomMember};
        use crate::modal::Modal;
        use crate::model::PinnedMessage;

        // Pinned messages popup (normal + redacted pin).
        let mut pinned_app = App::demo();
        pinned_app.perform(Action::OpenPinned);
        if let Some(Modal::Pinned(ref mut popup)) = pinned_app.modal {
            popup.can_pin = true;
            popup.set_items(
                vec![
                    PinnedMessage {
                        event_id: "$1".into(),
                        sender: "carol".into(),
                        sender_id: Some("@carol:example.org".into()),
                        day: "Today".into(),
                        date: None,
                        time: "09:12".into(),
                        snippet: "Is the sliding sync proxy still needed?".into(),
                        redacted: false,
                        undecryptable: false,
                        ignored: false,
                    },
                    PinnedMessage {
                        event_id: "$2".into(),
                        sender: "bob".into(),
                        sender_id: Some("@bob:example.org".into()),
                        day: "Yesterday".into(),
                        date: None,
                        time: "18:04".into(),
                        snippet: String::new(),
                        redacted: true,
                        undecryptable: false,
                        ignored: false,
                    },
                ],
                None,
            );
        }
        insta::assert_snapshot!("pinned_popup", render(&mut pinned_app, 100, 30));

        // ReasonConfirmPopup (redact).
        let mut redact_app = App::demo();
        let mut redact_modal = crate::modal::ReasonConfirmPopup::redact(
            redact_app.rooms[redact_app.active].id.clone(),
            crate::model::ItemRef::Event("$1".into()),
            "carol".into(),
            "Morning! Is the sliding sync proxy still needed?".into(),
            false,
        );
        redact_modal.reason.set("duplicate question");
        redact_app.modal = Some(Modal::ReasonConfirm(redact_modal));
        insta::assert_snapshot!("reason_confirm_redact", render(&mut redact_app, 100, 30));

        // RoomInfo showing Banned section, custom power level, and inline BanPrompt.
        let mut info_app = App::demo();
        info_app.perform(Action::RoomInfo);
        if let Some(Modal::RoomInfo(ref mut info)) = info_app.modal {
            info.details = Some(RoomDetails {
                name: "rust".into(),
                topic: "Matrix TUI dev".into(),
                joined: 3,
                own_power_level: 100,
                admin_count: 1,
                members: vec![
                    RoomMember {
                        user_id: "@alice:example.org".into(),
                        name: "alice".into(),
                        role: MemberRole::Admin,
                        power_level: 100,
                        own: true,
                        role_editable: true,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: "@carol:example.org".into(),
                        name: "carol".into(),
                        role: MemberRole::Moderator,
                        power_level: 75,
                        bannable: true,
                        role_editable: true,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: "@eve:example.org".into(),
                        name: "eve".into(),
                        role: MemberRole::User,
                        power_level: 0,
                        banned: true,
                        unbannable: true,
                        ..RoomMember::default()
                    },
                ],
                ..RoomDetails::default()
            });
            info.select(crate::manage::InfoRow::Member(1));
            info.on_top = crate::manage::OnTop::Reason(crate::manage::BanPrompt::new(
                "@carol:example.org".into(),
                "carol".into(),
            ));
        }
        insta::assert_snapshot!("room_info_moderation", render(&mut info_app, 100, 30));

        // Timeline "(pinned)" badge + Forwarded toast with "Open ->" button.
        let mut toast_app = App::demo();
        if let Some(first) = toast_app.rooms[toast_app.active].messages.get_mut(1) {
            first.pinned = true;
        }
        let target_id = toast_app.rooms[1].id.clone();
        toast_app.on_matrix(crate::matrix::MatrixEvent::ForwardResult {
            to_room_id: target_id,
            to_room_name: "design".into(),
            result: Ok(()),
        });
        insta::assert_snapshot!(
            "pinned_badge_and_forward_toast",
            render(&mut toast_app, 100, 30)
        );
    }

    #[test]
    fn the_emoji_picker_stays_on_screen_when_the_composer_is_not_drawn() {
        use crate::modal::{EmojiPicker, Modal};
        use crate::ui::hit::HitId;

        // Drawn above the composer of a large window.
        let mut app = App::demo();
        app.modal = Some(Modal::Emoji(EmojiPicker::default()));
        render(&mut app, 120, 40);
        assert!(app.composer_view.area.y > 30);

        // The window shrinks to one pane, and that is the room list: there is no
        // composer to sit by, and where it was is far below the window now.
        app.focus = Pane::Sidebar;
        render(&mut app, 50, 14);
        let picker = app
            .hits
            .rect_of(HitId::Overlay)
            .expect("the picker is drawn");
        assert_eq!(picker.intersection(app.screen), picker, "{picker:?}");
        // Nor is anything else placed by it.
        assert!(app.composer_view.area.is_empty());
        assert!(app.composer_view.cursor.is_none());
    }

    /// Demo app with 24 numbered messages in the open room, enough to overflow both
    /// tall (30-row) and short (14-row) viewports deterministically.
    fn refit_app() -> App {
        use crate::model::{Message, MsgKind, SendState};
        let mut app = App::demo();
        let messages: Vec<Message> = (1..=24)
            .map(|n| Message {
                id: format!("m{n:02}"),
                sender: if n % 2 == 1 { "alice" } else { "bob" }.into(),
                time: format!("10:{n:02}"),
                day: "Today".into(),
                body: format!("Message {n:02}"),
                kind: MsgKind::Text,
                state: SendState::Sent,
                ..Message::default()
            })
            .collect();
        app.rooms[app.active].messages = messages;
        app.timeline_rev += 1;
        app
    }

    #[test]
    fn timeline_height_refit_keeps_selected_message() {
        use crate::input::InputEvent;
        use crate::ui::hit::HitId;

        let mut app = refit_app();
        // Draw tall first so `page` is recorded.
        let _ = render(&mut app, 100, 30);
        // Move up into the timeline to select a message near the top of the tall view.
        for _ in 0..13 {
            app.perform(Action::SelectOlder);
        }
        let selected = app.timeline.selected.expect("message selected");
        let label = app.rooms[app.active].messages[selected].body.clone();
        let tall = render(&mut app, 100, 30);
        assert!(tall.contains(&label), "{label} not on tall screen:\n{tall}");
        assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
        insta::assert_snapshot!("timeline_height_refit_tall", tall);

        // Shrink the window (terminal resize or phone keyboard): the selected message
        // stays in view instead of scrolling off the top.
        app.on_event(InputEvent::Resize(100, 14));
        let short = render(&mut app, 100, 14);
        assert!(
            short.contains(&label),
            "{label} lost after shrinking:\n{short}"
        );
        assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
        insta::assert_snapshot!("timeline_height_refit_short", short);

        // Grow tall again: the selected message remains visible and scroll is fitted.
        app.on_event(InputEvent::Resize(100, 30));
        let tall_again = render(&mut app, 100, 30);
        assert!(
            tall_again.contains(&label),
            "{label} lost after growing tall again:\n{tall_again}"
        );
        assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
        insta::assert_snapshot!("timeline_height_refit_tall_again", tall_again);
    }

    #[test]
    fn height_change_keeps_newest_at_bottom_when_following() {
        let mut app = refit_app();
        let tall = render(&mut app, 100, 30);
        assert_eq!(app.timeline.scroll, 0);
        assert!(tall.contains("Message 24"), "{tall}");

        let short = render(&mut app, 100, 14);
        assert_eq!(app.timeline.scroll, 0);
        assert!(short.contains("Message 24"), "{short}");

        let tall_again = render(&mut app, 100, 30);
        assert_eq!(app.timeline.scroll, 0);
        assert!(tall_again.contains("Message 24"), "{tall_again}");
    }

    #[test]
    fn height_change_clamps_scroll_to_new_range() {
        let mut app = refit_app();
        // Draw short and scroll all the way to the oldest message.
        let _ = render(&mut app, 100, 12);
        app.perform(Action::JumpToOldest);
        let _ = render(&mut app, 100, 12);
        let scroll_short = app.timeline.scroll;
        assert!(scroll_short > 0);

        // Grow taller: max_scroll shrinks, so scroll is clamped to the new range and
        // the oldest message stays at the top.
        let tall = render(&mut app, 100, 30);
        assert!(
            app.timeline.scroll < scroll_short,
            "expected scroll {} < {scroll_short}",
            app.timeline.scroll
        );
        assert!(tall.contains("Message 01"), "{tall}");

        // Grow tall enough to hold every message: scroll clamps all the way to 0.
        let huge = render(&mut app, 100, 80);
        assert_eq!(app.timeline.scroll, 0);
        assert!(
            huge.contains("Message 01") && huge.contains("Message 24"),
            "{huge}"
        );
    }

    #[test]
    fn same_height_does_not_refit_scroll() {
        use crate::ui::hit::HitId;

        let mut app = refit_app();
        let _ = render(&mut app, 100, 30);
        // Select an older message near the top of the tall view.
        for _ in 0..13 {
            app.perform(Action::SelectOlder);
        }
        let selected = app.timeline.selected.expect("selected");
        let _ = render(&mut app, 100, 30);
        assert!(app.hits.rect_of(HitId::Message(selected)).is_some());
        assert!(!app.timeline.reveal_selected);

        // Changing height refits once to keep `selected` in view...
        let _ = render(&mut app, 100, 14);
        assert!(app.hits.rect_of(HitId::Message(selected)).is_some());

        // ...then scrolling away at the same height is left alone on subsequent frames.
        app.perform(Action::PageDown);
        app.perform(Action::PageDown);
        let _ = render(&mut app, 100, 14);
        assert!(
            app.hits.rect_of(HitId::Message(selected)).is_none(),
            "selected message should be scrolled off screen"
        );
        let scrolled = app.timeline.scroll;
        let _ = render(&mut app, 100, 14);
        assert_eq!(app.timeline.scroll, scrolled);
        assert!(app.hits.rect_of(HitId::Message(selected)).is_none());

        // And once scrolled away from selection, another height change does not yank
        // back to the off-screen selection.
        let _ = render(&mut app, 100, 10);
        assert!(app.hits.rect_of(HitId::Message(selected)).is_none());
    }

    #[test]
    fn phone_keybar_snapshots() {
        use crate::lineedit::LineEdit;
        use crate::manage::{InfoPopup, NewPopup, SettingSubview, Stage as NewStage};
        use crate::matrix::{RoomDetails, RoomSettingsPower, UserMatch};
        use crate::modal::Modal;

        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        insta::assert_snapshot!("phone_keybar_chat", render(&mut app, 40, 20));
        insta::assert_snapshot!("phone_keybar_narrow_36", render(&mut app, 36, 20));

        // Short chat viewport (landscape + keyboard + multi-line draft): key bar does not
        // fit above the composer and falls back cleanly above the status line (M2).
        app.composer.set_text("line 1\nline 2\nline 3\nline 4");
        insta::assert_snapshot!("phone_keybar_short_40x8", render(&mut app, 40, 8));
        app.composer.take();

        // No-composer view (narrow room list): key bar sits directly above the status line.
        app.perform(Action::Focus(Pane::Sidebar));
        insta::assert_snapshot!("phone_keybar_rooms", render(&mut app, 40, 20));

        // Settings overlay (no text focus): key bar sits directly above the status line
        // with its 10 fixed keys and an inert Pst.
        app.perform(Action::OpenSettings);
        insta::assert_snapshot!("phone_keybar_settings", render(&mut app, 40, 20));
        app.modal = None;

        // Narrow 36-col phone with popups whose buttons have long labels ("Start chat",
        // "Open profile", "Create local"): the key bar keeps every key (L2).
        let start_chat = NewPopup::new(NewStage::Direct);
        app.modal = Some(Modal::New(Box::new(start_chat)));
        insta::assert_snapshot!("phone_keybar_long_start_chat_36", render(&mut app, 36, 20));

        let mut open_profile = NewPopup::new(NewStage::Direct);
        open_profile.user.set("@bo");
        open_profile.user_results.push(UserMatch {
            user_id: "@bob:example.org".into(),
            display_name: Some("Bob".into()),
            avatar: None,
        });
        open_profile.go_user_search(crate::lists::Move::Down);
        app.modal = Some(Modal::New(Box::new(open_profile)));
        insta::assert_snapshot!(
            "phone_keybar_long_open_profile_36",
            render(&mut app, 36, 20)
        );

        let room = app.rooms[0].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(RoomDetails {
            settings_power: RoomSettingsPower {
                can_aliases: true,
                ..RoomSettingsPower::default()
            },
            ..RoomDetails::default()
        });
        info.on_top = crate::manage::OnTop::Page(SettingSubview::Addresses {
            input: LineEdit::new(),
            focus: 0,
            selected: 0,
            error: None,
            notice: None,
        });
        app.modal = Some(Modal::RoomInfo(Box::new(info)));
        insta::assert_snapshot!(
            "phone_keybar_long_create_local_36",
            render(&mut app, 36, 20)
        );
    }

    #[test]
    fn phone_keybar_hits_latch_submit_and_browser_paste() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::keybar::{BarKey, LatchState};
        use crate::ui::hit::HitId;

        let click_at = |app: &mut App, x: u16, y: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }));
        };

        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        let _ = render(&mut app, 40, 20);

        // Key bar sits in a 3-row band with 1 inert blank row above and 1 below above the
        // composer box; fixed keys + Paste are on the bar while composer's Send moves to
        // the 6x3 Send block right of the composer box.
        let composer_rect = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        let text_rect = app.text_focus_rect().unwrap();
        assert!(text_rect.1 >= composer_rect.y && text_rect.1 < composer_rect.bottom());
        for key in BarKey::FIXED.into_iter().chain([BarKey::Paste]) {
            let r = app
                .hits
                .rect_of(HitId::KeyBar(key))
                .unwrap_or_else(|| panic!("missing HitId::KeyBar({key:?}) at 40 cols"));
            assert_eq!(r.height, 3, "{key:?} should span 3 rows");
            assert_eq!(
                r.bottom() + 1,
                composer_rect.y,
                "{key:?} should sit above 1-row bottom margin above composer"
            );
            assert_eq!(app.key_bar_hit(r.x, r.y), Some(key));
            assert_eq!(app.key_bar_hit(r.x, r.y + 1), Some(key));
            assert_eq!(app.key_bar_hit(r.x, r.y + 2), Some(key));
        }
        let send_block = app.hits.rect_of(HitId::ComposerSend).unwrap();
        assert_eq!(send_block.width, 6);
        assert_eq!(send_block.height, 3);
        assert_eq!(send_block.x, composer_rect.right() + 1);
        assert_eq!(send_block.bottom(), composer_rect.bottom());

        // Ctrl taps toggle Off <-> Latched; long-press locks with a toast; tap releases.
        let ctrl_r = app.hits.rect_of(HitId::KeyBar(BarKey::Ctrl)).unwrap();
        click_at(&mut app, ctrl_r.x, ctrl_r.y);
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Latched);
        click_at(&mut app, ctrl_r.x, ctrl_r.y);
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Off);
        app.long_press_bar_key(BarKey::Ctrl);
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Locked);
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Ctrl is locked: tap Ctrl to release")
        );
        click_at(&mut app, ctrl_r.x, ctrl_r.y);
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Off);
        app.long_press_bar_key(BarKey::Alt);
        assert_eq!(app.key_bar_latch().alt, LatchState::Locked);
        assert_eq!(
            app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Alt is locked: tap Alt to release")
        );
        let alt_r = app.hits.rect_of(HitId::KeyBar(BarKey::Alt)).unwrap();
        click_at(&mut app, alt_r.x, alt_r.y);
        assert_eq!(app.key_bar_latch().alt, LatchState::Off);

        // Send block submits the composer draft.
        app.composer.insert("hello phone");
        let _ = render(&mut app, 40, 20);
        let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
        click_at(&mut app, send_r.x, send_r.y);
        assert!(app.composer.is_empty());

        // ☰ opens the command palette, keeps the key bar directly above "3 Message" with
        // "Run" (composer keeps its full box and bottom border at the exact same rows),
        // dims & backdrops the composer and status line (M4), updates text_focus_rect,
        // and Esc on the key bar closes it.
        let _ = render(&mut app, 40, 20);
        let composer_before_popup = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        let pal_r = app.hits.rect_of(HitId::KeyBar(BarKey::Palette)).unwrap();
        click_at(&mut app, pal_r.x, pal_r.y);
        assert!(matches!(app.modal, Some(crate::modal::Modal::Palette(_))));
        {
            let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            // Composer and status line are dimmed via the browser's single-layer backdrop
            // overlay (not per-cell Modifier::DIM) and covered by HitId::Backdrop while a
            // popup is open; composer keeps its bottom border row directly above status.
            assert!(
                !terminal.backend().buffer()[(0, 19)]
                    .modifier
                    .contains(ratatui::style::Modifier::DIM),
                "browser status line must not use per-cell Modifier::DIM under a popup"
            );
            assert!(
                !terminal.backend().buffer()[(0, 18)]
                    .modifier
                    .contains(ratatui::style::Modifier::DIM),
                "browser composer bottom border must not use per-cell Modifier::DIM under a popup"
            );
            assert!(
                app.backdrop_dim().iter().any(|r| r.contains(0, 19)),
                "status line must be covered by browser backdrop dim under a popup"
            );
            assert!(
                app.backdrop_dim().iter().any(|r| r.contains(0, 18)),
                "composer bottom border must be covered by browser backdrop dim under a popup"
            );
            assert_eq!(
                terminal.backend().buffer()[(0, 18)].symbol(),
                "╰",
                "composer must keep its bottom border row under a popup"
            );
            assert_eq!(app.hits.at(35, 19), Some(HitId::Backdrop));
            assert_eq!(
                app.hits.at(5, composer_before_popup.y + 1),
                Some(HitId::Backdrop)
            );
            // Composer stayed at the exact same y coordinate (no jump).
            assert_eq!(
                app.composer_view.area.y,
                composer_before_popup.y + 1,
                "composer must not jump when a popup opens"
            );
            // Key bar itself is NOT dimmed under a popup.
            let esc_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
            assert!(
                !terminal.backend().buffer()[(esc_r.x, esc_r.y)]
                    .modifier
                    .contains(ratatui::style::Modifier::DIM),
                "key bar must stay bright under a popup"
            );
            assert!(
                !app.backdrop_dim()
                    .iter()
                    .any(|r| r.contains(esc_r.x, esc_r.y)),
                "key bar must stay uncovered by browser backdrop dim under a popup"
            );
        }
        let esc_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        assert_eq!(
            esc_r.bottom() + 1,
            composer_before_popup.y,
            "overlay key bar must stay above 1-row margin above the composer box"
        );
        assert!(app.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
        assert!(app.text_focus_rect().is_some());

        // Tapping the status line ("F3 rat-dark") closes the palette via Backdrop and
        // never cycles the theme underneath (M4).
        let theme_before = app.theme.name.clone();
        click_at(&mut app, 35, 19);
        assert!(
            app.modal.is_none(),
            "status-line backdrop tap closes palette"
        );
        assert_eq!(
            app.theme.name, theme_before,
            "status-line tap under popup must not trigger F3 theme cycle"
        );

        // With Login open, tapping the status line neither closes Login nor triggers F3.
        app.modal = Some(crate::modal::Modal::Login(crate::modal::LoginForm::new(
            None,
        )));
        let _ = render(&mut app, 40, 20);
        assert_eq!(app.hits.at(35, 19), Some(HitId::Backdrop));
        click_at(&mut app, 35, 19);
        assert!(matches!(app.modal, Some(crate::modal::Modal::Login(_))));
        assert_eq!(app.theme.name, theme_before);
        app.modal = None;

        // Tapping a disabled Send block does not consume a one-shot Ctrl/Alt latch (N3).
        let _ = render(&mut app, 40, 20);
        let ctrl_r = app.hits.rect_of(HitId::KeyBar(BarKey::Ctrl)).unwrap();
        let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
        click_at(&mut app, ctrl_r.x, ctrl_r.y);
        assert_eq!(app.key_bar_latch().ctrl, LatchState::Latched);
        click_at(&mut app, send_r.x, send_r.y);
        assert_eq!(
            app.key_bar_latch().ctrl,
            LatchState::Latched,
            "disabled Send block must not consume a one-shot Ctrl latch"
        );
        app.set_key_bar_latch(crate::keybar::ModifierLatch::default());

        // Send block is drawn muted when the composer is empty (doing nothing on click)
        // and highlighted with Pill once there is text to send.
        {
            let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
            let send_col = send_r.x + (send_r.width - 1) / 2;
            let send_row = send_r.y + send_r.height / 2;
            let surface_bg = app
                .theme
                .style(crate::theme::Role::MessageSelected)
                .bg
                .unwrap();
            let expected_fg = super::composer::disabled_send_fg(&app.theme, surface_bg).unwrap();
            assert_eq!(
                terminal.backend().buffer()[(send_col, send_row)].fg,
                expected_fg
            );
            assert_eq!(
                terminal.backend().buffer()[(send_col, send_row)].symbol(),
                super::composer::SEND_GLYPH
            );
            app.composer.set_text("hi");
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
            let send_col = send_r.x + (send_r.width - 1) / 2;
            let send_row = send_r.y + send_r.height / 2;
            let pill = app.theme.style(crate::theme::Role::Pill);
            assert_eq!(
                terminal.backend().buffer()[(send_col, send_row)].bg,
                pill.bg.unwrap()
            );
            assert_eq!(
                terminal.backend().buffer()[(send_col, send_row)].fg,
                pill.fg.unwrap()
            );
            app.composer.take();
        }

        // Releasing a splitter drag over a key-bar cell must not be swallowed (L5).
        let _ = render(&mut app, 100, 24);
        let split_r = app.hits.rect_of(HitId::Splitter).unwrap();
        let kb_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let width_before = app.sidebar.width;
        click_at(&mut app, split_r.x, split_r.y);
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: split_r.x + 4,
            row: split_r.y,
            modifiers: KeyModifiers::NONE,
        }));
        let width_dragged = app.sidebar.width;
        assert_ne!(
            width_dragged, width_before,
            "splitter drag should resize sidebar"
        );
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: kb_r.x,
            row: kb_r.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: split_r.x + 12,
            row: split_r.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(
            app.sidebar.width, width_dragged,
            "MouseUp over a key-bar cell must still end a splitter drag"
        );

        // Composer menu Paste is offered only on coarse-pointer browsers (phones), never on
        // desktop browsers even when mr.keybar=always (L3).
        let _ = render(&mut app, 40, 20);
        let c = app.hits.rect_of(HitId::ComposerText).unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: c.x,
            row: c.y,
            modifiers: KeyModifiers::NONE,
        }));
        let has_paste_desktop = matches!(
            &app.modal,
            Some(crate::modal::Modal::Menu(m)) if m.items.iter().any(|i| i.label == "Paste")
        );
        assert!(
            !has_paste_desktop,
            "desktop browser composer menu must not include Paste"
        );
        app.modal = None;

        app.set_coarse_pointer(true);
        let _ = render(&mut app, 40, 20);
        let c = app.hits.rect_of(HitId::ComposerText).unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: c.x,
            row: c.y,
            modifiers: KeyModifiers::NONE,
        }));
        let has_paste_phone = matches!(
            &app.modal,
            Some(crate::modal::Modal::Menu(m)) if m.items.iter().any(|i| i.label == "Paste")
        );
        assert!(
            has_paste_phone,
            "coarse-pointer browser composer menu must include Paste"
        );
        app.on_event(key(KeyCode::Enter));
        assert!(
            app.take_os_requests()
                .iter()
                .any(|r| matches!(r, crate::app::OsRequest::ReadClipboard { .. }))
        );
    }

    #[test]
    fn phone_narrow_popups_failed_send_toast_and_room_info_snapshots() {
        use crate::manage::{InfoPopup, InfoRow};
        use crate::matrix::{RoomDetails, RoomMember};
        use crate::modal::Modal;
        use crate::model::{Message, MsgKind, SendState};

        // Item 2: shrunk phone height (41x23, soft keyboard up) with Command palette open
        // over chat — key bar stays directly above "3 Message", box keeps its bottom border.
        let mut pal_app = App::demo();
        pal_app.set_platform(crate::platform::Platform::Browser);
        pal_app.set_key_bar(true);
        pal_app.perform(Action::OpenPalette);
        insta::assert_snapshot!("phone_keybar_palette_41x23", render(&mut pal_app, 41, 23));

        // Item 3: failed send reason wraps onto further rows inside the message at 40 cols,
        // in both terminal and browser.
        let make_failed_app = |browser: bool| {
            let mut app = App::demo();
            if browser {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            let room = &mut app.rooms[app.active];
            room.messages.push(Message {
                id: "local-fail-40".into(),
                sender: "you".into(),
                body: "Did this reach the server?".into(),
                time: "10:15".into(),
                day: "Today".into(),
                own: true,
                kind: MsgKind::Text,
                state: SendState::Failed,
                send_error: Some("the server could not be reached".into()),
                ..Message::default()
            });
            app
        };
        insta::assert_snapshot!(
            "failed_send_wraps_40_terminal",
            render(&mut make_failed_app(false), 40, 20)
        );
        insta::assert_snapshot!(
            "failed_send_wraps_40_browser",
            render(&mut make_failed_app(true), 40, 20)
        );

        // Item 4(a): toast at 41 columns gets the whole status line (theme label gives way)
        // and wraps to a second row when it still does not fit, in both terminal and browser.
        let make_toast_app = |browser: bool, text: &str| {
            let mut app = App::demo();
            if browser {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            app.toast = Some((text.to_owned(), crate::time::Instant::now()));
            app
        };
        insta::assert_snapshot!(
            "toast_41_terminal",
            render(
                &mut make_toast_app(false, "Notifications: blocked in browser"),
                41,
                23
            )
        );
        insta::assert_snapshot!(
            "toast_41_browser",
            render(
                &mut make_toast_app(true, "Notifications: blocked in browser"),
                41,
                23
            )
        );
        insta::assert_snapshot!(
            "toast_wrapped_41_terminal",
            render(
                &mut make_toast_app(
                    false,
                    "Notifications: blocked by browser; allow them in site settings"
                ),
                41,
                23
            )
        );
        insta::assert_snapshot!(
            "toast_wrapped_41_browser",
            render(
                &mut make_toast_app(
                    true,
                    "Notifications: blocked by browser; allow them in site settings"
                ),
                41,
                23
            )
        );

        // Item 4(b): Room info's Leave hint wraps at 41 columns with "↓ more" keeping its
        // own place at the bottom-right, in both terminal and browser.
        let make_room_info_app = |browser: bool| {
            let mut app = App::demo();
            if browser {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            let room = app.rooms[app.active].clone();
            let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
            info.details = Some(RoomDetails {
                members: [
                    "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi",
                ]
                .into_iter()
                .map(|name| RoomMember {
                    user_id: format!("@{name}:example.org"),
                    name: name.to_owned(),
                    ..RoomMember::default()
                })
                .collect(),
                ..RoomDetails::default()
            });
            info.selected = info
                .rows()
                .iter()
                .position(|r| *r == InfoRow::Leave)
                .expect("Leave row");
            info.reveal = true;
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            app
        };
        insta::assert_snapshot!(
            "room_info_leave_hint_41_terminal",
            render(&mut make_room_info_app(false), 41, 23)
        );
        insta::assert_snapshot!(
            "room_info_leave_hint_41_browser",
            render(&mut make_room_info_app(true), 41, 23)
        );

        // Item 4(c): status-line notices ("⚠ set up encryption") get the whole line at 41
        // columns instead of being cut off by "F3 rat-dark", and wrap onto a second row
        // when even the full line is too narrow.
        let make_notice_app = |browser: bool| {
            use crate::matrix::{DeviceTrust, Identity, MatrixEvent, Security, SyncStatus};
            let mut app = App::demo();
            app.user_id = Some("@me:example.org".into());
            app.sync = Some(SyncStatus::Synced);
            app.on_matrix(MatrixEvent::Security(Security {
                device: DeviceTrust::Unverified,
                identity: Identity::Missing,
                ..Security::default()
            }));
            if browser {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            app
        };
        let mut notice_term = make_notice_app(false);
        insta::assert_snapshot!(
            "status_notice_41_terminal",
            render(&mut notice_term, 41, 23)
        );
        assert!(
            notice_term
                .hits
                .rect_of(super::HitId::Do(Action::StartVerification))
                .is_some(),
            "uncut status notice must stay clickable"
        );
        let mut notice_web = make_notice_app(true);
        insta::assert_snapshot!("status_notice_41_browser", render(&mut notice_web, 41, 23));
        assert!(
            notice_web
                .hits
                .rect_of(super::HitId::Do(Action::StartVerification))
                .is_some(),
            "uncut browser status notice must stay clickable"
        );
        // Ultra-narrow width forces the notice to wrap onto two status rows, both clickable.
        let mut notice_wrapped = make_notice_app(false);
        let wrapped_view = render(&mut notice_wrapped, 18, 12);
        assert_eq!(super::status::height(&notice_wrapped, 18, 12), 2);
        assert!(wrapped_view.contains("⚠ set up"));
        assert!(wrapped_view.contains("encryption"));
        assert_eq!(
            notice_wrapped.hits.at(2, 10),
            Some(super::HitId::Do(Action::StartVerification))
        );
        assert_eq!(
            notice_wrapped.hits.at(2, 11),
            Some(super::HitId::Do(Action::StartVerification))
        );

        // Item 5: one-line fields scroll horizontally with the caret and show `…` where
        // text is hidden — login form at 41 columns with a 40-char Homeserver address and
        // the caret at the end, in both terminal and browser.
        let make_login_scroll_app = |browser: bool| {
            let mut app = App::demo();
            if browser {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
            }
            let mut form = crate::modal::LoginForm::new(None);
            let addr = "https://local-homeserver.example.org:443";
            assert_eq!(addr.len(), 40);
            form.homeserver.set(addr);
            app.modal = Some(Modal::Login(form));
            app
        };
        let mut login_term = make_login_scroll_app(false);
        let login_term_view = render(&mut login_term, 41, 23);
        assert!(login_term_view.contains("…rver.example.org:443"));
        insta::assert_snapshot!("login_homeserver_scroll_41_terminal", login_term_view);

        let mut login_web = make_login_scroll_app(true);
        let login_web_view = render(&mut login_web, 41, 23);
        assert!(login_web_view.contains("…rver.example.org:443"));
        insta::assert_snapshot!("login_homeserver_scroll_41_browser", login_web_view);
    }

    #[test]
    fn phone_round2_short_popups_keybar_paste_toast_popup_and_room_info_scroll() {
        use super::HitId;
        use crate::devices::{
            ImportForm, KeysPopup, KeysStage, SessionStage, SessionsPopup, SignOut,
        };
        use crate::input::{
            InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
            ShellCommand,
        };
        use crate::keybar::BarKey;
        use crate::manage::InfoPopup;
        use crate::matrix::{RoomDetails, RoomMember};
        use crate::modal::{LoginForm, Modal, RecoveryForm};

        let click = |app: &mut App, x: u16, y: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }));
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }));
        };

        // Item 1: 100x8 landscape + Gboard (palette draws in rows 0..6, key bar directly
        // above status line, message box hidden under popup) and 41x12 portrait + Gboard
        // with a 6-line draft (composer shrinks to 3 rows so palette fits above key bar).
        let mut pal_100x8 = App::demo();
        pal_100x8.set_platform(crate::platform::Platform::Browser);
        pal_100x8.set_key_bar(true);
        pal_100x8.perform(Action::OpenPalette);
        let view_100x8 = render(&mut pal_100x8, 100, 8);
        assert!(
            view_100x8.contains("Command palette"),
            "palette must draw visibly at 100x8:\n{view_100x8}"
        );
        insta::assert_snapshot!("phone_keybar_palette_100x8", view_100x8);

        let mut pal_41x12 = App::demo();
        pal_41x12.set_platform(crate::platform::Platform::Browser);
        pal_41x12.set_key_bar(true);
        pal_41x12
            .composer
            .insert("row 1\nrow 2\nrow 3\nrow 4\nrow 5\nrow 6");
        pal_41x12.perform(Action::OpenPalette);
        let view_41x12 = render(&mut pal_41x12, 41, 12);
        assert!(
            view_41x12.contains("Command palette"),
            "palette must draw visibly at 41x12 even with 6-line draft:\n{view_41x12}"
        );
        insta::assert_snapshot!("phone_keybar_palette_41x12", view_41x12);

        // Item 4: Room info with members_loading while the last row is selected keeps the
        // selected last row visible above the wrapped hint across repeated frames.
        let mut ri_app = App::demo();
        ri_app.set_platform(crate::platform::Platform::Browser);
        ri_app.set_key_bar(true);
        let room = ri_app.rooms[ri_app.active].clone();
        let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
        info.details = Some(RoomDetails {
            members_loading: true,
            members: ["alice", "bob", "carol", "dave", "erin", "frank"]
                .into_iter()
                .map(|name| RoomMember {
                    user_id: format!("@{name}:example.org"),
                    name: name.to_owned(),
                    ..RoomMember::default()
                })
                .collect(),
            ..RoomDetails::default()
        });
        let last_idx = info.rows().len() - 1;
        info.selected = last_idx;
        info.reveal = true;
        ri_app.modal = Some(Modal::RoomInfo(Box::new(info)));
        for pass in 0..3 {
            let rendered = render(&mut ri_app, 41, 16);
            assert!(
                rendered.contains("› frank"),
                "pass {pass}: selected last row (frank) must not be covered by hint:\n{rendered}"
            );
            let Modal::RoomInfo(cur) = ri_app.modal.as_ref().unwrap() else {
                unreachable!()
            };
            assert!(
                cur.scroll > 0,
                "pass {pass}: info.scroll must be stored and non-zero for last row"
            );
        }

        // Item 5: completion popup open state is exposed for coarse-pointer Enter routing
        // and Enter accepts the completion.
        let mut comp_app = App::demo();
        comp_app.set_platform(crate::platform::Platform::Browser);
        assert!(!comp_app.completion_open());
        comp_app.on_event(InputEvent::Edit {
            text: "@al".into(),
            cursor: 3,
        });
        assert!(
            comp_app.completion_open(),
            "typing @al in composer opens mention completion"
        );
        comp_app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(!comp_app.completion_open());
        assert!(
            comp_app.composer.text().contains("alice"),
            "Enter must accept completion, got {:?}",
            comp_app.composer.text()
        );

        // Item 6: tapping empty space or dimmed Paste on the key bar band never closes Help.
        let mut help_app = App::demo();
        help_app.set_platform(crate::platform::Platform::Browser);
        help_app.set_key_bar(true);
        help_app.help_open = true;
        // At 41 cols, tapping the inert dimmed Pst on the right must be Overlay and not close Help.
        let _ = render(&mut help_app, 41, 23);
        let esc_r41 = help_app
            .hits
            .rect_of(HitId::KeyBar(BarKey::Esc))
            .expect("esc key rect");
        assert_eq!(help_app.hits.at(39, esc_r41.y + 1), Some(HitId::Overlay));
        click(&mut help_app, 39, esc_r41.y + 1);
        assert!(help_app.help_open);
        // At 66 cols (one-pane, wider than the 60-col full bar), tapping empty space between →
        // and flush-right Paste must also be Overlay and never close Help.
        help_app.sidebar.hidden = true;
        let _ = render(&mut help_app, 66, 23);
        let right_rect = help_app
            .hits
            .rect_of(HitId::KeyBar(BarKey::Right))
            .expect("right arrow key rect");
        let empty_x = right_rect.right() + 2;
        assert!(empty_x < 66 - 5, "left of Paste");
        assert_eq!(
            help_app.hits.at(empty_x, right_rect.y + 1),
            Some(HitId::Overlay),
            "empty space on key bar row must be Overlay, not Backdrop"
        );
        click(&mut help_app, empty_x, right_rect.y + 1);
        assert!(
            help_app.help_open,
            "tapping empty space on key bar row must not dismiss Help"
        );

        // Item 7: on phone layout (`key_bar = true`), an overflowing toast stays 1 row with
        // trailing `…`, keeps the composer/keybar unshifted, and opens a full-text popup
        // when tapped.
        let long_toast = "Notifications: blocked by browser; allow them in site settings";
        let mut toast_app = App::demo();
        toast_app.set_platform(crate::platform::Platform::Browser);
        toast_app.set_key_bar(true);
        toast_app.toast = Some((long_toast.to_owned(), crate::time::Instant::now()));
        let toast_view = render(&mut toast_app, 41, 23);
        assert_eq!(super::status::height(&toast_app, 41, 23), 1);
        assert!(
            toast_view.contains('…'),
            "overflowing phone toast must end with ellipsis:\n{toast_view}"
        );
        let td = toast_app
            .hits
            .rect_of(HitId::ToastDetails)
            .expect("truncated phone toast must register ToastDetails hit");
        click(&mut toast_app, td.x + 2, td.y);
        assert!(
            matches!(toast_app.modal, Some(Modal::Toast(_))),
            "tapping truncated phone toast opens Modal::Toast"
        );
        let popup_view = render(&mut toast_app, 41, 23);
        assert!(popup_view.contains("allow them in site settings"));
        insta::assert_snapshot!("toast_popup_41_browser", popup_view);
        toast_app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(toast_app.modal.is_none());

        // Item 8: Paste key on phone key bar at 41 and 36 cols ("Pst" at both) for
        // Recovery key (secret), plus clipboard read -> paste routing into all secret and
        // text targets and error toast on failed read.
        let make_recovery_app = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            app.modal = Some(Modal::Recovery(RecoveryForm::default()));
            app
        };
        let mut rec_41 = make_recovery_app();
        let rec_41_view = render(&mut rec_41, 41, 23);
        assert!(rec_41_view.contains("≡ Esc Tab Ctl Alt  ↵   ←") && rec_41_view.contains("→  Pst"));
        assert!(rec_41.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
        insta::assert_snapshot!("phone_keybar_paste_recovery_41", rec_41_view);

        let mut rec_36 = make_recovery_app();
        let rec_36_view = render(&mut rec_36, 36, 23);
        assert!(rec_36_view.contains("≡ Esc Tab Ctl Alt  ↵  ←") && rec_36_view.contains("→ Pst"));
        assert!(!rec_36_view.contains('⎘'));
        assert!(rec_36.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
        insta::assert_snapshot!("phone_keybar_paste_recovery_36", rec_36_view);

        // At 54 cols (one-pane), full "Paste" fits with 4-col tiles.
        let mut rec_54 = make_recovery_app();
        rec_54.sidebar.hidden = true;
        let rec_54_view = render(&mut rec_54, 54, 23);
        assert!(rec_54_view.contains("☰   Esc") && rec_54_view.contains("→    Paste"));
        assert!(rec_54.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());

        // Tapping Paste emits OsRequest::ReadClipboard and InputEvent::Paste populates the
        // recovery key (secret) target.
        let paste_rect = rec_41
            .hits
            .rect_of(HitId::KeyBar(BarKey::Paste))
            .expect("Paste key hit");
        click(&mut rec_41, paste_rect.x, paste_rect.y);
        let reqs = rec_41.take_os_requests();
        assert_eq!(reqs.len(), 1);
        let crate::app::OsRequest::ReadClipboard { id: rec_paste_id } = reqs[0] else {
            panic!("expected ReadClipboard, got {reqs:?}");
        };
        rec_41.on_event(InputEvent::Paste("EsTx 1234 ABCD EFGH".into()));
        assert_eq!(
            rec_41.text_focus().expect("recovery focus").text(),
            "EsTx 1234 ABCD EFGH"
        );
        // Denied/failed clipboard read reports a toast when carrying the pending id.
        rec_41.on_paste_failed(rec_paste_id);
        assert_eq!(
            rec_41.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Could not read clipboard")
        );

        // Paste also routes cleanly into Login password, Keys import passphrase, and
        // Sessions sign-out password (secret fields), and disappears when no text target
        // is focused (Help or Timeline unfocused).
        let mut login_pw = App::demo();
        login_pw.set_key_bar(true);
        let mut form = LoginForm::new(None);
        form.focus = 2; // password
        login_pw.modal = Some(Modal::Login(form));
        login_pw.on_event(InputEvent::Shell(ShellCommand::Paste));
        assert!(matches!(
            login_pw.take_os_requests().as_slice(),
            [crate::app::OsRequest::ReadClipboard { .. }]
        ));
        login_pw.on_event(InputEvent::Paste("s3cret!".into()));
        assert_eq!(login_pw.text_focus().unwrap().text(), "s3cret!");

        let mut keys_imp = App::demo();
        keys_imp.set_key_bar(true);
        let mut imp = ImportForm::new();
        imp.focus = 1; // passphrase
        let kp = KeysPopup {
            stage: KeysStage::Import(imp),
            focus: None,
        };
        keys_imp.modal = Some(Modal::Keys(Box::new(kp)));
        keys_imp.on_event(InputEvent::Paste("backup-pass".into()));
        assert_eq!(keys_imp.text_focus().unwrap().text(), "backup-pass");

        let mut sess_so = App::demo();
        sess_so.set_key_bar(true);
        let sp = SessionsPopup {
            stage: SessionStage::SignOut(SignOut {
                device_id: "DEV1".into(),
                label: "Phone".into(),
                request: None,
                password: Some(crate::lineedit::LineEdit::secret()),
                web: None,
                error: None,
                on_confirm: false,
            }),
            ..SessionsPopup::default()
        };
        sess_so.modal = Some(Modal::Sessions(Box::new(sp)));
        sess_so.on_event(InputEvent::Paste("acct-pass".into()));
        assert_eq!(sess_so.text_focus().unwrap().text(), "acct-pass");

        // No Paste key when Timeline (unfocused composer) or Help is active.
        let mut tl_app = App::demo();
        tl_app.set_key_bar(true);
        tl_app.focus = Pane::Timeline;
        let _ = render(&mut tl_app, 41, 23);
        assert!(
            tl_app.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_none(),
            "Paste key must not appear while browsing Timeline"
        );
    }

    #[test]
    fn phone_send_block_layout_styles_hits_and_snapshots() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::keybar::BarKey;
        use crate::theme::{Role, Theme};
        use crate::ui::hit::HitId;
        use ratatui::style::Modifier;

        let click = |app: &mut App, col: u16, row: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let make_phone = |theme_name: &str| {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            app.theme = Theme::builtin(theme_name).expect("builtin theme");
            app
        };

        for (suffix, theme_name) in [("dark", "rat-dark"), ("light", "rat-light")] {
            // 1. 41x23 with a draft (enabled: filled Pill accent + on-accent bold ➤).
            let mut app = make_phone(theme_name);
            app.composer.set_text("Hello there");
            let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
            term.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
            let box_r = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
            assert_eq!(send_r.width, 6);
            assert_eq!(send_r.height, 3);
            assert_eq!(send_r.x, box_r.right() + 1);
            assert_eq!(send_r.bottom(), box_r.bottom());
            assert!(app.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
            let pill = app.theme.style(Role::Pill);
            for y in send_r.y..send_r.bottom() {
                for x in send_r.x..send_r.right() {
                    let cell = &term.backend().buffer()[(x, y)];
                    assert_eq!(cell.bg, pill.bg.unwrap());
                    assert_eq!(cell.fg, pill.fg.unwrap());
                    assert!(cell.modifier.contains(Modifier::BOLD));
                }
            }
            assert_eq!(
                term.backend().buffer()[(send_r.x + 2, send_r.y + 1)].symbol(),
                super::composer::SEND_GLYPH
            );
            insta::assert_snapshot!(
                format!("phone_send_block_draft_41_{suffix}"),
                render(&mut app, 41, 23)
            );

            // 2. 41x23 empty draft (disabled: muted surface_high fill + muted ➤).
            let mut empty = make_phone(theme_name);
            let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
            term.draw(|frame| super::draw(frame, &mut empty)).unwrap();
            let send_r = empty.hits.rect_of(HitId::ComposerSend).unwrap();
            let surface_bg = empty.theme.style(Role::MessageSelected).bg.unwrap();
            let disabled_fg = super::composer::disabled_send_fg(&empty.theme, surface_bg).unwrap();
            for y in send_r.y..send_r.bottom() {
                for x in send_r.x..send_r.right() {
                    let cell = &term.backend().buffer()[(x, y)];
                    assert_eq!(cell.bg, surface_bg);
                    assert_eq!(cell.fg, disabled_fg);
                    assert!(!cell.modifier.contains(Modifier::BOLD));
                }
            }
            insta::assert_snapshot!(
                format!("phone_send_block_empty_41_{suffix}"),
                render(&mut empty, 41, 23)
            );

            // 3. 41x23 with a 3-line draft: box grows to 5 rows, Send block stays 3 rows
            //    tall aligned to the bottom of the box.
            let mut multi = make_phone(theme_name);
            multi.composer.set_text("Line one\nLine two\nLine three");
            let view = render(&mut multi, 41, 23);
            let box_r = multi.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
            let send_r = multi.hits.rect_of(HitId::ComposerSend).unwrap();
            assert_eq!(box_r.height, 5, "3-line draft box should be 5 rows tall");
            assert_eq!(send_r.height, 3, "Send block must stay 3 rows tall");
            assert_eq!(
                send_r.bottom(),
                box_r.bottom(),
                "Send block must align to bottom of multi-line box"
            );
            assert_eq!(send_r.y, box_r.y + 2);
            insta::assert_snapshot!(format!("phone_send_block_multiline_41_{suffix}"), view);

            // 4. 41x23 with Command palette open: Send block dimmed with composer under
            //    backdrop; key bar keeps the palette key (≡) on the left and Pst on the right.
            let mut pal = make_phone(theme_name);
            pal.composer.set_text("Hello there");
            pal.perform(Action::OpenPalette);
            let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
            term.draw(|frame| super::draw(frame, &mut pal)).unwrap();
            assert!(pal.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
            assert!(
                !pal.is_composer_send_hit(37, 20),
                "Send block must not be live under a popup"
            );
            assert_eq!(pal.hits.at(37, 20), Some(HitId::Backdrop));
            assert!(
                !term.backend().buffer()[(37, 20)]
                    .modifier
                    .contains(Modifier::DIM),
                "browser Send block must not use per-cell Modifier::DIM under a popup"
            );
            assert!(
                pal.backdrop_dim().iter().any(|r| r.contains(37, 20)),
                "Send block must be covered by browser backdrop dim under a popup"
            );
            insta::assert_snapshot!(
                format!("phone_send_block_palette_41_{suffix}"),
                render(&mut pal, 41, 23)
            );

            // 5. 36x23: 6-col Send block, every key with "≡", "Ctl" and 2-cell tiles.
            let mut w36 = make_phone(theme_name);
            w36.composer.set_text("Hello");
            let view36 = render(&mut w36, 36, 23);
            let send36 = w36.hits.rect_of(HitId::ComposerSend).unwrap();
            assert_eq!(send36.width, 6);
            assert_eq!(send36.height, 3);
            assert!(view36.contains("≡ Esc Tab Ctl Alt  ↵  ←  ↑  ↓  → Pst"));
            assert!(w36.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
            insta::assert_snapshot!(format!("phone_send_block_36_{suffix}"), view36);
        }

        // Below 36 columns (35x23): Send block narrows to 5 cells (never smaller).
        let mut w35 = make_phone("rat-dark");
        w35.composer.set_text("Hi");
        let _ = render(&mut w35, 35, 23);
        let send35 = w35.hits.rect_of(HitId::ComposerSend).unwrap();
        assert_eq!(send35.width, 5);
        assert_eq!(send35.height, 3);

        // Hit tests: whole block sends; box focuses composer; works with Timeline focused;
        // empty draft does nothing; waiting attachment enables Send.
        let mut hit_app = make_phone("rat-dark");
        hit_app.composer.set_text("Send from corner");
        let _ = render(&mut hit_app, 41, 23);
        let send_r = hit_app.hits.rect_of(HitId::ComposerSend).unwrap();
        let before_msgs = hit_app.room().unwrap().messages.len();
        // Tap bottom-right corner of the Send block.
        click(&mut hit_app, send_r.right() - 1, send_r.bottom() - 1);
        assert!(hit_app.composer.is_empty());
        assert_eq!(hit_app.room().unwrap().messages.len(), before_msgs + 1);

        // Empty draft: tapping Send block does nothing.
        let _ = render(&mut hit_app, 41, 23);
        click(&mut hit_app, send_r.x + 3, send_r.y + 1);
        assert_eq!(hit_app.room().unwrap().messages.len(), before_msgs + 1);

        // Works with Timeline focused too, and tapping the box focuses Composer without sending.
        hit_app.composer.set_text("From timeline");
        hit_app.focus = Pane::Timeline;
        let _ = render(&mut hit_app, 41, 23);
        let box_r = hit_app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        let send_r = hit_app.hits.rect_of(HitId::ComposerSend).unwrap();
        assert!(hit_app.is_composer_send_hit(send_r.x, send_r.y));
        assert!(!hit_app.is_composer_send_hit(box_r.x + 2, box_r.y + 1));
        click(&mut hit_app, box_r.x + 2, box_r.y + 1);
        assert_eq!(hit_app.focus, Pane::Composer);
        assert_eq!(hit_app.composer.text(), "From timeline");

        hit_app.focus = Pane::Timeline;
        let _ = render(&mut hit_app, 41, 23);
        click(&mut hit_app, send_r.x + 3, send_r.y + 1);
        assert!(hit_app.composer.is_empty());
        assert_eq!(hit_app.room().unwrap().messages.len(), before_msgs + 2);

        // Terminal and desktop-browser layouts never draw the Send block.
        let mut desktop = App::demo();
        desktop.set_platform(crate::platform::Platform::Browser);
        desktop.set_key_bar(false);
        let _ = render(&mut desktop, 80, 24);
        assert!(desktop.hits.rect_of(HitId::ComposerSend).is_none());

        let mut terminal = App::demo();
        terminal.set_platform(crate::platform::Platform::Terminal);
        let _ = render(&mut terminal, 41, 23);
        assert!(terminal.hits.rect_of(HitId::ComposerSend).is_none());
    }

    #[test]
    fn phone_round3_clipboard_guard_anchored_menu_and_paste_nits() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind, ShellCommand};
        use crate::modal::{LoginForm, Modal, RecoveryForm};
        use crate::ui::hit::HitId;

        // Task 147 item 1: async ReadClipboard records target (modal + field) and drops
        // late clipboard paste with a toast when focus moved (password -> Tab, recovery -> Esc).
        let mut login = App::demo();
        login.set_platform(crate::platform::Platform::Browser);
        login.set_key_bar(true);
        let mut form = LoginForm::new(None);
        form.focus = 2; // Password
        login.modal = Some(Modal::Login(form));
        login.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[crate::app::OsRequest::ReadClipboard { id: pw_id1 }] =
            login.take_os_requests().as_slice()
        else {
            panic!("expected single ReadClipboard request");
        };
        // Move focus away from Password to Username (BackTab) before readText() resolves.
        login.on_event(key(KeyCode::BackTab));
        assert_eq!(
            login.text_focus().expect("username field").label(),
            "Username"
        );
        login.on_clipboard_paste(pw_id1, "super-secret-password".into());
        assert_eq!(
            login.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Paste cancelled: another field is active")
        );
        assert!(
            login
                .text_focus()
                .expect("username field")
                .text()
                .is_empty(),
            "password must never leak into Username"
        );
        // Also Tab from Password onto a non-text button -> dropped with toast.
        login.on_event(key(KeyCode::Tab));
        assert_eq!(
            login.text_focus().expect("password field").label(),
            "Password"
        );
        login.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[crate::app::OsRequest::ReadClipboard { id: pw_id2 }] =
            login.take_os_requests().as_slice()
        else {
            panic!("expected single ReadClipboard request");
        };
        login.on_event(key(KeyCode::Tab));
        login.on_clipboard_paste(pw_id2, "super-secret-password".into());
        assert_eq!(
            login.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Paste cancelled: another field is active")
        );

        // Recovery key -> Esc clears pending modal pastes -> late answer is wiped and
        // dropped silently, composer stays empty.
        let mut rec = App::demo();
        rec.set_platform(crate::platform::Platform::Browser);
        rec.set_key_bar(true);
        rec.modal = Some(Modal::Recovery(RecoveryForm::default()));
        rec.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[crate::app::OsRequest::ReadClipboard { id: rec_id }] =
            rec.take_os_requests().as_slice()
        else {
            panic!("expected single ReadClipboard request");
        };
        rec.on_event(key(KeyCode::Esc));
        assert!(rec.modal.is_none());
        rec.toast = None;
        rec.on_clipboard_paste(rec_id, "EsTx 1234 ABCD EFGH".into());
        assert!(
            rec.toast.is_none(),
            "closed modal clears pending pastes so late result drops silently"
        );
        assert!(
            rec.composer.is_empty(),
            "recovery key must never leak into the composer draft"
        );

        // Empty clipboard toast + multi-line paste nits (Recovery joins all non-blank
        // lines; one-line fields take the first non-blank line).
        let mut rec_ok = App::demo();
        rec_ok.set_platform(crate::platform::Platform::Browser);
        rec_ok.set_key_bar(true);
        rec_ok.modal = Some(Modal::Recovery(RecoveryForm::default()));
        rec_ok.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[crate::app::OsRequest::ReadClipboard { id: rec_empty_id }] =
            rec_ok.take_os_requests().as_slice()
        else {
            panic!("expected ReadClipboard");
        };
        rec_ok.on_clipboard_paste(rec_empty_id, "   \n  ".into());
        assert_eq!(
            rec_ok.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("The clipboard is empty")
        );
        rec_ok.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[crate::app::OsRequest::ReadClipboard { id: rec_multi_id }] =
            rec_ok.take_os_requests().as_slice()
        else {
            panic!("expected ReadClipboard");
        };
        rec_ok.on_clipboard_paste(rec_multi_id, "\n  EsTx 1234\n  ABCD EFGH \n".into());
        assert_eq!(rec_ok.text_focus().unwrap().text(), "EsTx 1234 ABCD EFGH");

        let mut pal_paste = App::demo();
        pal_paste.perform(Action::OpenPalette);
        pal_paste.on_event(InputEvent::Paste("\n   \n  theme  \nignored".into()));
        assert_eq!(pal_paste.text_focus().unwrap().text(), "theme");

        // Task 147 item 2: 6-line draft + long-press (right-click) near the bottom of the
        // timeline does NOT shrink the composer, so the timeline does not shift underneath
        // the menu's fixed anchor and the menu stays on its message.
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.composer.set_text("l1\nl2\nl3\nl4\nl5\nl6");
        let _ = render(&mut app, 41, 23);
        let box_before = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!(
            box_before.height, 8,
            "6-line draft composer should be 8 rows"
        );
        // Find the bottom-most visible message hit row in the timeline.
        let mut target_cell = None;
        for row in (0..box_before.y).rev() {
            for col in 2..38 {
                if let Some(HitId::Message(idx)) = app.hits.at(col, row) {
                    target_cell = Some((col, row, idx));
                    break;
                }
            }
            if target_cell.is_some() {
                break;
            }
        }
        let (col, row, msg_idx) = target_cell.expect("a visible message above composer");
        // Right-click (long-press) that message to open its anchored context menu.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(app.modal, Some(Modal::Menu(_))));
        let _ = render(&mut app, 41, 23);
        let box_after = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!(
            box_after, box_before,
            "anchored context menu must not shrink or shift the composer"
        );
        // The anchored menu's anchor still sits at `row`, and the message at `(col, row)`
        // (or its row) did not shift under the menu.
        if let Some(Modal::Menu(menu)) = &app.modal {
            assert_eq!(menu.anchor.top, row);
            assert_eq!(menu.anchor.bottom, row);
        }
        // Close menu and verify the exact same message index is still at `(col, row)`.
        app.modal = None;
        let _ = render(&mut app, 41, 23);
        assert_eq!(app.hits.at(col, row), Some(HitId::Message(msg_idx)));

        // Task 147 item 6: at 43 cols (timeline body width 38, matching 390px phone),
        // "restarts," and "now." move with their word instead of starting a line with
        // orphaned punctuation.
        let mut wrap_app = App::demo();
        wrap_app.set_platform(crate::platform::Platform::Browser);
        wrap_app.set_key_bar(true);
        let wrap_view = render(&mut wrap_app, 43, 35);
        for line in wrap_view.lines() {
            let trimmed = line.trim_start_matches(['│', ' ']);
            assert!(
                !trimmed.starts_with(", ") && !trimmed.starts_with(".\""),
                "line starts with orphaned punctuation: {line:?}"
            );
            assert!(
                !trimmed.starts_with(". "),
                "line starts with orphaned period: {line:?}"
            );
        }
        assert!(wrap_view.contains("restarts, which"));
        assert!(wrap_view.contains("now."));
        insta::assert_snapshot!("phone_timeline_wrap_punct_43", wrap_view);
    }

    #[test]
    fn phone_keybar_v2_order_spaced_arrows_hits_and_snapshots() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::keybar::BarKey;
        use crate::modal::{Modal, RecoveryForm};
        use crate::ui::hit::HitId;
        use ratatui::layout::Rect;

        let click = |app: &mut App, col: u16, row: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let make_phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            app
        };

        // Snapshots at 41 and 36 cols: composer active, recovery key active, timeline focused.
        for width in [41u16, 36] {
            let mut comp = make_phone();
            comp.composer.set_text("Hello there");
            let comp_view = render(&mut comp, width, 23);
            insta::assert_snapshot!(format!("phone_keybar_v2_composer_{width}"), comp_view);

            let mut rec = make_phone();
            rec.modal = Some(Modal::Recovery(RecoveryForm::default()));
            let rec_view = render(&mut rec, width, 23);
            insta::assert_snapshot!(format!("phone_keybar_v2_recovery_{width}"), rec_view);

            let mut tl = make_phone();
            tl.focus = Pane::Timeline;
            let tl_view = render(&mut tl, width, 23);
            assert!(
                tl.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_none(),
                "no Paste key when Timeline focused at {width} cols"
            );
            insta::assert_snapshot!(format!("phone_keybar_v2_timeline_{width}"), tl_view);
        }

        // Snapshot at 60 cols one-pane (5x3 arrows + flush-right Paste).
        let mut comp60 = make_phone();
        comp60.sidebar.hidden = true;
        comp60.composer.set_text("Hello there");
        let comp60_view = render(&mut comp60, 60, 23);
        insta::assert_snapshot!("phone_keybar_v2_composer_60", comp60_view);

        // Hit tests at 54, 48, 41, and 36 cols: order ☰ < Esc < Tab < Ctrl < Alt < ↵ < ← < ↑ < ↓ <
        // → < Paste, every tile's area and gap splits (no dead zone, no overlap), 3-row hit
        // height, and Right vs Paste / Esc tap isolation.
        for width in [54u16, 48, 41, 36] {
            let mut app = make_phone();
            app.sidebar.hidden = true;
            app.modal = Some(Modal::Recovery(RecoveryForm::default()));
            let _ = render(&mut app, width, 23);
            let order = [
                BarKey::Palette,
                BarKey::Esc,
                BarKey::Tab,
                BarKey::Ctrl,
                BarKey::Alt,
                BarKey::Enter,
                BarKey::Left,
                BarKey::Up,
                BarKey::Down,
                BarKey::Right,
                BarKey::Paste,
            ];
            let rects: Vec<(BarKey, Rect)> = order
                .iter()
                .map(|&k| (k, app.hits.rect_of(HitId::KeyBar(k)).expect("bar key hit")))
                .collect();
            for (k, r) in &rects {
                assert_eq!(r.height, 3, "{k:?} must have 3-row hit rect at {width}");
            }
            for pair in rects.windows(2) {
                assert!(
                    pair[0].1.right() <= pair[1].1.x,
                    "order/non-overlap failed at {width}: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
            // No dead zone across the tiles (Enter -> Left -> Up -> Down -> Right).
            for pair in rects[5..=9].windows(2) {
                assert_eq!(
                    pair[0].1.right(),
                    pair[1].1.x,
                    "tile gap must split with no dead zone at {width}: {:?} vs {:?}",
                    pair[0],
                    pair[1]
                );
            }
            // Clicking the Paste hit area (including its bottom row & left edge) requests
            // clipboard read and NEVER closes the Recovery dialog!
            let esc_r = rects[1].1;
            let right_r = rects[9].1;
            let paste_r = rects[10].1;
            // 48 columns leave 4 free cells between → and Pst (wider gaps are not split).
            if width != 48 {
                assert_eq!(right_r.right(), paste_r.x);
            }
            click(&mut app, paste_r.x, paste_r.bottom() - 1);
            assert!(
                matches!(app.modal, Some(Modal::Recovery(_))),
                "tapping Paste must not close Recovery at {width}"
            );
            assert!(matches!(
                app.take_os_requests().as_slice(),
                [crate::app::OsRequest::ReadClipboard { .. }]
            ));
            // Clicking Esc closes the Recovery dialog.
            click(&mut app, esc_r.x, esc_r.y + 1);
            assert!(
                app.modal.is_none(),
                "tapping Esc must close Recovery at {width}"
            );

            // Every arrow cell moves the cursor cleanly when editing composer text.
            app.composer.set_text("line1\nline2");
            let _ = render(&mut app, width, 23);
            let left_r = app.hits.rect_of(HitId::KeyBar(BarKey::Left)).unwrap();
            let right_r = app.hits.rect_of(HitId::KeyBar(BarKey::Right)).unwrap();
            let up_r = app.hits.rect_of(HitId::KeyBar(BarKey::Up)).unwrap();
            let down_r = app.hits.rect_of(HitId::KeyBar(BarKey::Down)).unwrap();
            let c0 = app.composer.cursor();
            click(&mut app, left_r.x, left_r.y);
            assert_eq!(app.composer.cursor(), c0 - 1, "Left at {width}");
            click(&mut app, right_r.right() - 1, right_r.y + 2);
            assert_eq!(app.composer.cursor(), c0, "Right at {width}");
            click(&mut app, up_r.x, up_r.y + 1);
            assert!(app.composer.cursor() < 6, "Up moved to line 1 at {width}");
            click(&mut app, down_r.right() - 1, down_r.y);
            assert!(
                app.composer.cursor() >= 6,
                "Down moved to line 2 at {width}"
            );
        }
    }

    #[test]
    fn phone_round4_dimmed_paste_placeholders_paste_queue_and_dynamic_popups() {
        use std::sync::Arc;

        use crate::files::{Picked, Source};
        use crate::input::{MouseButton, MouseEvent, MouseEventKind, ShellCommand};
        use crate::keybar::BarKey;
        use crate::manage::{NewPopup, Stage};
        use crate::modal::{LoginForm, Modal, RecoveryForm, ReportForm, Setting};
        use crate::ui::hit::HitId;

        let click = |app: &mut App, col: u16, row: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let make_phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            app
        };

        // Item 3: dimmed Paste on Timeline focus is drawn at the exact same x as enabled
        // Paste, leaves the keys from ☰ to → unshifted, and tapping it is completely inert
        // (HitId::Overlay, no clipboard read, no toast).
        let mut comp = make_phone();
        let _ = render(&mut comp, 41, 23);
        let paste_rect_enabled = comp.hits.rect_of(HitId::KeyBar(BarKey::Paste)).unwrap();
        let esc_rect_enabled = comp.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();

        let mut tl = make_phone();
        tl.focus = Pane::Timeline;
        let tl_view = render(&mut tl, 41, 23);
        assert!(
            tl_view.contains("→  Pst"),
            "dimmed Pst must be drawn:\n{tl_view}"
        );
        assert_eq!(
            tl.hits.rect_of(HitId::KeyBar(BarKey::Esc)),
            Some(esc_rect_enabled),
            "Esc hit rect must stay identical when Paste dims"
        );
        assert!(tl.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_none());
        assert_eq!(
            tl.hits.at(paste_rect_enabled.x, paste_rect_enabled.y),
            Some(HitId::Overlay)
        );
        click(&mut tl, paste_rect_enabled.x, paste_rect_enabled.y);
        assert!(tl.take_os_requests().is_empty());
        assert!(tl.toast.is_none());

        // Item 5 & Item 9: empty "" clipboard paste consumes pending target and toasts
        // "The clipboard is empty"; double-tapping Paste on the same field allows both
        // reads to paste cleanly; tapping Paste on Password -> switching to Username ->
        // tapping Paste on Username cancels the first read and pastes the second.
        let mut p_app = make_phone();
        p_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        p_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[crate::app::OsRequest::ReadClipboard { id: empty_id }] =
            p_app.take_os_requests().as_slice()
        else {
            panic!("expected ReadClipboard");
        };
        p_app.on_clipboard_paste(empty_id, String::new());
        assert_eq!(
            p_app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("The clipboard is empty")
        );
        // Tap Paste twice on Recovery before either promise resolves.
        p_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        p_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[
            crate::app::OsRequest::ReadClipboard { id: dbl_1 },
            crate::app::OsRequest::ReadClipboard { id: dbl_2 },
        ] = p_app.take_os_requests().as_slice()
        else {
            panic!("expected two ReadClipboard requests");
        };
        assert_ne!(dbl_1, dbl_2);
        p_app.toast = None;
        p_app.on_clipboard_paste(dbl_1, "EsTx 1111 ".into());
        assert!(p_app.toast.is_none());
        // (Each as it came: the space at the end of the first is still there.)
        p_app.on_clipboard_paste(dbl_2, "2222".into());
        assert!(p_app.toast.is_none());
        assert_eq!(p_app.text_focus().unwrap().text(), "EsTx 1111 2222");

        // Tap on Password -> move to Username -> tap on Username: read 1 cancels, read 2 pastes.
        let mut login = make_phone();
        let mut form = LoginForm::new(None);
        form.focus = 2; // Password
        login.modal = Some(Modal::Login(form));
        login.on_event(InputEvent::Shell(ShellCommand::Paste));
        login.on_event(key(KeyCode::BackTab)); // Username
        login.on_event(InputEvent::Shell(ShellCommand::Paste));
        let &[
            crate::app::OsRequest::ReadClipboard { id: lg_1 },
            crate::app::OsRequest::ReadClipboard { id: lg_2 },
        ] = login.take_os_requests().as_slice()
        else {
            panic!("expected two ReadClipboard requests");
        };
        login.on_clipboard_paste(lg_1, "pw-secret".into());
        assert_eq!(
            login.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Paste cancelled: another field is active")
        );
        assert!(login.text_focus().unwrap().text().is_empty());
        login.toast = None;
        login.on_clipboard_paste(lg_2, "alice".into());
        assert!(login.toast.is_none());
        assert_eq!(login.text_focus().unwrap().text(), "alice");

        // Item 6: phone placeholders at 36 & 41 cols (unfocused "Tap to write", with files
        // "Add a caption", in thread "Reply in thread…") plus terminal truncation with `…`.
        for width in [36u16, 41] {
            let mut unfocused = make_phone();
            unfocused.focus = Pane::Timeline;
            let v_unf = render(&mut unfocused, width, 23);
            assert!(v_unf.contains("Tap to write"), "{width}:\n{v_unf}");
            assert!(!v_unf.contains("Alt-3"), "{width}:\n{v_unf}");
            insta::assert_snapshot!(format!("phone_placeholder_unfocused_{width}"), v_unf);

            let mut with_file = make_phone();
            with_file.on_files(vec![Picked::Read(Source::Bytes {
                name: "photo.png".into(),
                mime: "image/png".into(),
                data: Arc::from(&b"png"[..]),
                video: None,
                small: None,
            })]);
            let v_file = render(&mut with_file, width, 23);
            assert!(v_file.contains("Add a caption"), "{width}:\n{v_file}");
            assert!(!v_file.contains("press Enter"), "{width}:\n{v_file}");
            insta::assert_snapshot!(format!("phone_placeholder_files_{width}"), v_file);

            let mut in_thread = make_phone();
            let _ = render(&mut in_thread, width, 23);
            in_thread.perform(Action::SelectOlder);
            in_thread.perform(Action::OpenThread);
            assert!(in_thread.thread_open(), "demo message should open a thread");
            in_thread.perform(Action::Focus(Pane::Composer));
            let v_thr = render(&mut in_thread, width, 23);
            assert!(v_thr.contains("Reply in thread…"), "{width}:\n{v_thr}");
            insta::assert_snapshot!(format!("phone_placeholder_thread_{width}"), v_thr);
        }
        // Terminal narrow unfocused composer truncates placeholder with `…` (never mid-word bare cut).
        let mut narrow_term = App::demo();
        narrow_term.focus = Pane::Timeline;
        let term_v = render(&mut narrow_term, 30, 15);
        assert!(
            term_v.contains("Click here or press…") || term_v.contains('…'),
            "narrow terminal placeholder must truncate with ellipsis:\n{term_v}"
        );

        // Item 10: Unlock encrypted history wraps its full explanation at 36 & 41 cols
        // and lets the explanation give way first on short screens; the same holds for
        // Report, Join/Invite/Direct, Settings hint, and Login.
        for width in [36u16, 41] {
            let mut rec = make_phone();
            rec.modal = Some(Modal::Recovery(RecoveryForm::default()));
            let rec_v = render(&mut rec, width, 23);
            assert!(
                rec_v.contains("your encrypted messages."),
                "full recovery explanation must be visible at {width} cols:\n{rec_v}"
            );
            assert!(rec_v.contains("Recovery key"));
            assert!(rec_v.contains("Unlock") && rec_v.contains("Later"));
            insta::assert_snapshot!(format!("phone_unlock_dialog_{width}"), rec_v);
        }

        // Short screen: explanation gives way first while Recovery key field & buttons remain.
        let mut short_rec = make_phone();
        let rform = RecoveryForm {
            error: Some("Wrong recovery key".into()),
            ..RecoveryForm::default()
        };
        short_rec.modal = Some(Modal::Recovery(rform));
        let short_rec_v = render(&mut short_rec, 36, 12);
        assert!(short_rec_v.contains("Recovery key"), "{short_rec_v}");
        assert!(short_rec_v.contains("Unlock"), "{short_rec_v}");
        assert!(short_rec_v.contains("Wrong recovery key"), "{short_rec_v}");

        // Report message with long sender name wraps fully on 36 cols and preserves controls on short screen.
        let mut rep = make_phone();
        rep.modal = Some(Modal::Report(ReportForm::new(
            "!r:example.org".into(),
            "$e".into(),
            Some("@a_very_long_matrix_username:example.org".into()),
            "@a_very_long_matrix_username:example.org".into(),
            false,
        )));
        let rep_v = render(&mut rep, 36, 23);
        assert!(
            rep_v.contains("administrators."),
            "full report prompt must wrap at 36 cols:\n{rep_v}"
        );
        assert!(rep_v.contains("Reason") && rep_v.contains("Send report"));
        let rep_short = render(&mut rep, 36, 12);
        assert!(
            rep_short.contains("Reason") && rep_short.contains("Send report"),
            "{rep_short}"
        );

        // Join / Direct chat (one_field) wraps full hint at 36 cols and keeps input + button on short screen.
        let mut direct = make_phone();
        direct.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Direct))));
        let direct_v = render(&mut direct, 36, 23);
        assert!(
            direct_v.contains("existing chat is opened."),
            "full Direct hint must wrap at 36 cols:\n{direct_v}"
        );
        assert!(direct_v.contains("User ID") && direct_v.contains("Start chat"));
        let direct_short = render(&mut direct, 36, 12);
        assert!(
            direct_short.contains("User ID") && direct_short.contains("Start chat"),
            "{direct_short}"
        );

        // Settings hint at 36 cols wraps to > 2 lines without clipping the end of the hint.
        let mut settings = make_phone();
        settings.notification_permission = crate::notify::NotificationPermission::Unavailable;
        settings.perform(Action::OpenSettings);
        if let Some(Modal::Settings(menu)) = &mut settings.modal {
            menu.selected = Setting::ALL
                .iter()
                .position(|&s| s == Setting::Notifications)
                .unwrap();
        }
        let settings_v = render(&mut settings, 36, 23);
        assert!(
            settings_v.contains("add the app to the Home") && settings_v.contains("Screen)."),
            "full wrapped settings hint must be visible at 36 cols:\n{settings_v}"
        );

        // Login with LOGOUT_OFFER grows to show the full warning on 36x25.
        let mut login_warn = make_phone();
        let target = crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEVICE".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        };
        login_warn.modal = Some(Modal::Login(LoginForm::reauth(target, String::new())));
        login_warn.set_window_asks(Some(About::LogoutAtLogin));
        let login_v = render(&mut login_warn, 36, 25);
        assert!(
            login_v.contains("listed on your account."),
            "full logout offer must wrap at 36 cols:\n{login_v}"
        );
    }

    #[test]
    fn phone_round5_paste_request_ids_short_login_and_popup_nits() {
        use crate::input::ShellCommand;
        use crate::manage::{NewPopup, Stage};
        use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget, UserMatch};
        use crate::modal::{LoginForm, Modal, RecoveryForm, ReportForm};
        use crate::ui::HitId;

        let make_phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            app.set_coarse_pointer(true);
            app
        };

        let paste_id = |app: &mut App| -> u64 {
            let reqs = app.take_os_requests();
            assert_eq!(reqs.len(), 1, "expected 1 ReadClipboard, got {reqs:?}");
            match reqs[0] {
                crate::app::OsRequest::ReadClipboard { id } => id,
                ref other => panic!("expected ReadClipboard, got {other:?}"),
            }
        };

        // Item 1a: Out-of-order completion (read 2 resolves before read 1).
        let mut ooo = make_phone();
        let mut form = LoginForm::new(None);
        form.focus = 2; // Password
        ooo.modal = Some(Modal::Login(form));
        ooo.on_event(InputEvent::Shell(ShellCommand::Paste));
        let id1 = paste_id(&mut ooo);
        ooo.on_event(key(KeyCode::BackTab)); // Username
        assert_eq!(ooo.text_focus().unwrap().label(), "Username");
        ooo.on_event(InputEvent::Shell(ShellCommand::Paste));
        let id2 = paste_id(&mut ooo);
        assert_ne!(id1, id2);
        // Read 2 resolves first -> pastes into Username cleanly.
        ooo.on_clipboard_paste(id2, "alice".into());
        assert!(ooo.toast.is_none());
        assert_eq!(ooo.text_focus().unwrap().text(), "alice");
        // Read 1 (Password) resolves second -> cancelled with toast, does NOT append to Username.
        ooo.on_clipboard_paste(id1, "pw-secret".into());
        assert_eq!(
            ooo.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Paste cancelled: another field is active")
        );
        assert_eq!(ooo.text_focus().unwrap().text(), "alice");

        // Item 1b: A never-resolving read (Username) followed by two more (Password -> Tab
        // back to Username -> Username): the password read must NOT match the stale Username
        // entry and leak into Username!
        let mut hung = make_phone();
        let mut form = LoginForm::new(None);
        form.focus = 1; // Username
        hung.modal = Some(Modal::Login(form));
        hung.on_event(InputEvent::Shell(ShellCommand::Paste));
        let _hung_user_id = paste_id(&mut hung); // never resolves
        hung.on_event(key(KeyCode::Tab)); // Password
        assert_eq!(hung.text_focus().unwrap().label(), "Password");
        hung.on_event(InputEvent::Shell(ShellCommand::Paste));
        let pw_id = paste_id(&mut hung);
        hung.on_event(key(KeyCode::BackTab)); // back to Username
        assert_eq!(hung.text_focus().unwrap().label(), "Username");
        hung.on_event(InputEvent::Shell(ShellCommand::Paste));
        let user_id2 = paste_id(&mut hung);
        // Password read resolves while Username is focused -> cancelled, never leaks!
        hung.on_clipboard_paste(pw_id, "s3cret-pw".into());
        assert_eq!(
            hung.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Paste cancelled: another field is active")
        );
        assert!(
            hung.text_focus().unwrap().text().is_empty(),
            "password must never paste into Username after a hung read"
        );
        // Read 3 (Username) resolves -> pastes into Username.
        hung.toast = None;
        hung.on_clipboard_paste(user_id2, "bob".into());
        assert!(hung.toast.is_none());
        assert_eq!(hung.text_focus().unwrap().text(), "bob");

        // Item 1c: Bounded at 4 pending (oldest evicted silently).
        let mut evict = make_phone();
        evict.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let mut ids = Vec::new();
        for _ in 0..5 {
            evict.on_event(InputEvent::Shell(ShellCommand::Paste));
            ids.push(paste_id(&mut evict));
        }
        // Oldest (ids[0]) was evicted -> wiped and dropped silently with NO toast.
        evict.on_clipboard_paste(ids[0], "evicted-secret".into());
        assert!(evict.toast.is_none());
        assert!(evict.text_focus().unwrap().text().is_empty());
        // Newest (ids[4]) is still pending -> pastes cleanly.
        evict.on_clipboard_paste(ids[4], "EsTx 9999".into());
        assert!(evict.toast.is_none());
        assert_eq!(evict.text_focus().unwrap().text(), "EsTx 9999");

        // Item 1d: Failure carries request id (removes only that id; unknown id is silent).
        let mut fail_app = make_phone();
        fail_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        fail_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let f_id1 = paste_id(&mut fail_app);
        fail_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let f_id2 = paste_id(&mut fail_app);
        fail_app.on_paste_failed(f_id1);
        assert_eq!(
            fail_app.toast.as_ref().map(|(t, _)| t.as_str()),
            Some("Could not read clipboard")
        );
        fail_app.toast = None;
        // Second failure for already-removed id is ignored silently.
        fail_app.on_paste_failed(f_id1);
        assert!(fail_app.toast.is_none());
        // Pending f_id2 still resolves and pastes cleanly.
        fail_app.on_clipboard_paste(f_id2, "EsTx 4242".into());
        assert!(fail_app.toast.is_none());
        assert_eq!(fail_app.text_focus().unwrap().text(), "EsTx 4242");

        // Item 1e: Closing the asking modal (even if reopened) and logging out clear all
        // pending pastes so late results drop silently.
        let mut close_app = make_phone();
        close_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        close_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let stale_rec_id = paste_id(&mut close_app);
        close_app.on_event(key(KeyCode::Esc));
        assert!(close_app.modal.is_none());
        close_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        close_app.toast = None;
        close_app.on_clipboard_paste(stale_rec_id, "stale-key".into());
        assert!(close_app.toast.is_none());
        assert!(close_app.text_focus().unwrap().text().is_empty());

        let mut logout_app = make_phone();
        logout_app.focus = Pane::Composer;
        logout_app.on_event(InputEvent::Shell(ShellCommand::Paste));
        let pre_logout_id = paste_id(&mut logout_app);
        logout_app.on_matrix(MatrixEvent::LoggedOut);
        logout_app.toast = None;
        logout_app.on_clipboard_paste(pre_logout_id, "post-logout-text".into());
        assert!(logout_app.toast.is_none());
        assert!(logout_app.composer.is_empty());

        // Item 2: Short-screen Login snapshots at 41x12 and 36x12 (no chat / sidebar focus,
        // 3-row keybar + 1-row top margin -> inner height 4: focused Password, error, Log in,
        // and Username) and at 41x15 / 36x15 (inner height 7: all three fields visible).
        for width in [41u16, 36] {
            let mut app = make_phone();
            app.rooms.clear();
            app.focus = Pane::Sidebar;
            let mut form = LoginForm::new(None);
            form.focus = 2; // Password
            form.error = Some("Wrong username or password".into());
            app.modal = Some(Modal::Login(form));
            let view = render(&mut app, width, 12);
            assert!(
                view.contains("Username") && view.contains("Password"),
                "Username and Password must be visible at {width}x12:\n{view}"
            );
            assert!(
                app.hits.rect_of(HitId::Do(Action::LoginSubmit)).is_some(),
                "primary Log in button hit must be registered at {width}x12:\n{view}"
            );
            assert!(
                view.lines()
                    .any(|line| line.contains("Wrong username or password")),
                "error row must be visible at {width}x12:\n{view}"
            );
            insta::assert_snapshot!(format!("phone_login_error_{width}x12"), view);

            let view15 = render(&mut app, width, 15);
            assert!(
                view15.contains("Homeserver")
                    && view15.contains("Username")
                    && view15.contains("Password"),
                "all fields must be visible at {width}x15 (inner height 7):\n{view15}"
            );
        }

        // Item 2: Login at inner height 4 (41x12 & 36x12 with chat + message box visible
        // behind Login) keeps focused Password field, error row, and primary Log in button
        // (verified via HitId, not the title substring) visible.
        for width in [41u16, 36] {
            let mut app = make_phone();
            let mut form = LoginForm::new(None);
            form.focus = 2; // Password
            form.error = Some("Wrong username or password".into());
            app.modal = Some(Modal::Login(form));
            let view = render(&mut app, width, 12);
            assert!(
                view.contains("Password"),
                "Password must stay visible at inner height 4 ({width}x12):\n{view}"
            );
            assert!(
                app.hits.rect_of(HitId::Do(Action::LoginSubmit)).is_some(),
                "primary Log in button hit must be registered at inner height 4 ({width}x12):\n{view}"
            );
            assert!(
                view.lines()
                    .any(|line| line.contains("Wrong username or password")),
                "error row must stay visible at inner height 4 ({width}x12):\n{view}"
            );
            insta::assert_snapshot!(format!("phone_login_error_short_{width}x12"), view);
        }
        // Also verify Reauth Password at inner height 4 keeps Password, error row, and
        // Log in submit button.
        let mut reauth_app = make_phone();
        let mut rform = LoginForm::reauth(
            ReauthTarget {
                homeserver: "https://matrix.example.org".into(),
                user_id: "@alice:example.org".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            String::new(),
        );
        rform.focus = 2;
        rform.error = Some("Invalid password".into());
        reauth_app.modal = Some(Modal::Login(rform));
        let reauth_v = render(&mut reauth_app, 41, 12);
        assert!(reauth_v.contains("Password"), "{reauth_v}");
        assert!(
            reauth_app
                .hits
                .rect_of(HitId::Do(Action::LoginSubmit))
                .is_some(),
            "{reauth_v}"
        );
        assert!(
            reauth_v
                .lines()
                .any(|line| line.contains("Invalid password")),
            "{reauth_v}"
        );

        // Round 6 Item 2: While busy on a short terminal (browser login), login_short skips
        // the inert primary button so the browser login URL is not cut even at inner height 3
        // (and no inert button row appears at 100x8 either).
        for height in [8u16, 6] {
            let mut busy_app = App::demo();
            let mut bform = LoginForm::new(None);
            bform.busy = Some("Waiting for browser login…".into());
            bform.browser_url = Some("https://sso.example.org/oidc/auth?req=42".into());
            busy_app.modal = Some(Modal::Login(bform));
            let busy_v = render(&mut busy_app, 100, height);
            assert!(
                busy_v.contains("https://sso.example.org/oidc/auth?req=42"),
                "browser login URL must not be cut at 100x{height} while busy:\n{busy_v}"
            );
            assert!(
                !busy_v.lines().skip(1).any(|line| line.contains(" Log in ")),
                "inert primary button must be skipped at 100x{height} while busy:\n{busy_v}"
            );
            assert!(
                busy_app
                    .hits
                    .rect_of(HitId::Do(Action::LoginSubmit))
                    .is_none(),
                "{busy_v}"
            );
        }

        // Item 3 + Round 6 Item 1: Report short branch at 100x6 (inner height 3) with
        // "Also ignore" toggle (`already_ignored = false`, so `can_ignore = true`) + error
        // drops the toggle row when unfocused and off, but shows the toggle (letting the
        // error give way) when the toggle has focus or `also_ignore` is on so the user can
        // never focus/flip/submit an unseen toggle.
        let mut rep = App::demo();
        let mut rform = ReportForm::new(
            "!r:example.org".into(),
            "$e".into(),
            Some("@bob:example.org".into()),
            "Bob".into(),
            false,
        );
        assert!(rform.can_ignore);
        rform.error = Some("Server refused report".into());
        rep.modal = Some(Modal::Report(rform));
        let rep_v = render(&mut rep, 100, 6);
        assert!(rep_v.contains("Reason"), "{rep_v}");
        assert!(rep_v.contains("Send report"), "{rep_v}");
        assert!(
            rep_v.contains("Server refused report"),
            "error must not be cut at inner height 3 when toggle is unfocused/off:\n{rep_v}"
        );
        assert!(
            !rep_v.contains("Also ignore"),
            "unfocused off toggle must give way before the error at inner height 3:\n{rep_v}"
        );

        // Tab to the toggle: toggle must appear (error gives way).
        rep.on_event(key(KeyCode::Tab));
        let rep_focused_v = render(&mut rep, 100, 6);
        assert!(rep_focused_v.contains("Reason"), "{rep_focused_v}");
        assert!(
            rep_focused_v.contains("[ ] Also ignore this user"),
            "focused toggle must be shown at inner height 3:\n{rep_focused_v}"
        );
        assert!(rep_focused_v.contains("Send report"), "{rep_focused_v}");
        assert!(
            rep.hits.rect_of(HitId::ReportIgnoreToggle).is_some(),
            "{rep_focused_v}"
        );
        assert!(
            !rep_focused_v.contains("Server refused report"),
            "error gives way when toggle is shown at inner height 3:\n{rep_focused_v}"
        );

        // Space turns `also_ignore` on, Tab moves focus to Send report: toggle must STAY
        // shown while `also_ignore` is on (error gives way).
        rep.on_event(key(KeyCode::Char(' ')));
        rep.on_event(key(KeyCode::Tab));
        let rep_checked_v = render(&mut rep, 100, 6);
        assert!(rep_checked_v.contains("Reason"), "{rep_checked_v}");
        assert!(
            rep_checked_v.contains("[x] Also ignore this user"),
            "checked toggle must stay visible even after focus leaves it:\n{rep_checked_v}"
        );
        assert!(rep_checked_v.contains("Send report"), "{rep_checked_v}");
        assert!(
            !rep_checked_v.contains("Server refused report"),
            "error gives way while checked toggle is shown at inner height 3:\n{rep_checked_v}"
        );

        // Item 4 + Round 6 Item 3: roominfo one_field short branch at inner height 4 with
        // >= 2 search results caps result rows so Start chat / Invite button and any error
        // stay visible, and scrolls the shown rows so the selected entry stays visible.
        for (stage, btn) in [(Stage::Direct, "Start chat"), (Stage::Invite, "Invite")] {
            let mut app = make_phone();
            let mut np = NewPopup::new(stage);
            np.user = crate::lineedit::LineEdit::from("bob");
            np.user_results = (0..4)
                .map(|i| UserMatch {
                    user_id: format!("@bob{i}:example.org"),
                    display_name: Some(format!("Bob {i}")),
                    avatar: None,
                })
                .collect();
            np.error = Some("User not found".into());
            app.modal = Some(Modal::New(Box::new(np)));
            let v = render(&mut app, 41, 12);
            assert!(v.contains("User ID"), "{stage:?}:\n{v}");
            assert!(
                v.contains(btn),
                "{btn} must stay visible at inner height 4 with 4 search hits:\n{v}"
            );
            assert!(
                v.contains("User not found"),
                "error must stay visible at inner height 4 with 4 search hits:\n{v}"
            );

            // Select the last entry (index 3) while capped to 1 visible row: Bob 3 must
            // scroll into view with its real HitId::UserSearchRow(3), hiding Bob 0.
            if let Some(Modal::New(np)) = &mut app.modal {
                np.user_selected = Some(3);
            }
            let scrolled_v = render(&mut app, 41, 12);
            assert!(
                scrolled_v.contains("@bob3:example.org"),
                "selected hidden row must scroll into view ({stage:?}):\n{scrolled_v}"
            );
            assert!(
                !scrolled_v.contains("@bob0:example.org"),
                "scrolled capped list must not stay pinned at row 0 ({stage:?}):\n{scrolled_v}"
            );
            assert!(
                app.hits.rect_of(HitId::UserSearchRow(3)).is_some(),
                "hit target must match scrolled result index 3 ({stage:?}):\n{scrolled_v}"
            );
            assert!(
                scrolled_v.contains(btn) && scrolled_v.contains("User not found"),
                "button and error must remain visible while scrolled ({stage:?}):\n{scrolled_v}"
            );
        }
    }

    /// The line that says that the server has more people is in the window on a normal
    /// screen and on a phone, below all the people that are shown, and takes nothing from a
    /// low one: the button, the switch and the keys stay, and so do two of the people.
    #[test]
    fn the_line_about_more_people_pushes_nothing_out_of_the_window() {
        use crate::manage::{NewPopup, Stage};
        use crate::matrix::{PastMessages, UserMatch};
        use crate::modal::Modal;

        const HINT: &str = "More people match: type more";
        let shown = |stage, past, found: usize, more, width, height| {
            let mut popup = NewPopup::new(stage);
            if stage == Stage::Invite {
                popup.room = Some(("!rats:example.org".into(), "Rats".into()));
            }
            popup.user = crate::lineedit::LineEdit::from("bob");
            popup.past = past;
            popup.user_results = (0..found)
                .map(|n| UserMatch {
                    user_id: format!("@bob{n}:example.org"),
                    display_name: None,
                    avatar: None,
                })
                .collect();
            popup.user_more = more;
            let mut app = App::demo();
            if width < 80 {
                app.set_platform(crate::platform::Platform::Browser);
                app.set_coarse_pointer(true);
                app.set_key_bar(true);
            }
            app.modal = Some(Modal::New(Box::new(popup)));
            let view = render(&mut app, width, height);
            (app, view)
        };
        let people = |view: &str| view.matches("@bob").count();
        for (stage, past) in [
            (Stage::Direct, None),
            (Stage::Invite, None),
            (Stage::Invite, Some(PastMessages::Shareable)),
            (Stage::Invite, Some(PastMessages::FromInvite)),
        ] {
            for (width, height) in [(80, 24), (41, 30), (36, 30)] {
                let (_, view) = shown(stage, past, 10, true, width, height);
                let at = format!("{stage:?}, {past:?}, {width}x{height}:\n{view}");
                assert!(view.contains(HINT), "{at}");
                assert_eq!(people(&view), 5, "{at}");
                let last = view.find("@bob4").unwrap();
                assert!(view.find(HINT).unwrap() > last, "{at}");
            }
            for width in [36, 41, 80, 100] {
                for height in 3..=30 {
                    for found in [0, 1, 2, 10] {
                        let (_, before) = shown(stage, past, found, false, width, height);
                        let (mut app, view) = shown(stage, past, found, true, width, height);
                        let at = format!(
                            "{stage:?}, {past:?}, {found} found, {width}x{height}:\n{view}"
                        );
                        for word in [
                            " Start chat ",
                            " Invite ",
                            "Share past messages",
                            "User ID",
                            "Esc close",
                        ] {
                            assert_eq!(view.contains(word), before.contains(word), "{word}: {at}");
                        }
                        // Said whole or not at all.
                        assert_eq!(view.contains(HINT), view.contains("More people"), "{at}");
                        let page = people(&view);
                        assert!(page >= people(&before).min(2), "{at}");

                        // Marks beside the people say where there are more of them, and change
                        // nothing else.
                        let marks = |view: &str| (view.contains('▲'), view.contains('▼'));
                        assert_eq!(marks(&view), (false, 0 < page && page < found), "{at}");
                        if page == 0 || page == found {
                            continue;
                        }
                        for (lines, up, down) in
                            [(1, true, page + 1 < found), (found as i16, true, false)]
                        {
                            app.on_event(crate::input::InputEvent::Scroll {
                                column: 0,
                                row: 0,
                                lines,
                            });
                            let gone = render(&mut app, width, height);
                            let at = format!("{at}\n{lines} on:\n{gone}");
                            assert_eq!(marks(&gone), (up, down), "{at}");
                            assert_eq!(people(&gone), page, "{at}");
                            assert_eq!(gone.contains(HINT), view.contains(HINT), "{at}");
                            let last = format!("@bob{}", found - 1);
                            assert_eq!(gone.contains(&last), !down, "{at}");
                            assert!(!gone.contains("@bob0"), "{at}");
                        }
                    }
                }
            }
        }
    }

    /// While a chat is made, its window has the field for the first message, with the caret,
    /// and says what Enter does there, on every screen a window has room on; what else there
    /// is to say gives way.
    #[test]
    fn the_first_message_can_be_written_on_every_screen_while_the_chat_is_made() {
        use crate::manage::{NewPopup, Stage};
        use crate::modal::Modal;
        use crate::ui::hit::{HitId, InputTarget};

        let starting = |text: &str| {
            let mut popup = NewPopup::new(Stage::Direct);
            popup.user.set("@bob:example.org");
            popup.message.set(text);
            popup.busy = Some("Starting the chat…");
            let mut app = App::demo();
            app.modal = Some(Modal::New(Box::new(popup)));
            app
        };
        for (w, h) in [
            (80, 24),
            (100, 30),
            (41, 23),
            (41, 12),
            (41, 8),
            (36, 11),
            (100, 8),
        ] {
            for bar in [false, true] {
                let mut app = starting("Hello Bob,\nare you there?");
                if bar {
                    app.set_platform(crate::platform::Platform::Browser);
                    app.set_key_bar(true);
                }
                let view = render(&mut app, w, h);
                assert!(view.contains("Message"), "{w}x{h} {bar}:\n{view}");
                assert!(view.contains("there?"), "{w}x{h} {bar}:\n{view}");
                assert!(view.contains("Enter new line"), "{w}x{h} {bar}:\n{view}");
                let target = InputTarget::NewField(NewPopup::MESSAGE);
                assert!(app.hits.rect_of(HitId::Input(target)).is_some());
                if h >= 12 {
                    assert!(
                        view.contains("Starting the chat…"),
                        "{w}x{h} {bar}:\n{view}"
                    );
                }
                if h >= 23 {
                    let words: String = view.split_whitespace().collect();
                    for said in ["@bob:example.org", "Nothing", "sent"] {
                        assert!(words.contains(said), "{w}x{h} {bar} {said}:\n{view}");
                    }
                    assert!(view.contains("Bob,↵are"), "{w}x{h} {bar}:\n{view}");
                }
            }
        }
        insta::assert_snapshot!("new_chat_starting", render(&mut starting("Hello"), 80, 24));
        let mut phone = starting("Hello Bob,\nare you there? I am at the station already.");
        phone.set_platform(crate::platform::Platform::Browser);
        phone.set_key_bar(true);
        insta::assert_snapshot!("new_chat_starting_phone", render(&mut phone, 41, 23));
        // It was not made: the address, the error, and what was written.
        if let Some(Modal::New(popup)) = &mut phone.modal {
            popup.busy = None;
            popup.error = Some("Could not start the chat: the server took too long".into());
        }
        insta::assert_snapshot!("new_chat_not_started_phone", render(&mut phone, 41, 23));
        // Esc was pressed: the last line asks whether that goes.
        phone.set_window_asks(Some(About::Message));
        insta::assert_snapshot!("new_chat_asks_again_phone", render(&mut phone, 41, 23));
        let mut asks = starting("Hello");
        asks.set_window_asks(Some(About::Message));
        insta::assert_snapshot!("new_chat_asks_again", render(&mut asks, 80, 24));
    }

    /// What there is to say about a person before past messages are shared with them, and
    /// the line above the join requests: whole at 80x24 and on a phone's width.
    #[test]
    fn what_to_know_before_the_past_is_shared_fits_every_screen() {
        use crate::manage::{ACCEPTED_READ_PAST, InfoPopup, InfoRow, NewPopup, Stage};
        use crate::matrix::{Doubt, IdentityKey, PastMessages, RoomDetails, RoomKnockRequest};
        use crate::modal::Modal;

        // Words, however the lines are broken; and those of the popup alone, which starts
        // at its title, without what is drawn beside it.
        let words = |text: &str| -> String { text.split_whitespace().collect() };
        let inside = |view: &str, title: &str| -> String {
            let title: Vec<char> = format!("╭ {title}").chars().collect();
            let rows: Vec<Vec<char>> = view.lines().map(|row| row.chars().collect()).collect();
            let (top, left) = rows
                .iter()
                .enumerate()
                .find_map(|(y, row)| {
                    let x = row.windows(title.len()).position(|part| part == title)?;
                    Some((y, x))
                })
                .unwrap_or_else(|| panic!("no popup:\n{view}"));
            let width = rows[top][left..].iter().position(|c| *c == '╮').unwrap();
            let rows = rows[top + 1..]
                .iter()
                .take_while(|row| row.get(left) == Some(&'│'));
            let text = |row: &Vec<char>| row.iter().skip(left + 1).take(width - 1).collect();
            words(&rows.map(text).collect::<Vec<String>>().join(" "))
        };
        let phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app
        };
        let doubts = [
            Doubt::Changed(IdentityKey::for_test("another key")),
            Doubt::NoLongerVerified,
            Doubt::Unchecked,
        ];
        for (width, height) in [(80, 24), (41, 23), (41, 30), (36, 30)] {
            for doubt in &doubts {
                let mut popup = NewPopup::new(Stage::Invite);
                popup.room = Some(("!rats:example.org".into(), "Rats".into()));
                popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
                popup.past = Some(PastMessages::Shareable);
                // The longer of the two ways it is said.
                popup.error = Some(format!("{} Not invited yet.", doubt.reason()));
                popup.set_doubt("@erin:example.org".into(), doubt.clone());
                let mut app = if width == 80 { App::demo() } else { phone() };
                app.modal = Some(Modal::New(Box::new(popup)));
                let view = render(&mut app, width, height);
                let at = format!("{doubt:?} at {width}x{height}");
                let said = words(&format!("{} Not invited yet.", doubt.reason()));
                assert!(inside(&view, "Invite to").contains(&said), "{at}:\n{view}");
                for part in [" Invite ", "Esc close"] {
                    assert!(view.contains(part), "{part:?}, {at}:\n{view}");
                }
                assert_eq!(
                    view.contains("[ ] Share past messages"),
                    *doubt != Doubt::NoLongerVerified,
                    "{at}:\n{view}"
                );
            }
            // What is said when it failed, the longest of it, and with a request to join that
            // was accepted.
            let out = "Their devices may already have the keys to past messages";
            for (accepts, said) in [
                (
                    false,
                    format!(
                        "It is not known whether the invitation went out (the server could not be \
                         reached): open Room info (F4) and check the member list. {out}."
                    ),
                ),
                (
                    true,
                    format!(
                        "@erin:example.org was not let in: the server did not answer. {out}, which \
                         cannot be taken back. Try again, with sharing or without."
                    ),
                ),
                (
                    true,
                    format!(
                        "{} @erin:example.org is not let in yet.",
                        Doubt::NoLongerVerified.reason()
                    ),
                ),
            ] {
                let mut popup = NewPopup::new(Stage::Invite);
                popup.room = Some(("!rats:example.org".into(), "Rats".into()));
                popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
                popup.join_request = accepts.then(|| "@erin:example.org".to_owned());
                popup.past = Some(PastMessages::Shareable);
                popup.error = Some(said.clone());
                let mut app = if width == 80 { App::demo() } else { phone() };
                app.modal = Some(Modal::New(Box::new(popup)));
                let view = render(&mut app, width, height);
                let at = format!("{said} at {width}x{height}");
                let (title, button) = if accepts {
                    ("Accept a", " Accept ")
                } else {
                    ("Invite to", " Invite ")
                };
                assert!(
                    inside(&view, title).contains(&words(&said)),
                    "{at}:\n{view}"
                );
                // The field, of which 36 columns show the end.
                assert!(
                    inside(&view, title).contains("rin:example.org"),
                    "{at}:\n{view}"
                );
                assert!(
                    view.contains(button) && view.contains("Esc close"),
                    "{at}:\n{view}"
                );
            }
            let mut info =
                InfoPopup::new("!rats:example.org", "Rats", crate::model::RoomKind::Room);
            info.set_details(RoomDetails {
                joined: 1,
                knock_requests: vec![RoomKnockRequest {
                    user_id: "@erin:example.org".into(),
                    name: "Erin".into(),
                    reason: None,
                    acceptable: true,
                    declinable: true,
                    bannable: true,
                }],
                newcomers_read_past: true,
                ..RoomDetails::default()
            });
            info.select(InfoRow::KnockRequest(0));
            let mut app = if width == 80 { App::demo() } else { phone() };
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let view = render(&mut app, width, height);
            assert!(
                inside(&view, "Room info").contains(&words(ACCEPTED_READ_PAST)),
                "{width}x{height}:\n{view}"
            );
        }
    }

    /// In a window with next to no height the field gives way: the reason why the switch
    /// went off is on screen, or the switch cannot be turned on.
    #[test]
    fn why_sharing_was_turned_off_is_on_screen_in_the_lowest_window() {
        use crate::manage::{NewPopup, Stage};
        use crate::matrix::{Doubt, IdentityKey, PastMessages};
        use crate::modal::Modal;

        let app_with = |doubt: &Doubt| {
            let mut popup = NewPopup::new(Stage::Invite);
            popup.room = Some(("!rats:example.org".into(), "Rats".into()));
            popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
            popup.past = Some(PastMessages::Shareable);
            popup.error = Some(format!("{} Not invited yet.", doubt.reason()));
            popup.set_doubt("@erin:example.org".into(), doubt.clone());
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app.modal = Some(Modal::New(Box::new(popup)));
            app
        };
        for (width, height) in [(36, 14), (36, 11), (41, 12), (41, 8), (100, 8)] {
            for doubt in [
                Doubt::Changed(IdentityKey::for_test("another key")),
                Doubt::NoLongerVerified,
                Doubt::Unchecked,
            ] {
                let mut app = app_with(&doubt);
                let view = render(&mut app, width, height);
                assert!(
                    view.contains(doubt.headline()),
                    "{doubt:?}, {width}x{height}:\n{view}"
                );
                assert_eq!(
                    view.contains("[ ] Share past messages"),
                    doubt != Doubt::NoLongerVerified,
                    "{doubt:?}, {width}x{height}:\n{view}"
                );
                assert!(view.contains(" Invite "), "{width}x{height}:\n{view}");
            }
        }
        // However low: what cannot be read cannot be agreed to, and what can be read can.
        for width in [36, 41, 100] {
            for height in 3..=30 {
                for found in [0, 5] {
                    let doubt = Doubt::Unchecked;
                    let mut app = app_with(&doubt);
                    if let Some(Modal::New(popup)) = &mut app.modal {
                        popup.user_results = (0..found)
                            .map(|n| crate::matrix::UserMatch {
                                user_id: format!("@erin{n}:example.org"),
                                display_name: None,
                                avatar: None,
                            })
                            .collect();
                    }
                    let view = render(&mut app, width, height);
                    let Some(Modal::New(popup)) = &mut app.modal else {
                        panic!("the popup is gone")
                    };
                    popup.settle();
                    assert!(popup.flip(NewPopup::SHARE));
                    assert_eq!(
                        popup.share_past,
                        view.contains(doubt.headline()),
                        "{width}x{height}, {found} found:\n{view}"
                    );
                }
            }
        }
    }

    /// Whom it is about, and that something goes on, is on screen in the lowest window that
    /// a popup is drawn in; and no key goes to a field that is not.
    #[test]
    fn the_lowest_window_names_the_person_and_says_what_is_waited_for() {
        use crate::manage::{NewPopup, Stage};
        use crate::matrix::{Doubt, IdentityKey, PastMessages};
        use crate::modal::Modal;

        const ERIN: &str = "@erin:example.org";
        // The field on a phone has one column less than that, and shows the end.
        let named = "rin:example.org";
        let invitation = |doubt: Option<Doubt>, past| {
            let mut popup = NewPopup::new(Stage::Invite);
            popup.room = Some(("!rats:example.org".into(), "Rats".into()));
            popup.user = crate::lineedit::LineEdit::from(ERIN);
            popup.past = Some(past);
            if let Some(doubt) = doubt {
                popup.error = Some(doubt.reason().to_owned());
                popup.set_doubt(ERIN.into(), doubt);
            }
            popup
        };
        let shown = |popup: NewPopup, width, height| {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app.modal = Some(Modal::New(Box::new(popup)));
            let view = render(&mut app, width, height);
            let Some(Modal::New(popup)) = app.modal else {
                panic!("the popup is gone")
            };
            (view, popup)
        };
        for width in [36, 41, 100] {
            for height in 3..=30 {
                for past in [PastMessages::Shareable, PastMessages::FromInvite] {
                    let mut popup = invitation(None, past);
                    popup.busy = Some("Sharing past messages, then inviting.");
                    let (view, _) = shown(popup, width, height);
                    if !view.contains("Invite to this room") {
                        continue;
                    }
                    let at = format!("{past:?}, {width}x{height}:\n{view}");
                    assert!(view.contains("Sharing past messages,"), "{at}");
                    assert!(view.contains(named), "{at}");
                }
                for doubt in [
                    Doubt::Changed(IdentityKey::for_test("another key")),
                    Doubt::NoLongerVerified,
                    Doubt::Unchecked,
                ] {
                    let popup = invitation(Some(doubt.clone()), PastMessages::Shareable);
                    let (view, popup) = shown(popup, width, height);
                    if !view.contains("Esc close") {
                        continue;
                    }
                    let at = format!("{doubt:?}, {width}x{height}:\n{view}");
                    assert!(view.contains(named), "{at}");
                    assert_eq!(popup.focus == 0, view.contains("User ID"), "{at}");
                    // Another thing to say does not need the field's row.
                    let mut popup = popup;
                    popup.error = Some("Could not invite: not allowed".into());
                    let (view, _) = shown(*popup, width, height);
                    assert!(view.contains("User ID"), "{at}\n{view}");
                }
            }
        }
    }

    /// What does not fit is reached with the keys, and the window says with which; what fits
    /// is as ever.
    #[test]
    fn a_note_too_long_for_a_low_window_scrolls_to_its_end() {
        use crate::modal::{Modal, ToastPopup};

        let text = "@erin:example.org · Rats: Invitation sent · past messages shared, but their \
                    identity changed meanwhile: ask them whether they reset it";
        for (width, height, fits) in [
            (80, 24, true),
            (36, 24, true),
            (36, 11, true),
            (41, 8, true),
            (41, 7, false),
            (41, 6, false),
            (36, 7, false),
            (36, 6, false),
        ] {
            let mut app = App::demo();
            app.modal = Some(Modal::Toast(ToastPopup::new(text)));
            let first = render(&mut app, width, height);
            assert_eq!(
                first.contains("↑↓ scroll"),
                !fits,
                "{width}x{height}:\n{first}"
            );
            assert!(first.contains("Esc close"), "{width}x{height}:\n{first}");
            assert!(
                first.contains("@erin:example.org"),
                "{width}x{height}:\n{first}"
            );
            let press = |app: &mut App, code| {
                app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
            };
            for _ in 0..20 {
                press(&mut app, KeyCode::Down);
                render(&mut app, width, height);
            }
            let last = render(&mut app, width, height);
            assert!(last.contains("reset it"), "{width}x{height}:\n{last}");
            assert_eq!(last == first, fits, "{width}x{height}:\n{last}");
            press(&mut app, KeyCode::PageUp);
            press(&mut app, KeyCode::Home);
            assert_eq!(render(&mut app, width, height), first);
            app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
                kind: crate::input::MouseEventKind::ScrollDown,
                column: 5,
                row: 2,
                modifiers: KeyModifiers::NONE,
            }));
            let turned = render(&mut app, width, height);
            assert_eq!(turned == first, fits, "{width}x{height}:\n{turned}");
            press(&mut app, KeyCode::End);
            assert_eq!(render(&mut app, width, height), last);
            press(&mut app, KeyCode::Enter);
            assert!(app.modal.is_none());
        }
    }

    /// The letters that scroll the other texts scroll a notice as well, and Space closes one
    /// the user opened. In one that opened by itself they are the rest of a word.
    #[test]
    fn letters_scroll_or_close_a_notice_only_where_the_user_opened_it() {
        use crate::modal::{Modal, ToastPopup};

        let text: String = (0..60).map(|n| format!("line {n}\n")).collect();
        let press = |app: &mut App, c| {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
            app.on_event(InputEvent::Key(key));
        };
        let mut app = App::demo();
        app.modal = Some(Modal::Toast(ToastPopup::new(text.clone())));
        let first = render(&mut app, 80, 24);
        press(&mut app, 'j');
        assert!(render(&mut app, 80, 24).contains("Notice · 2–"));
        press(&mut app, 'k');
        assert_eq!(render(&mut app, 80, 24), first);
        press(&mut app, ' ');
        assert!(app.modal.is_none());

        app.modal = Some(Modal::Toast(ToastPopup::unasked(text)));
        for c in ['j', 'k', 'j', ' ', 'q'] {
            press(&mut app, c);
            assert_eq!(render(&mut app, 80, 24), first, "{c:?}");
        }
    }

    /// The invitation's popup with its switch for past messages: at 80x24, on a phone's
    /// width, and with next to no height left by the keyboard.
    #[test]
    fn the_switch_for_past_messages_fits_every_screen() {
        use crate::manage::{NewPopup, Stage};
        use crate::matrix::PastMessages;
        use crate::modal::Modal;
        use crate::ui::hit::HitId;

        let popup = |past, error: Option<&str>| {
            let mut popup = NewPopup::new(Stage::Invite);
            popup.room = Some(("!rats:example.org".into(), "Rats".into()));
            popup.user = crate::lineedit::LineEdit::from("@erin:example.org");
            popup.past = Some(past);
            popup.error = error.map(Into::into);
            Some(Modal::New(Box::new(popup)))
        };
        let flip = HitId::Do(crate::action::Action::Manage(crate::manage::Click::Flip(
            NewPopup::SHARE,
        )));
        let failed = "Not invited. Past messages could not be shared: the server could not be \
                      reached. Try again, or turn sharing off.";

        let mut app = App::demo();
        app.modal = popup(PastMessages::Shareable, None);
        insta::assert_snapshot!("invite_past_messages_80x24", render(&mut app, 80, 24));
        app.modal = popup(PastMessages::Shareable, Some(failed));
        let view = render(&mut app, 80, 24);
        for part in [
            "[x] Share past messages",
            "They can read what was written before they came.",
            " Invite ",
            "or turn sharing off.",
            "Tab to sharing · Enter invite · Esc close",
        ] {
            assert!(view.contains(part), "{part:?} at 80x24:\n{view}");
        }

        let phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app
        };
        let mut app = phone();
        app.modal = popup(PastMessages::Shareable, None);
        insta::assert_snapshot!("invite_past_messages_phone", render(&mut app, 41, 30));
        for width in [41, 36] {
            for (height, error) in [
                (30, None),
                (30, Some(failed)),
                (12, None),
                (12, Some(failed)),
            ] {
                let mut app = phone();
                app.modal = popup(PastMessages::Shareable, error);
                let view = render(&mut app, width, height);
                let at = format!("{width}x{height}, error: {}", error.is_some());
                for part in [
                    "User ID",
                    "[x] Share past messages",
                    " Invite ",
                    "Enter invite · Esc close",
                ] {
                    assert!(view.contains(part), "{part:?} at {at}:\n{view}");
                }
                assert!(
                    error.is_none() || view.contains("Not invited."),
                    "{at}:\n{view}"
                );
                assert!(app.hits.rect_of(flip).is_some(), "{at}:\n{view}");
            }
            // Whatever height is left: the explanation is never cut in the middle.
            for height in 10..=30 {
                let mut app = phone();
                app.modal = popup(PastMessages::Shareable, None);
                if let Some(Modal::New(popup)) = &mut app.modal {
                    popup.room = Some((
                        "!rats:example.org".into(),
                        "The rats of the harbour and their friends".into(),
                    ));
                }
                let view = render(&mut app, width, height);
                let explained = view.contains("Who to invite") || view.contains("Search by name");
                assert_eq!(
                    explained,
                    view.contains("@name:server."),
                    "{width}x{height}:\n{view}"
                );
            }
            // The longest line, where there is no switch.
            let mut app = phone();
            app.modal = popup(PastMessages::NoCrossSigning, None);
            let view = render(&mut app, width, 30);
            assert!(view.contains("does not have yet."), "{width}:\n{view}");
            assert!(app.hits.rect_of(flip).is_none());
        }
    }

    #[test]
    fn phone_round5_choice_wrapping_and_toast_lifetimes() {
        use std::path::PathBuf;
        use std::time::Duration;

        use crate::app::collect::{ArchivePopup, ArchiveStage, Popup as CollectPopup};
        use crate::manage::{NewPopup, RoleChooser, SettingSubview, Stage};
        use crate::modal::{Modal, PollVotePopup};
        use crate::model::{PollAnswer, RoomKind};
        use crate::saved::{RemindForm, SavedPopup};
        use crate::ui::hit::HitId;

        let make_phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app
        };

        // Item 5: Archive dialog wraps every choice onto an indented continuation line at
        // 41 and 36 columns (never cuts "As far back as it goes, at most 5,000 messages")
        // and registers HitId::Collect on every wrapped line of that choice.
        for width in [41u16, 36] {
            let mut app = make_phone();
            app.modal = Some(Modal::Collect(CollectPopup::Archive(ArchivePopup {
                room_id: "!test:example.org".into(),
                room_name: "Test Lounge".into(),
                held: Some(42),
                selected: 3,
                dir: PathBuf::from("/tmp"),
                file_name: "Test-Lounge-2026-11-29-1405.md".into(),
                stage: ArchiveStage::Asking,
            })));
            let v = render(&mut app, width, 24);
            assert!(
                v.contains("As far back as it goes,") && v.contains("5,000 messages"),
                "archive choice must wrap cleanly without cutting at {width} cols:\n{v}"
            );
            assert!(
                !v.contains("at most 5…"),
                "archive choice must not truncate at {width} cols:\n{v}"
            );
            // Both wrapped lines of choice index 3 ("As far back...") are clickable.
            let mut hit_rows = std::collections::BTreeSet::new();
            for y in 0..24 {
                for x in 0..width {
                    if app.hits.at(x, y) == Some(HitId::Collect(3)) {
                        hit_rows.insert(y);
                    }
                }
            }
            assert!(
                hit_rows.len() >= 2,
                "wrapped archive choice must register hits on every line at {width} cols: {hit_rows:?}\n{v}"
            );
            insta::assert_snapshot!(format!("phone_archive_dialog_{width}"), v);
        }

        // Item 5: PollVotePopup, RemindForm, NewPopup chooser, RoomHistory setting picker,
        // and RoleChooser also wrap choices cleanly at 36 columns without cutting.
        {
            let mut app = make_phone();
            app.modal = Some(Modal::PollVote(PollVotePopup {
                room_id: "!r:example.org".into(),
                poll_event_id: "$p".into(),
                question: "Where should we meet?".into(),
                max_selections: 1,
                disclosed: true,
                total_voters: 2,
                answers: vec![
                    PollAnswer {
                        id: "a".into(),
                        text: "At the central station coffee shop upstairs".into(),
                        votes: 2,
                        own: true,
                    },
                    PollAnswer {
                        id: "b".into(),
                        text: "In the park by the fountain".into(),
                        votes: 0,
                        own: false,
                    },
                ],
                selected_ids: vec!["a".into()],
                cursor: 0,
                ended: false,
                scroll: 0,
                error: None,
            }));
            let v = render(&mut app, 36, 24);
            assert!(
                v.contains("At the central station") && v.contains("shop upstairs"),
                "poll vote choice must wrap cleanly:\n{v}"
            );
            assert!(
                v.contains("2 (100%)"),
                "poll vote count suffix must stay visible:\n{v}"
            );
        }
        {
            let mut app = make_phone();
            let form = RemindForm::new("!r:example.org".into(), "$e".into(), false);
            app.modal = Some(Modal::Saved(SavedPopup::form(form)));
            let v = render(&mut app, 36, 24);
            assert!(
                v.contains("tomorrow at 9:00") && v.contains("tomorrow 09:00"),
                "reminder choice label must wrap cleanly without cutting at 36 cols:\n{v}"
            );
        }
        {
            let mut app = make_phone();
            app.modal = Some(Modal::New(Box::new(NewPopup::new(Stage::Choose))));
            let v = render(&mut app, 36, 28);
            let modal_body: String = v.lines().take(18).collect::<Vec<_>>().join("\n");
            assert!(
                !modal_body.contains('…')
                    && modal_body.contains("an address or a link")
                    && modal_body.contains("to tidy ")
                    && modal_body.contains("     up "),
                "NewPopup chooser summaries must wrap rather than cut at 36 cols:\n{v}"
            );
        }
        {
            let mut app = make_phone();
            let mut info = crate::manage::InfoPopup::new("!r:example.org", "Test", RoomKind::Room);
            info.on_top = crate::manage::OnTop::Page(SettingSubview::History { selected: 2 });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let v = render(&mut app, 36, 24);
            let modal_body: String = v.lines().skip(1).take(13).collect::<Vec<_>>().join("\n");
            assert!(
                !modal_body.contains('…') && modal_body.contains("From join"),
                "room history setting picker must wrap rather than cut at 36 cols:\n{v}"
            );
        }
        {
            let mut app = make_phone();
            let mut info = crate::manage::InfoPopup::new("!r:example.org", "Test", RoomKind::Room);
            info.on_top = crate::manage::OnTop::Roles(RoleChooser {
                user_id: "@alice:example.org".into(),
                name: "Alice".into(),
                current_level: 100,
                is_self: false,
                own: crate::person::Own::default(),
                options: vec![
                    (100, "Administrator with full rights"),
                    (50, "Moderator"),
                    (0, "Default member"),
                ],
                selected: 0,
                scroll: 0,
            });
            app.modal = Some(Modal::RoomInfo(Box::new(info)));
            let v = render(&mut app, 36, 24);
            assert!(
                v.contains("Administrator with") && v.contains("(100) (current)"),
                "role chooser must wrap cleanly at 36 cols:\n{v}"
            );
        }

        // Item 6: uncut toasts expire after 3 s; truncated toasts (with `…`, tappable for
        // full text) stay 8 s.
        {
            let mut app = make_phone();
            app.show_toast("Copied");
            let v = render(&mut app, 36, 20);
            let status_line = v.lines().last().unwrap_or("");
            assert!(
                status_line.contains("Copied") && !status_line.contains('…'),
                "short toast should not truncate:\n{v}"
            );
            assert!(!app.toast_truncated);
            if let Some((_, since)) = &mut app.toast {
                *since = crate::time::Instant::now() - Duration::from_secs(4);
            }
            app.on_tick();
            assert!(app.toast.is_none(), "uncut toast must expire after 3 s");

            app.show_toast(
                "Could not reach the homeserver: connection timed out after waiting for a response",
            );
            let v_long = render(&mut app, 36, 20);
            let long_status = v_long.lines().last().unwrap_or("");
            assert!(
                long_status.contains('…'),
                "long phone toast should render truncated with ellipsis:\n{v_long}"
            );
            assert!(
                app.toast_truncated,
                "truncated toast must set toast_truncated"
            );
            if let Some((_, since)) = &mut app.toast {
                *since = crate::time::Instant::now() - Duration::from_secs(7);
            }
            app.on_tick();
            assert!(
                app.toast.is_some(),
                "truncated toast must still be visible at 7 s"
            );
            if let Some((_, since)) = &mut app.toast {
                *since = crate::time::Instant::now() - Duration::from_secs(9);
            }
            app.on_tick();
            assert!(app.toast.is_none(), "truncated toast must expire after 8 s");
        }
    }

    #[test]
    fn phone_round5_review_help_keybar_and_short_new_chooser() {
        use crate::manage::{NewPopup, Stage};
        use crate::modal::Modal;

        let make_phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app
        };

        // Item 2: Help keeps the shortened KEYBAR_HINT wrapped onto 2 rows at 41 and 36
        // cols even when the key list scrolls (never cut, never dropped).
        for width in [41u16, 36] {
            let mut app = make_phone();
            app.help_open = true;
            let v = render(&mut app, width, 24);
            let combined: String = v.lines().collect::<Vec<_>>().join(" ");
            assert!(
                combined.contains("Ctrl/Alt: tap = next key,")
                    && combined.contains("lock, tap = release"),
                "KEYBAR_HINT must stay visible and wrapped cleanly at {width} cols:\n{v}"
            );
            assert!(
                !v.lines()
                    .filter(|l| l.contains("Ctrl/Alt") || l.contains("tap = release"))
                    .any(|l| l.contains('…')),
                "KEYBAR_HINT must not truncate at {width} cols:\n{v}"
            );
            insta::assert_snapshot!(format!("phone_help_keybar_{width}"), v);
        }

        // Item 3: NewPopup chooser at 36x12 never hides the selected choice:
        // - on a 36x12 screen without key bar (inner height 9), all 4 choices stay visible
        //   plus the selected choice's summary wraps;
        // - on a 36x12 phone screen with key bar + composer (inner height 4), scrolling
        //   keeps the selected choice visible for every selection 0..4;
        // - on a phone with an inner height of 2*4 + 1, unselected summaries compact to
        //   1 line with `…` while the selected choice wraps.
        for selected in 0..Stage::CHOICES.len() {
            let mut app = App::demo();
            let mut popup = NewPopup::new(Stage::Choose);
            popup.choice = selected;
            app.modal = Some(Modal::New(Box::new(popup)));
            let v = render(&mut app, 36, 12);
            for (idx, stage) in Stage::CHOICES.iter().enumerate() {
                assert!(
                    v.contains(stage.title()),
                    "choice {} ({}) must stay visible at 36x12 when choice {selected} is selected:\n{v}",
                    idx + 1,
                    stage.title()
                );
            }
            let marker = format!("› {} ", selected + 1);
            assert!(
                v.contains(&marker),
                "selected marker {marker:?} must be visible at 36x12:\n{v}"
            );

            let mut phone = make_phone();
            let mut phone_popup = NewPopup::new(Stage::Choose);
            phone_popup.choice = selected;
            phone.modal = Some(Modal::New(Box::new(phone_popup)));
            let vp = render(&mut phone, 36, 12);
            assert!(
                vp.contains(&marker) && vp.contains(Stage::CHOICES[selected].title()),
                "selected choice {} must stay visible on 36x12 phone:\n{vp}",
                selected + 1
            );
        }
        {
            // Some phone height between too short and roomy enough for every summary in
            // full: there the selected choice wraps its summary while the others compact.
            let wraps_and_compacts = |height: u16| {
                let mut app = make_phone();
                let mut popup = NewPopup::new(Stage::Choose);
                popup.choice = 3;
                app.modal = Some(Modal::New(Box::new(popup)));
                let v = render(&mut app, 36, height);
                let ok = v.contains("› 4 Create a space")
                    && v.contains("A place that gathers")
                    // Wrapped in full: its last word on a line of its own.
                    && v.contains("to tidy ")
                    && v.contains("     up ")
                    && v.contains("1 Join a room")
                    && v.lines()
                        .any(|line| line.contains("Search by name") && line.contains('…'));
                (ok, v)
            };
            assert!(
                (14..=30).any(|height| wraps_and_compacts(height).0),
                "no phone height where the selected summary wraps and the others compact:\n{}",
                (18..=25)
                    .map(|height| format!("{height}:\n{}", wraps_and_compacts(height).1))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }

    #[test]
    fn phone_preview4_help_and_settings_wrapping() {
        use super::HitId;
        use crate::matrix::{BackupStatus, DeviceTrust, Identity, RecoveryStatus, Security};
        use crate::modal::{Modal, Setting, SettingsMenu};
        use crate::notify::{NotificationPermission, NotifyMode};

        let make_phone = || {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_coarse_pointer(true);
            app.set_key_bar(true);
            app
        };

        let extract_popup_body = |rendered: &str| -> Vec<String> {
            let mut out = Vec::new();
            let mut inside = false;
            for raw in rendered.lines() {
                let row = raw
                    .split_once("\" Hidden by")
                    .map_or(raw, |(head, _)| head)
                    .trim_matches('"');
                if !inside {
                    if row.contains("╭ Keys") || row.contains("╭ Settings") {
                        inside = true;
                    }
                    continue;
                }
                if row.contains('╰') && (row.contains("Esc to close") || row.contains("Esc close"))
                {
                    break;
                }
                let chars: Vec<char> = row.chars().collect();
                if chars.len() > 4 {
                    let inner: String = chars[2..chars.len() - 2].iter().collect();
                    out.push(inner.trim().to_owned());
                }
            }
            out
        };

        // Item 1: Help wraps long descriptions onto indented continuation lines at 41 and
        // 36 cols so nothing is cut at the right edge while scrolling works as before.
        for width in [41u16, 36] {
            let mut app = make_phone();
            app.help_open = true;
            let mut all_visible_lines = Vec::new();
            for scroll in (0..=40).step_by(8) {
                app.help_lines.scroll = scroll;
                let v = render(&mut app, width, 36);
                all_visible_lines.extend(extract_popup_body(&v));
            }
            let joined = all_visible_lines.join(" ");
            for expected in [
                "Close, cancel or go back",
                "Newest room with notifications",
                "Next space (then all rooms)",
                "Hide or show the room list",
            ] {
                assert!(
                    joined.contains(expected),
                    "Help at {width} cols cut description {expected:?}"
                );
            }
            for cut in [
                "Close, cancel or go bac",
                "Newest room with notifi",
                "Next space (then all ro",
                "Hide or show the room l",
            ] {
                assert!(
                    !all_visible_lines.iter().any(|l| l.ends_with(cut)),
                    "Help at {width} cols must not cut {cut:?}"
                );
            }
        }

        // Item 2: Settings drops inline "Enter to view" when it does not fit and wraps
        // long values (Theme, Notifications + Allow, Encryption, Key backup, Logout) onto
        // indented continuation lines with nothing cut at 41 and 36 cols.
        for width in [41u16, 36] {
            let mut app = make_phone();
            app.user_id = Some("@alice:localhost".to_owned());
            app.notify_mode = NotifyMode::Auto;
            app.notification_permission = NotificationPermission::Default;
            app.verify.security = Some(Security {
                device: DeviceTrust::Unverified,
                identity: Identity::Missing,
                replaced: false,
                signing_keys: false,
                master_key: false,
                other_devices: false,
                devices: 1,
                recovery: RecoveryStatus::NotSetUp,
                backup: BackupStatus::Inactive,
                own_keys: crate::matrix::OwnKeys::There,
            });

            // Bottom/account view: Notification keywords, What the app found, Encryption,
            // Sessions, Key backup, Ignored users, Log out.
            let menu = SettingsMenu::select_on(Setting::Logout, false, app.platform);
            app.modal = Some(Modal::Settings(menu));
            let v = render(&mut app, width, 36);
            let modal_lines = extract_popup_body(&v);
            assert!(
                !modal_lines.is_empty(),
                "expected Settings popup rows at {width} cols:\n{v}"
            );
            for line in &modal_lines {
                assert!(
                    !line.contains('…'),
                    "Settings row must not truncate with ellipsis at {width} cols: {line:?}\n{v}"
                );
                assert!(
                    !line.contains("Enter to vi"),
                    "Settings must drop inline Enter to view when narrow at {width} cols:\n{v}"
                );
            }
            let flat = modal_lines.join(" ");
            assert!(
                flat.contains("not set up, Enter to set up"),
                "Encryption value must wrap completely at {width} cols:\n{v}"
            );
            // Key backup: "not set up" whole, besides the Encryption row's.
            assert!(
                flat.matches("not set up").count() >= 2,
                "Key backup value must show completely at {width} cols:\n{v}"
            );
            assert!(
                flat.contains("@alice:localhost"),
                "Logout account must wrap completely at {width} cols:\n{v}"
            );
            insta::assert_snapshot!(format!("phone_settings_{width}"), v);

            // Enabled Playback speed row on phone widths (when browser supports audio).
            let mut speed_app = App::demo();
            speed_app.set_platform(crate::platform::Platform::Browser);
            speed_app.set_audio_formats(crate::audio::Formats::ALL);
            let speed_menu =
                SettingsMenu::select_on(Setting::PlaybackSpeed, false, speed_app.platform);
            speed_app.modal = Some(Modal::Settings(speed_menu));
            let speed_v = render(&mut speed_app, width, 24);
            assert!(
                speed_v.contains("Playback speed") && speed_v.contains("◂ 1× ▸"),
                "enabled Playback speed row must render cleanly at {width} cols:\n{speed_v}"
            );
            insta::assert_snapshot!(format!("phone_settings_speed_{width}"), speed_v);

            // Top view: Theme and Notifications wrap cleanly and keep interactive hit targets.
            // Height 44 keeps both visible at 36 cols now that Animated pictures is exposed.
            let top_h = 44;
            let top_menu = SettingsMenu::select_on(Setting::Notifications, false, app.platform);
            app.modal = Some(Modal::Settings(top_menu));
            let top_v = render(&mut app, width, top_h);
            assert!(
                top_v.contains("◂ rat-dark ▸"),
                "Theme cycle must not truncate at {width} cols:\n{top_v}"
            );
            assert!(
                top_v.contains("○ browser") && top_v.contains("Allow"),
                "Notifications status and Allow button must wrap cleanly at {width} cols:\n{top_v}"
            );
            for line in &extract_popup_body(&top_v) {
                assert!(
                    !line.contains('…'),
                    "Top Settings row must not truncate at {width} cols: {line:?}\n{top_v}"
                );
            }
            // Pointer hits on wrapped Theme arrows and wrapped Notifications Allow button.
            let theme_idx = Setting::ALL
                .iter()
                .position(|&s| s == Setting::Theme)
                .unwrap();
            let notif_idx = Setting::ALL
                .iter()
                .position(|&s| s == Setting::Notifications)
                .unwrap();
            let has_theme_arrow = (0..width).any(|x| {
                (0..top_h).any(|y| app.hits.at(x, y) == Some(HitId::Setting(theme_idx, 1)))
            });
            let has_allow_hit = (0..width).any(|x| {
                (0..top_h).any(|y| app.hits.at(x, y) == Some(HitId::Setting(notif_idx, 1)))
            });
            assert!(
                has_theme_arrow && has_allow_hit,
                "wrapped Settings rows must keep interactive hit targets at {width} cols"
            );
        }
    }

    #[test]
    fn editable_settings_stay_single_line_without_jumping_height() {
        use crate::lineedit::LineEdit;
        use crate::modal::{Modal, Setting, SettingsMenu};

        let popup_bounds = |rendered: &str| -> (usize, usize) {
            let mut top = None;
            let mut bottom = None;
            for (idx, line) in rendered.lines().enumerate() {
                if line.contains("╭ Settings ") {
                    top = Some(idx);
                }
                if line.contains('╰') && line.contains("Esc close") {
                    bottom = Some(idx);
                }
            }
            let top = top.expect("expected Settings top border");
            let bottom = bottom.expect("expected Settings bottom border");
            (top, bottom - top + 1)
        };

        let long_dir = "/home/user/very/long/downloads/directory/matrix-rat-files-archive";
        let long_cmd = "llm --model very-long-model-name --system-prompt summarise-chat";

        for (setting, value) in [
            (Setting::DownloadDir, long_dir),
            (Setting::SummaryCommand, long_cmd),
        ] {
            let label = setting.label();
            for width in [64u16, 62, 36] {
                let mut app = App::demo();
                let mut m = SettingsMenu::select_on(setting, false, app.platform);
                m.editing = Some(LineEdit::from(value));
                app.modal = Some(Modal::Settings(m));
                app.on_event(key(KeyCode::Enter));

                // Height 60 leaves headroom so any row wrapping would visibly grow and
                // re-centre the Settings popup.
                let menu = SettingsMenu::select_on(setting, false, app.platform);
                app.modal = Some(Modal::Settings(menu));
                let before = render(&mut app, width, 60);
                let bounds_before = popup_bounds(&before);
                let setting_lines: Vec<&str> = before
                    .lines()
                    .filter(|l| l.contains(&format!("› {label}")))
                    .collect();
                assert_eq!(
                    setting_lines.len(),
                    1,
                    "{label} must render on a single row at {width} cols:\n{before}"
                );
                assert!(
                    setting_lines[0].contains('…'),
                    "long {label} must truncate with ellipsis on one line at {width} cols:\n{before}"
                );
                // The line right after the selected editable row must not be a wrapped
                // continuation of its value.
                let row_idx = before
                    .lines()
                    .position(|l| l.contains(&format!("› {label}")))
                    .unwrap();
                let next_line = before.lines().nth(row_idx + 1).unwrap_or("");
                assert!(
                    !next_line.contains("archive") && !next_line.contains("summarise-chat"),
                    "{label} must not wrap onto the following line at {width} cols:\n{before}"
                );

                // Enter edit mode via Enter and verify popup position and height stay identical.
                app.on_event(key(KeyCode::Enter));
                assert!(
                    matches!(&app.modal, Some(Modal::Settings(m)) if m.editing.is_some()),
                    "Enter must start editing {label}"
                );
                let during = render(&mut app, width, 60);
                let bounds_during = popup_bounds(&during);
                assert_eq!(
                    bounds_during, bounds_before,
                    "editing {label} at {width} cols must not change popup position or height:\nbefore:\n{before}\nduring:\n{during}"
                );
            }
        }
    }

    #[test]
    fn recovery_popup_shows_paste_text_in_browser_only_and_pastes_in_gesture() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::modal::{Modal, RecoveryForm};
        use crate::platform::Platform;
        use crate::ui::hit::HitId;

        for (width, height) in [(100u16, 30u16), (41, 23)] {
            let mut term = App::demo();
            term.set_platform(Platform::Terminal);
            term.modal = Some(Modal::Recovery(RecoveryForm::default()));
            let screen = render(&mut term, width, height);
            assert!(
                !screen.contains("Paste text"),
                "terminal must not show Paste text at {width}x{height}:\n{screen}"
            );
            assert!(term.hits.rect_of(HitId::PasteText).is_none());

            let mut busy = App::demo();
            busy.set_platform(Platform::Browser);
            busy.modal = Some(Modal::Recovery(RecoveryForm {
                busy: true,
                ..RecoveryForm::default()
            }));
            let screen = render(&mut busy, width, height);
            assert!(
                !screen.contains("Paste text"),
                "busy browser recovery must not show Paste text at {width}x{height}:\n{screen}"
            );
            assert!(busy.hits.rect_of(HitId::PasteText).is_none());
        }

        let assert_browser_paste_row = |screen: &str| {
            let paste_line = screen
                .lines()
                .find(|line| line.contains("Paste text"))
                .expect("browser recovery must render Paste text");
            assert!(
                !paste_line.contains("Unlock") && !paste_line.contains("Later"),
                "Paste text must sit on its own row:\n{screen}"
            );
        };

        let mut wide_app = App::demo();
        wide_app.set_platform(Platform::Browser);
        wide_app.set_key_bar(false);
        wide_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let wide = render(&mut wide_app, 100, 30);
        assert_browser_paste_row(&wide);
        let wide_rect = wide_app
            .hits
            .rect_of(HitId::PasteText)
            .expect("Paste text hit");
        assert!(!wide_app.is_text_hit(wide_rect.x, wide_rect.y));
        insta::assert_snapshot!("browser_recovery_wide", wide);

        let mut narrow_app = App::demo();
        narrow_app.set_platform(Platform::Browser);
        narrow_app.set_key_bar(true);
        narrow_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let narrow = render(&mut narrow_app, 41, 23);
        assert_browser_paste_row(&narrow);
        let narrow_rect = narrow_app
            .hits
            .rect_of(HitId::PasteText)
            .expect("Paste text hit");
        assert!(!narrow_app.is_text_hit(narrow_rect.x, narrow_rect.y));
        insta::assert_snapshot!("browser_recovery_narrow", narrow);

        for (app, rect) in [(&mut wide_app, wide_rect), (&mut narrow_app, narrow_rect)] {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x + 1,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            }));
            let reqs = app.take_os_requests();
            let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
                panic!("expected single ReadClipboard request, got {reqs:?}");
            };
            app.on_clipboard_paste(id, "EsTx 1234 ABCD EFGH".into());
            assert_eq!(app.text_focus().unwrap().text(), "EsTx 1234 ABCD EFGH");
        }

        let mut short_app = App::demo();
        short_app.set_platform(Platform::Browser);
        short_app.set_key_bar(true);
        short_app.modal = Some(Modal::Recovery(RecoveryForm {
            error: Some("Wrong recovery key".into()),
            ..RecoveryForm::default()
        }));
        let short = render(&mut short_app, 36, 12);
        assert!(short.contains("Recovery key"), "{short}");
        assert!(short.contains("Unlock"), "{short}");
        assert!(short.contains("Wrong recovery key"), "{short}");
        assert!(short.contains("Paste text"), "{short}");
    }

    #[test]
    fn help_and_doctor_show_version_and_preview_commit() {
        use crate::platform::Platform;

        let pkg_ver = env!("CARGO_PKG_VERSION");

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_preview_commit(Some("  1a2b3c4!@#\n"));
        assert_eq!(app.version_label(), format!("{pkg_ver} · preview 1a2b3c4"));
        assert_eq!(
            app.app_version_label(),
            format!("matrix-rat {pkg_ver} · preview 1a2b3c4")
        );
        // Debug never prints raw preview_commit string.
        assert!(!format!("{app:?}").contains("1a2b3c4"));

        // Long commit is capped at 32 chars; blank/punctuation-only resets to None.
        let mut long_app = App::demo();
        long_app.set_preview_commit(Some(&"a".repeat(40)));
        assert_eq!(
            long_app.version_label(),
            format!("{pkg_ver} · preview {}", "a".repeat(32))
        );
        long_app.set_preview_commit(Some("  !!!  "));
        assert_eq!(long_app.version_label(), pkg_ver);

        // Help top-right border shows version without adding vertical rows, wide & narrow.
        for platform in [Platform::Terminal, Platform::Browser] {
            let mut help_app = App::demo();
            help_app.set_platform(platform);
            help_app.help_open = true;
            let screen = render(&mut help_app, 100, 30);
            let top = screen.lines().next().unwrap();
            assert!(
                top.contains("Keys") && top.contains(&format!("matrix-rat {pkg_ver}")),
                "{platform:?} help top border:\n{top}"
            );
        }

        let mut preview_help = App::demo();
        preview_help.set_platform(Platform::Browser);
        preview_help.set_preview_commit(Some("1a2b3c4"));
        preview_help.help_open = true;
        let wide_help = render(&mut preview_help, 100, 30);
        let wide_top = wide_help.lines().next().unwrap();
        assert!(
            wide_top.contains(&format!("matrix-rat {pkg_ver} · preview 1a2b3c4")),
            "wide preview help top border:\n{wide_top}"
        );

        preview_help.set_key_bar(true);
        let narrow_help = render(&mut preview_help, 36, 23);
        let narrow_top = narrow_help
            .lines()
            .find(|l| l.contains("Keys"))
            .expect("narrow help top border");
        assert!(
            narrow_top.contains("Keys") && narrow_top.contains(pkg_ver),
            "narrow preview help must keep Keys and version:\n{narrow_top}"
        );

        // Doctor includes preview commit when set.
        let mut doc_app = App::demo();
        doc_app.set_platform(Platform::Browser);
        doc_app.set_preview_commit(Some("1a2b3c4"));
        doc_app.perform(Action::Doctor);
        let doc_screen = render(&mut doc_app, 100, 30);
        assert!(
            doc_screen.contains(&format!("{pkg_ver} · preview 1a2b3c4")),
            "browser doctor must include preview commit:\n{doc_screen}"
        );
    }

    /// The sync keeps failing with what the server sends: the browser's status line offers
    /// to load the page anew where it offers an update, its pill does so, and Settings >
    /// Connection says what failed. An update's news comes first; the terminal is never
    /// offered it; it goes once the sync holds again, and the last problem stays.
    #[test]
    fn status_line_offers_a_reload_when_the_sync_keeps_failing() {
        use crate::app::{OsRequest, UpdateBanner};
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::{MatrixEvent, SyncStatus, SyncTrouble};
        use crate::platform::Platform;
        use crate::ui::hit::HitId;

        let stuck = SyncTrouble {
            why: "store: TransactionInactiveError".to_owned(),
            at: "07:20".to_owned(),
            in_a_row: 4,
            reload: true,
        };
        for (width, height, key_bar) in [(100u16, 30u16, false), (41, 23, true), (36, 23, true)] {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(key_bar);
            app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
            app.on_matrix(MatrixEvent::SyncTrouble(stuck.clone()));
            assert_eq!(app.banner(), UpdateBanner::SyncReload);
            let screen = render(&mut app, width, height);
            let last_line = screen.lines().last().unwrap();
            assert!(
                (last_line.contains("Sync keeps failing") || last_line.contains("Sync stuck"))
                    && last_line.contains("Reload"),
                "the offer must fit on the status row at {width}x{height}:\n{screen}"
            );
            let reload_rect = app
                .hits
                .rect_of(HitId::UpdateReload)
                .expect("the Reload pill is clickable");
            assert_eq!(reload_rect.y, height - 1);
            let _ = app.take_os_requests();
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: reload_rect.x + 1,
                row: reload_rect.y,
                modifiers: KeyModifiers::NONE,
            }));
            assert_eq!(app.take_os_requests(), vec![OsRequest::Reload]);
        }

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        app.on_matrix(MatrixEvent::SyncTrouble(stuck.clone()));
        assert_eq!(
            app.connection_text(),
            "offline · last problem 07:20: store: TransactionInactiveError (4 in a row)"
        );
        // Settings > Connection shows all of it, wrapped, on phones and on a desktop
        // (agy, Task 212, M1: it was cut after the time).
        for (width, height) in [(36u16, 40u16), (41, 40), (64, 40), (100, 40)] {
            use crate::modal::{Modal, Setting, SettingsMenu};
            app.modal = Some(Modal::Settings(SettingsMenu::select_on(
                Setting::Connection,
                false,
                Platform::Browser,
            )));
            let screen = render(&mut app, width, height);
            let shown: Vec<&str> = screen
                .lines()
                .skip_while(|line| !line.contains("○ offline"))
                .take(6)
                .collect();
            let end = shown
                .iter()
                .position(|line| line.contains("row)"))
                .unwrap_or_else(|| panic!("no end at {width}x{height}:\n{screen}"));
            let words = shown[..=end].join(" ");
            for word in ["07:20:", "store:", "TransactionInactiveError", "(4", "row)"] {
                assert!(
                    words.split_whitespace().any(|shown| shown == word),
                    "{word} at {width}x{height}:\n{screen}"
                );
            }
            assert!(!words.contains('…'), "cut at {width}x{height}:\n{screen}");
        }
        app.modal = None;
        // An update waits: its offer, and its pill takes the update.
        app.set_update_banner(UpdateBanner::Offer);
        assert_eq!(app.banner(), UpdateBanner::Offer);
        app.set_update_banner(UpdateBanner::None);
        // The sync holds again: no offer, and the last problem stays in Settings.
        app.on_matrix(MatrixEvent::SyncTrouble(SyncTrouble {
            reload: false,
            ..stuck.clone()
        }));
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        assert_eq!(app.banner(), UpdateBanner::None);
        let screen = render(&mut app, 100, 30);
        assert!(!screen.contains("Sync keeps failing"), "{screen}");
        assert_eq!(
            app.connection_text(),
            "synced · last problem 07:20: store: TransactionInactiveError (4 in a row)"
        );

        // The terminal: never offered (it has no page to load).
        let mut term = App::demo();
        term.on_matrix(MatrixEvent::SyncTrouble(stuck));
        assert_eq!(term.banner(), UpdateBanner::None);
        let screen = render(&mut term, 100, 30);
        assert!(!screen.contains("Sync keeps failing"), "{screen}");
    }

    /// A failed save of the session's refreshed tokens is said in a toast and then in
    /// the status line, in the terminal and in the browser, until a save works (C3-10).
    #[test]
    fn an_unsaved_session_is_said_in_the_status_line_until_it_is_saved() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;
        for platform in [Platform::Terminal, Platform::Browser] {
            let mut app = App::demo();
            app.set_platform(platform);
            app.on_matrix(MatrixEvent::SessionSaved(false));
            let toast = app.toast.as_ref().map(|(text, _)| text.clone());
            assert!(
                toast
                    .as_deref()
                    .is_some_and(|text| text.contains("tries again")),
                "{toast:?}"
            );
            app.toast = None;
            let screen = render(&mut app, 100, 30);
            assert!(
                screen
                    .lines()
                    .last()
                    .unwrap()
                    .contains("session not saved: trying again"),
                "{platform:?}\n{screen}"
            );
            // Still failing: no new toast.
            app.on_matrix(MatrixEvent::SessionSaved(false));
            assert!(app.toast.is_none());
            // Saved after all: the note goes.
            app.on_matrix(MatrixEvent::SessionSaved(true));
            let screen = render(&mut app, 100, 30);
            assert!(!screen.contains("session not saved"), "{screen}");
        }
    }

    /// The unsaved-session note and the crash item of an earlier run share the status
    /// line: both are shown where there is room, and in the browser's narrow row, which
    /// wraps onto a second line, neither pushes the other out. On a narrow terminal the
    /// note stays whole; the crash item is the terminal's lowest-priority item and may
    /// give way there, as it does beside any other notice.
    #[test]
    fn an_unsaved_session_and_a_crash_item_are_both_in_the_status_line() {
        use crate::matrix::MatrixEvent;
        use crate::platform::Platform;
        let note = crate::crash::format_note(
            Platform::Terminal,
            crate::crash::CrashPart::Ui,
            Some("717c556 (release)"),
            Some("x86_64-unknown-linux-gnu"),
            Some("engine/src/ui/timeline.rs"),
            Some(412),
            Some(1_797_430_925),
        );
        // The status rows at the bottom, as one line of single spaces, so a word
        // wrapped onto the second row still reads on.
        let status_rows = |screen: &str| {
            let rows: Vec<&str> = screen.lines().collect();
            rows[rows.len().saturating_sub(2)..]
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        for (platform, width, crash_shown) in [
            (Platform::Terminal, 200, true),
            (Platform::Terminal, 40, false),
            (Platform::Browser, 200, true),
            (Platform::Browser, 50, true),
        ] {
            let mut app = App::demo();
            app.set_platform(platform);
            app.set_crash_note(Some(note.clone()));
            app.on_matrix(MatrixEvent::SessionSaved(false));
            app.toast = None;
            let screen = render(&mut app, width, 30);
            let rows = status_rows(&screen);
            assert!(
                rows.contains("session not saved: trying again"),
                "{platform:?} {width}\n{screen}"
            );
            if crash_shown {
                assert!(
                    rows.contains("rashed View"),
                    "{platform:?} {width}\n{screen}"
                );
            }
        }
    }

    #[test]
    fn status_line_update_banner_page_note_and_palette_reload() {
        use crate::app::{OsRequest, UpdateBanner};
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::modal::Modal;
        use crate::palette::Target;
        use crate::platform::Platform;
        use crate::ui::hit::HitId;

        // Browser offer on desktop (100x30) and phone (36x23, 41x23): single row + clickable Reload.
        for (width, height, key_bar) in [(100u16, 30u16, false), (41, 23, true), (36, 23, true)] {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(key_bar);
            app.set_update_banner(UpdateBanner::Offer);
            let screen = render(&mut app, width, height);
            let last_line = screen.lines().last().unwrap();
            assert!(
                last_line.contains("Update available") && last_line.contains("Reload"),
                "Offer must fit on 1 status row at {width}x{height}:\n{screen}"
            );
            let reload_rect = app
                .hits
                .rect_of(HitId::UpdateReload)
                .expect("UpdateReload hit must be registered");
            assert_eq!(reload_rect.y, height - 1);
            assert!(reload_rect.right() <= width);

            // Clicking Reload emits OsRequest::ApplyUpdate.
            let _ = app.take_os_requests();
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: reload_rect.x + 1,
                row: reload_rect.y,
                modifiers: KeyModifiers::NONE,
            }));
            assert_eq!(app.take_os_requests(), vec![OsRequest::ApplyUpdate]);
        }

        // Update Reload pill stays un-dimmed and clickable when modals with a backdrop
        // (Login, Recovery, Help) are open at both phone (41x25, keybar on) and desktop
        // (100x30, keybar off).
        use crate::modal::{LoginForm, RecoveryForm};
        use ratatui::style::Modifier;
        for (width, height, key_bar) in [(41u16, 25u16, true), (100u16, 30u16, false)] {
            for kind in ["login", "recovery", "help"] {
                let mut app = App::demo();
                app.set_platform(Platform::Browser);
                app.set_key_bar(key_bar);
                app.set_update_banner(UpdateBanner::Offer);
                match kind {
                    "login" => {
                        app.modal = Some(Modal::Login(LoginForm::new(None)));
                    }
                    "recovery" => {
                        app.modal = Some(Modal::Recovery(RecoveryForm::default()));
                    }
                    "help" => {
                        app.help_open = true;
                    }
                    _ => unreachable!(),
                }
                let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
                term.draw(|frame| super::draw(frame, &mut app)).unwrap();
                let reload_rect = app.hits.rect_of(HitId::UpdateReload).unwrap_or_else(|| {
                    panic!("missing UpdateReload over {kind} at {width}x{height}")
                });
                assert_eq!(reload_rect.y, height - 1);
                assert_eq!(
                    app.hits.at(reload_rect.x, reload_rect.y),
                    Some(HitId::UpdateReload),
                    "{kind} at {width}x{height}"
                );
                let buf = term.backend().buffer();
                for col in reload_rect.x..reload_rect.right() {
                    assert!(
                        !buf[(col, reload_rect.y)].modifier.contains(Modifier::DIM),
                        "Reload pill dimmed over {kind} at {width}x{height} col={col}"
                    );
                    assert!(
                        !app.backdrop_dim()
                            .iter()
                            .any(|r| r.contains(col, reload_rect.y)),
                        "Reload pill covered by browser backdrop over {kind} at {width}x{height} col={col}"
                    );
                }
                let _ = app.take_os_requests();
                app.on_event(InputEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: reload_rect.x,
                    row: reload_rect.y,
                    modifiers: KeyModifiers::NONE,
                }));
                assert_eq!(
                    app.take_os_requests(),
                    vec![OsRequest::ApplyUpdate],
                    "clicking Reload over {kind} at {width}x{height}"
                );
            }
        }

        // Terminal WorkerRestart pill stays un-dimmed and clickable above open popups
        // (Login, Recovery, Help) at both 80x24 and 100x30.
        for (width, height) in [(80u16, 24u16), (100u16, 30u16)] {
            for kind in ["login", "recovery", "help"] {
                let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
                let mut app = App::new_in_scheme(
                    &crate::config::Config::default(),
                    Box::new(crate::storage::MemStorage::default()),
                    Box::new(crate::probes::TestProbes::default()),
                    Some(handle),
                    crate::theme::ColorScheme::Dark,
                );
                app.on_worker_crashed(false);
                assert!(app.worker_stopped());
                match kind {
                    "login" => {
                        app.modal = Some(Modal::Login(LoginForm::new(None)));
                    }
                    "recovery" => {
                        app.modal = Some(Modal::Recovery(RecoveryForm::default()));
                    }
                    "help" => {
                        app.help_open = true;
                    }
                    _ => unreachable!(),
                }
                let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
                term.draw(|frame| super::draw(frame, &mut app)).unwrap();
                let restart_rect = app.hits.rect_of(HitId::WorkerRestart).unwrap_or_else(|| {
                    panic!("missing WorkerRestart over {kind} at {width}x{height}")
                });
                assert_eq!(restart_rect.y, height - 1);
                assert_eq!(
                    app.hits.at(restart_rect.x, restart_rect.y),
                    Some(HitId::WorkerRestart),
                    "{kind} at {width}x{height}"
                );
                let buf = term.backend().buffer();
                for col in restart_rect.x..restart_rect.right() {
                    assert!(
                        !buf[(col, restart_rect.y)].modifier.contains(Modifier::DIM),
                        "Restart pill dimmed over {kind} at {width}x{height} col={col}"
                    );
                }
                app.on_event(InputEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: restart_rect.x,
                    row: restart_rect.y,
                    modifiers: KeyModifiers::NONE,
                }));
                assert!(
                    app.take_worker_restart_request(),
                    "clicking Restart over {kind} at {width}x{height}"
                );
            }
        }

        // AfterSending and Updating on desktop and narrow phone.
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_update_banner(UpdateBanner::AfterSending);
        let after_desk = render(&mut app, 100, 30);
        assert!(
            after_desk
                .lines()
                .last()
                .unwrap()
                .contains("Updating when it is safe…"),
            "{after_desk}"
        );
        app.set_key_bar(true);
        let after_phone = render(&mut app, 36, 23);
        assert!(
            after_phone
                .lines()
                .last()
                .unwrap()
                .contains("Updating when it is safe…"),
            "{after_phone}"
        );
        let after_tiny = render(&mut app, 24, 23);
        assert!(
            after_tiny
                .lines()
                .last()
                .unwrap()
                .contains("Updating soon…"),
            "{after_tiny}"
        );

        app.set_update_banner(UpdateBanner::Updating);
        let updating_phone = render(&mut app, 36, 23);
        assert!(
            updating_phone.lines().last().unwrap().contains("Updating…"),
            "{updating_phone}"
        );

        // Active toast takes priority over UpdateBanner.
        app.set_update_banner(UpdateBanner::Offer);
        app.show_toast("Copied");
        let toast_over = render(&mut app, 100, 30);
        assert!(toast_over.lines().last().unwrap().contains("Copied"));
        assert!(!toast_over.lines().last().unwrap().contains("Reload"));
        assert!(app.hits.rect_of(HitId::UpdateReload).is_none());

        // page_note renders when no toast or update_banner is active.
        let mut note_app = App::demo();
        note_app.set_platform(Platform::Browser);
        note_app.set_page_note(Some("Open matrix-rat in one tab only"));
        let note_desk = render(&mut note_app, 100, 30);
        assert!(
            note_desk
                .lines()
                .last()
                .unwrap()
                .contains("Open matrix-rat in one tab only"),
            "{note_desk}"
        );
        note_app.set_key_bar(true);
        // At 41 cols on phone, @1 and the page note both fit cleanly.
        let note_phone_41 = render(&mut note_app, 41, 23);
        assert!(
            note_phone_41
                .lines()
                .last()
                .unwrap()
                .contains("Open matrix-rat in one tab only"),
            "{note_phone_41}"
        );
        // At 36 cols (inner_w = 32), @1 would leave 28 cols, so verify page_note renders
        // when no higher-priority item takes the row.
        for room in &mut note_app.rooms {
            room.mention = false;
            room.mentions = 0;
        }
        let note_phone = render(&mut note_app, 36, 23);
        assert!(
            note_phone
                .lines()
                .last()
                .unwrap()
                .contains("Open matrix-rat in one tab only"),
            "{note_phone}"
        );

        // Command palette entry: browser-only and only when Offer is active.
        assert!(!Action::ApplyUpdate.available_on(Platform::Terminal));
        assert!(Action::ApplyUpdate.available_on(Platform::Browser));

        let mut term = App::demo();
        term.set_platform(Platform::Terminal);
        term.set_update_banner(UpdateBanner::Offer);
        term.perform(Action::OpenPalette);
        let Some(Modal::Palette(term_pal)) = &term.modal else {
            panic!("palette should open");
        };
        assert!(
            !term_pal
                .entries
                .iter()
                .any(|e| matches!(e.target, Target::Action(Action::ApplyUpdate)))
        );

        let mut web_idle = App::demo();
        web_idle.set_platform(Platform::Browser);
        web_idle.perform(Action::OpenPalette);
        let Some(Modal::Palette(idle_pal)) = &web_idle.modal else {
            panic!("palette should open");
        };
        assert!(
            !idle_pal
                .entries
                .iter()
                .any(|e| matches!(e.target, Target::Action(Action::ApplyUpdate)))
        );

        let mut web_offer = App::demo();
        web_offer.set_platform(Platform::Browser);
        web_offer.set_update_banner(UpdateBanner::Offer);
        web_offer.perform(Action::OpenPalette);
        for c in "reload".chars() {
            web_offer.on_event(key(KeyCode::Char(c)));
        }
        let Some(Modal::Palette(pal)) = &web_offer.modal else {
            panic!("palette should be open");
        };
        assert_eq!(
            pal.selected_entry().map(|e| (&e.title, e.target.clone())),
            Some((
                &"Reload for new build".to_owned(),
                Target::Action(Action::ApplyUpdate)
            ))
        );
        let _ = web_offer.take_os_requests();
        web_offer.on_event(key(KeyCode::Enter));
        assert_eq!(web_offer.take_os_requests(), vec![OsRequest::ApplyUpdate]);
    }

    #[test]
    fn login_popup_shows_paste_text_in_browser_password_modes_only() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::{ReauthKind, ReauthTarget};
        use crate::modal::{LoginForm, Modal};
        use crate::platform::Platform;
        use crate::ui::hit::HitId;

        let reauth_target = |kind| ReauthTarget {
            homeserver: "https://matrix.example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind,
            client_id: None,
        };

        // Terminal (full + password reauth), browser busy, browser OAuth reauth: NO Paste text.
        for (platform, form) in [
            (Platform::Terminal, LoginForm::new(None)),
            (
                Platform::Terminal,
                LoginForm::reauth(reauth_target(ReauthKind::Password), "Expired".into()),
            ),
            (
                Platform::Browser,
                LoginForm {
                    busy: Some("Signing in…".into()),
                    ..LoginForm::new(None)
                },
            ),
            (
                Platform::Browser,
                LoginForm::reauth(reauth_target(ReauthKind::Browser), "Expired".into()),
            ),
        ] {
            for (width, height) in [(100u16, 30u16), (41, 23)] {
                let mut app = App::demo();
                app.set_platform(platform);
                app.modal = Some(Modal::Login(form.clone()));
                let screen = render(&mut app, width, height);
                assert!(
                    !screen.contains("Paste text"),
                    "must not show Paste text for {platform:?} at {width}x{height}:\n{screen}"
                );
                assert!(app.hits.rect_of(HitId::PasteText).is_none());
            }
        }

        // Browser full login (wide + narrow) and password reauth (wide + narrow): show Paste text.
        let mut wide_login = App::demo();
        wide_login.set_platform(Platform::Browser);
        wide_login.modal = Some(Modal::Login(LoginForm::new(None)));
        let wide_screen = render(&mut wide_login, 100, 30);
        assert!(wide_screen.contains("Paste text"), "{wide_screen}");
        let paste_rect = wide_login
            .hits
            .rect_of(HitId::PasteText)
            .expect("Paste text hit in browser login");
        assert!(!wide_login.is_text_hit(paste_rect.x, paste_rect.y));
        insta::assert_snapshot!("browser_login_wide", wide_screen);

        // Clicking Paste text while focus sits on Log in button focuses Password first and pastes there.
        if let Some(Modal::Login(form)) = &mut wide_login.modal {
            form.focus_slot(LoginForm::PASSWORD_BUTTON);
        }
        assert!(wide_login.text_focus().is_none());
        let _ = wide_login.take_os_requests();
        wide_login.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: paste_rect.x + 1,
            row: paste_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let reqs = wide_login.take_os_requests();
        let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
            panic!("expected single ReadClipboard request, got {reqs:?}");
        };
        assert!(matches!(
            &wide_login.modal,
            Some(Modal::Login(form)) if form.focus == 2
        ));
        wide_login.on_clipboard_paste(id, "hunter2".into());
        assert_eq!(wide_login.text_focus().unwrap().text(), "hunter2");

        // Clicking Paste text while Username (slot 1) is focused pastes into Username.
        if let Some(Modal::Login(form)) = &mut wide_login.modal {
            form.focus_slot(1);
        }
        wide_login.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: paste_rect.x + 1,
            row: paste_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let reqs = wide_login.take_os_requests();
        let &[crate::app::OsRequest::ReadClipboard { id: id_user }] = reqs.as_slice() else {
            panic!("expected single ReadClipboard request, got {reqs:?}");
        };
        wide_login.on_clipboard_paste(id_user, "alice".into());
        assert_eq!(wide_login.text_focus().unwrap().text(), "alice");

        // Browser password reauth wide + narrow.
        let mut reauth = App::demo();
        reauth.set_platform(Platform::Browser);
        reauth.modal = Some(Modal::Login(LoginForm::reauth(
            reauth_target(ReauthKind::Password),
            "Your session expired.".into(),
        )));
        let reauth_wide = render(&mut reauth, 100, 30);
        assert!(reauth_wide.contains("Paste text"), "{reauth_wide}");
        assert!(reauth.hits.rect_of(HitId::PasteText).is_some());
        insta::assert_snapshot!("browser_reauth_password_wide", reauth_wide);

        reauth.set_key_bar(true);
        let reauth_narrow = render(&mut reauth, 41, 23);
        assert!(reauth_narrow.contains("Paste text"), "{reauth_narrow}");
        assert!(reauth.hits.rect_of(HitId::PasteText).is_some());
    }

    #[test]
    fn verify_setup_popup_shows_paste_text_in_browser_only() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::lineedit::LineEdit;
        use crate::modal::Modal;
        use crate::platform::Platform;
        use crate::ui::hit::HitId;
        use crate::verify::VerifyPopup;

        let make_setup = || {
            let mut popup = VerifyPopup::set_up();
            popup.password = Some(LineEdit::secret());
            popup
        };

        // Terminal SetUp: NO Paste text.
        let mut term = App::demo();
        term.set_platform(Platform::Terminal);
        term.modal = Some(Modal::Verify(make_setup()));
        let term_screen = render(&mut term, 100, 30);
        assert!(!term_screen.contains("Paste text"), "{term_screen}");
        assert!(term.hits.rect_of(HitId::PasteText).is_none());

        // Browser setting_up (busy) or without password: NO Paste text.
        let mut busy = App::demo();
        busy.set_platform(Platform::Browser);
        busy.verify.setting_up = true;
        busy.modal = Some(Modal::Verify(make_setup()));
        let busy_screen = render(&mut busy, 100, 30);
        assert!(!busy_screen.contains("Paste text"), "{busy_screen}");
        assert!(busy.hits.rect_of(HitId::PasteText).is_none());

        // Browser SetUp with password (wide + narrow): shows Paste text.
        let mut wide = App::demo();
        wide.set_platform(Platform::Browser);
        wide.modal = Some(Modal::Verify(make_setup()));
        let wide_screen = render(&mut wide, 100, 30);
        assert!(wide_screen.contains("Paste text"), "{wide_screen}");
        let paste_rect = wide
            .hits
            .rect_of(HitId::PasteText)
            .expect("Paste text hit in browser Verify SetUp");
        assert!(!wide.is_text_hit(paste_rect.x, paste_rect.y));
        insta::assert_snapshot!("browser_verify_setup_wide", wide_screen);

        // Clicking Paste text while focus sits on a button focuses Password and pastes.
        assert!(wide.text_focus().is_none());
        let _ = wide.take_os_requests();
        wide.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: paste_rect.x + 1,
            row: paste_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let reqs = wide.take_os_requests();
        let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
            panic!("expected single ReadClipboard request, got {reqs:?}");
        };
        wide.on_clipboard_paste(id, "setup-secret".into());
        assert_eq!(wide.text_focus().unwrap().text(), "setup-secret");

        let mut narrow = App::demo();
        narrow.set_platform(Platform::Browser);
        narrow.set_key_bar(true);
        narrow.modal = Some(Modal::Verify(make_setup()));
        let narrow_screen = render(&mut narrow, 41, 23);
        assert!(narrow_screen.contains("Paste text"), "{narrow_screen}");
        assert!(narrow.hits.rect_of(HitId::PasteText).is_some());
        insta::assert_snapshot!("browser_verify_setup_narrow", narrow_screen);
    }

    #[test]
    fn sessions_sign_out_popup_shows_paste_text_in_browser_password_mode_only() {
        use crate::devices::{Rename, SessionStage, SessionsPopup, SignOut};
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::lineedit::LineEdit;
        use crate::modal::Modal;
        use crate::platform::Platform;
        use crate::ui::hit::HitId;

        let sign_out_modal = |typing: bool, with_pw: bool| {
            Modal::Sessions(Box::new(SessionsPopup {
                stage: SessionStage::SignOut(SignOut {
                    device_id: "DEV1".into(),
                    label: "Phone".into(),
                    request: (!typing).then_some(1),
                    web: None,
                    password: with_pw.then(LineEdit::secret),
                    on_confirm: true,
                    error: None,
                }),
                ..SessionsPopup::default()
            }))
        };

        // Terminal, browser Rename, browser SignOut without password, browser SignOut busy: NO Paste text.
        for (platform, modal) in [
            (Platform::Terminal, sign_out_modal(true, true)),
            (Platform::Browser, sign_out_modal(true, false)),
            (Platform::Browser, sign_out_modal(false, true)),
            (
                Platform::Browser,
                Modal::Sessions(Box::new(SessionsPopup {
                    stage: SessionStage::Rename(Rename {
                        device_id: "DEV1".into(),
                        name: LineEdit::from("Phone"),
                        request: None,
                        error: None,
                    }),
                    ..SessionsPopup::default()
                })),
            ),
        ] {
            let mut app = App::demo();
            app.set_platform(platform);
            app.modal = Some(modal);
            let screen = render(&mut app, 100, 30);
            assert!(!screen.contains("Paste text"), "{platform:?}:\n{screen}");
            assert!(app.hits.rect_of(HitId::PasteText).is_none());
        }

        // Browser SignOut typing password: wide & narrow show Paste text and paste into password.
        let mut wide = App::demo();
        wide.set_platform(Platform::Browser);
        wide.modal = Some(sign_out_modal(true, true));
        let wide_screen = render(&mut wide, 100, 30);
        assert!(wide_screen.contains("Paste text"), "{wide_screen}");
        let paste_rect = wide
            .hits
            .rect_of(HitId::PasteText)
            .expect("Paste text hit in browser SignOut");
        assert!(!wide.is_text_hit(paste_rect.x, paste_rect.y));
        insta::assert_snapshot!("browser_sessions_sign_out_wide", wide_screen);

        let _ = wide.take_os_requests();
        wide.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: paste_rect.x + 1,
            row: paste_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let reqs = wide.take_os_requests();
        let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
            panic!("expected single ReadClipboard request, got {reqs:?}");
        };
        wide.on_clipboard_paste(id, "signout-pw".into());
        assert_eq!(wide.text_focus().unwrap().text(), "signout-pw");

        let mut narrow = App::demo();
        narrow.set_platform(Platform::Browser);
        narrow.set_key_bar(true);
        narrow.modal = Some(sign_out_modal(true, true));
        let narrow_screen = render(&mut narrow, 41, 23);
        assert!(narrow_screen.contains("Paste text"), "{narrow_screen}");
        assert!(narrow.hits.rect_of(HitId::PasteText).is_some());
        insta::assert_snapshot!("browser_sessions_sign_out_narrow", narrow_screen);
    }

    #[test]
    fn phone_keybar_32b_margins_degradation_and_terminal_untouched() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::keybar::BarKey;
        use crate::platform::Platform;
        use crate::theme::Role;
        use crate::ui::hit::HitId;

        let click = |app: &mut App, col: u16, row: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };

        // 1. Inert top_margin & bot_margin rows on 41x23 chat: blank Role::Text, HitId::Overlay
        //    across every column, and tapping them never changes focus, composer, or triggers Send.
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        app.composer.set_text("Draft");
        app.focus = Pane::Timeline;
        let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
        term.draw(|frame| super::draw(frame, &mut app)).unwrap();

        let esc_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let comp_r = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
        assert_eq!(esc_r.height, 3);
        let top_margin_y = esc_r.y - 1;
        let bot_margin_y = esc_r.bottom();
        assert_eq!(bot_margin_y + 1, comp_r.y);
        assert_eq!(send_r.width, 6);

        let text_bg = app.theme.style(Role::Text).bg;
        for y in [top_margin_y, bot_margin_y] {
            for x in 0..41u16 {
                let cell = &term.backend().buffer()[(x, y)];
                assert_eq!(cell.symbol(), " ", "margin cell ({x},{y}) must be blank");
                assert_eq!(
                    Some(cell.bg),
                    text_bg,
                    "margin cell ({x},{y}) must use Role::Text bg"
                );
                assert_eq!(
                    app.hits.at(x, y),
                    Some(HitId::Overlay),
                    "margin cell ({x},{y}) must be inert HitId::Overlay"
                );
            }
        }
        // Tapping top_margin above Timeline/KeyBar or bot_margin above Composer/Send does nothing.
        click(&mut app, 20, top_margin_y);
        click(&mut app, send_r.x + 2, bot_margin_y);
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.composer.text(), "Draft");

        // 2. Completion popup anchors above top_margin (never covering top_margin or keybar).
        let mut comp_app = App::demo();
        comp_app.set_platform(Platform::Browser);
        comp_app.set_key_bar(true);
        comp_app.on_event(InputEvent::Edit {
            text: "@al".into(),
            cursor: 3,
        });
        let _ = render(&mut comp_app, 41, 23);
        let esc_r = comp_app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let top_margin_y = esc_r.y - 1;
        assert_eq!(comp_app.hits.at(10, top_margin_y), Some(HitId::Overlay));
        assert!(
            matches!(
                comp_app.hits.at(5, top_margin_y - 2),
                Some(HitId::Complete(_))
            ),
            "completion popup should sit cleanly above top_margin"
        );

        // 3. Vertical degradation cascade in chat: (1,3,1) -> (0,3,1) -> (0,3,0) -> (0,1,0) -> bottom.
        let mut deg = App::demo();
        deg.set_platform(Platform::Browser);
        deg.set_key_bar(true);
        // With composer_h = 3 and status_h = 1 (main_h = screen_h - 1):
        // main_h=13 (screen_h=14): composer(3) + FULL(5) + 5 = 13 -> FULL (1,3,1)
        assert_eq!(
            super::select_chat_keybar_band(&deg, true, 41, 13, true, 3, false, 0),
            Some(super::KeybarBand::FULL)
        );
        // main_h=12 (screen_h=13): composer(3) + NO_TOP(4) + 5 = 12 -> NO_TOP (0,3,1)
        assert_eq!(
            super::select_chat_keybar_band(&deg, true, 41, 12, true, 3, false, 0),
            Some(super::KeybarBand::NO_TOP)
        );
        // main_h=11 (screen_h=12): composer(3) + TALL_ONLY(3) + 5 = 11 -> TALL_ONLY (0,3,0)
        assert_eq!(
            super::select_chat_keybar_band(&deg, true, 41, 11, true, 3, false, 0),
            Some(super::KeybarBand::TALL_ONLY)
        );
        // main_h=10 (screen_h=11): composer(3) + COMPACT(1) = 4 < 10 -> COMPACT (0,1,0)
        assert_eq!(
            super::select_chat_keybar_band(&deg, true, 41, 10, true, 3, false, 0),
            Some(super::KeybarBand::COMPACT)
        );
        // main_h=4 (screen_h=5): composer(3) + 1 = 4 (not < 4) -> None (bottom fallback)
        assert_eq!(
            super::select_chat_keybar_band(&deg, true, 41, 4, true, 3, false, 0),
            None
        );
        // Verify rendered keybar height & margins follow each step on screen.
        let _ = render(&mut deg, 41, 14);
        let r14 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let c14 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!((r14.height, c14.y - r14.bottom()), (3, 1));
        assert_eq!(deg.hits.at(10, r14.y - 1), Some(HitId::Overlay));

        let _ = render(&mut deg, 41, 13);
        let r13 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let c13 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!((r13.height, c13.y - r13.bottom()), (3, 1));
        // Row above keybar is timeline bottom border, not Overlay margin.
        assert_ne!(deg.hits.at(10, r13.y - 1), Some(HitId::Overlay));

        let _ = render(&mut deg, 41, 12);
        let r12 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let c12 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!((r12.height, c12.y - r12.bottom()), (3, 0));

        let _ = render(&mut deg, 41, 11);
        let r11 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        let c11 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!((r11.height, c11.y - r11.bottom()), (1, 0));

        // 4. Composer-less views: (1, 3, 0) at height >= status_h + 10, (0, 1, 0) when shorter.
        let mut rooms_app = App::demo();
        rooms_app.set_platform(Platform::Browser);
        rooms_app.set_key_bar(true);
        rooms_app.focus = Pane::Sidebar;
        let _ = render(&mut rooms_app, 41, 23);
        let rk23 = rooms_app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        assert_eq!(rk23.height, 3);
        assert_eq!(rk23.bottom(), 22);
        assert_eq!(rooms_app.hits.at(10, rk23.y - 1), Some(HitId::Overlay));

        let _ = render(&mut rooms_app, 41, 10);
        let rk10 = rooms_app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        assert_eq!(rk10.height, 1);
        assert_eq!(rk10.bottom(), 9);

        // 5. Terminal (key_bar == false) is untouched: no KeyBar, no ComposerSend, full composer width.
        let mut terminal_app = App::demo();
        terminal_app.set_platform(Platform::Terminal);
        assert!(!terminal_app.key_bar);
        let _ = render(&mut terminal_app, 41, 23);
        assert!(
            terminal_app
                .hits
                .rect_of(HitId::KeyBar(BarKey::Esc))
                .is_none()
        );
        assert!(terminal_app.hits.rect_of(HitId::ComposerSend).is_none());
        assert_eq!(
            terminal_app
                .hits
                .rect_of(HitId::Pane(Pane::Composer))
                .unwrap()
                .width,
            41
        );
    }

    #[test]
    fn browser_bars_phone_monitor_interactions_and_snapshots() {
        use std::time::Duration;

        use crate::app::{AudioView, OsRequest, UpdateBanner};
        use crate::audio::record::RecordControl;
        use crate::audio::{Control, PlayerEvent, PlayerUpdate, Reported};
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use crate::matrix::SyncStatus;
        use crate::modal::{Modal, Setting, SettingsMenu};
        use crate::model::{Message, Room, RoomKind, SendState};
        use crate::platform::Platform;
        use crate::ui::hit::{Button, HitId};

        let click = |app: &mut App, col: u16, row: u16| {
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let click_hit = |app: &mut App, hit: HitId| {
            let rect = app
                .hits
                .rect_of(hit)
                .unwrap_or_else(|| panic!("missing hit {hit:?}"));
            click(app, rect.x, rect.y);
        };

        // 1. Phone layout (36, 41, 60 wide): centered activity items, no sync dot or F-keys,
        //    "‹ Rooms" at top, blank 1-row bar when synced and idle.
        let mut phone = App::demo();
        phone.set_platform(Platform::Browser);
        phone.set_key_bar(true);
        phone.sync = Some(SyncStatus::Synced);
        // Add a second mentioned room and an uploading message.
        let mut ops = Room::new("ops", "ops", RoomKind::Room);
        ops.unread = 2;
        ops.mention = true;
        ops.mentions = 1;
        ops.messages.push(Message {
            id: "up-1".into(),
            sender: "you".into(),
            own: true,
            state: SendState::Sending,
            upload: Some((40, 100)),
            ..Message::default()
        });
        phone.rooms.push(ops);
        // A voice message plays in the page, 12 s into its 45 (as its element said).
        let sound = phone.play_test_sound_in_browser(
            true,
            Duration::from_secs(12),
            Duration::from_secs(45),
        );
        let _rec_rx = phone.start_test_recording(Duration::from_secs(7));

        for width in [36u16, 41, 60] {
            phone.sidebar.hidden = width >= 60;
            let view = render(&mut phone, width, 23);
            let lines: Vec<&str> = view.lines().collect();
            let top_line = lines[0];
            let bot_line = lines[lines.len() - 1];
            assert!(
                top_line.contains("‹ Rooms") && !top_line.contains("☰ Rooms"),
                "top at {width}:\n{view}"
            );
            assert!(
                !bot_line.contains("demo data")
                    && !bot_line.contains("synced")
                    && !bot_line.contains("Ctrl-P")
                    && !bot_line.contains("F1")
                    && !bot_line.contains("F2")
                    && !bot_line.contains("F3")
                    && !bot_line.contains("☰"),
                "bot at {width}:\n{view}"
            );
            assert!(
                bot_line.contains("● 0:07") && bot_line.contains("▶ 0:12"),
                "active recording + playback at {width}:\n{view}"
            );
            if width >= 41 {
                assert!(
                    bot_line.contains("⬆ 40%") && bot_line.contains("@2"),
                    "upload + mentions at {width}:\n{view}"
                );
            }
            insta::assert_snapshot!(format!("browser_phone_active_{width}"), view);
        }

        // Phone offline + centered update banner + blank synced row keeps height 1.
        let mut phone_off = App::demo();
        phone_off.set_platform(Platform::Browser);
        phone_off.set_key_bar(true);
        phone_off.sync = Some(SyncStatus::Offline);
        let off_view = render(&mut phone_off, 41, 23);
        let off_bot = off_view.lines().last().unwrap();
        assert!(off_bot.contains("offline") && !off_bot.contains('○'));
        insta::assert_snapshot!("browser_phone_offline_41", off_view);

        phone_off.set_update_banner(UpdateBanner::Offer);
        let upd_view = render(&mut phone_off, 41, 23);
        assert!(
            upd_view
                .lines()
                .last()
                .unwrap()
                .contains("Update available")
        );
        assert!(upd_view.lines().last().unwrap().contains("Reload"));
        insta::assert_snapshot!("browser_phone_update_41", upd_view);

        // Idle synced phone: blank 1-row bottom bar.
        let mut phone_idle = App::demo();
        phone_idle.set_platform(Platform::Browser);
        phone_idle.set_key_bar(true);
        phone_idle.sync = Some(SyncStatus::Synced);
        for room in &mut phone_idle.rooms {
            room.mention = false;
            room.mentions = 0;
        }
        let idle_view = render(&mut phone_idle, 41, 23);
        assert_eq!(super::status::height(&phone_idle, 41, 23), 1);
        assert_eq!(
            idle_view.lines().last().unwrap().trim_matches(['"', ' ']),
            ""
        );

        // 2. Monitor layout (100 and 140 wide): idle synced has blank left + 4 fixed right buttons;
        //    active shows long forms and shortens cleanly as items accumulate.
        let mut mon_idle = App::demo();
        mon_idle.set_platform(Platform::Browser);
        mon_idle.sync = Some(SyncStatus::Synced);
        for room in &mut mon_idle.rooms {
            room.mention = false;
            room.mentions = 0;
        }
        for width in [100u16, 140] {
            let v = render(&mut mon_idle, width, 30);
            let bot = v.lines().last().unwrap();
            assert!(
                bot.contains("Ctrl-P commands")
                    && bot.contains("F1 help")
                    && bot.contains("F2 settings")
                    && bot.contains("F3 rat-dark"),
                "right buttons at {width}:\n{v}"
            );
            assert!(
                !bot.contains("● synced")
                    && !bot.contains("demo data")
                    && !bot.contains("Enter send"),
                "monitor idle left must be blank at {width}:\n{v}"
            );
            insta::assert_snapshot!(format!("browser_monitor_idle_{width}"), v);
        }

        let mut mon_active = phone;
        mon_active.sidebar.hidden = false;
        mon_active.set_key_bar(false);
        let mut mon_rec_rx = mon_active.start_test_recording(Duration::from_secs(7));
        let v140 = render(&mut mon_active, 140, 30);
        let bot140 = v140.lines().last().unwrap();
        assert!(bot140.contains("@2 in 2 rooms") && bot140.contains("▶ voice 0:12 / 0:45"));
        assert!(bot140.contains("● 0:07") && bot140.contains("⬆ 40%"));
        // Monitor uses the same urgency order as phone: recording, playback, upload, mentions.
        let p_rec = bot140.find("● 0:07").unwrap();
        let p_play = bot140.find("▶ voice 0:12 / 0:45").unwrap();
        let p_up = bot140.find("⬆ 40%").unwrap();
        let p_men = bot140.find("@2 in 2 rooms").unwrap();
        assert!(
            p_rec < p_play && p_play < p_up && p_up < p_men,
            "monitor order mismatch: {bot140}"
        );
        insta::assert_snapshot!("browser_monitor_active_140", v140);

        let v100 = render(&mut mon_active, 100, 30);
        let bot100 = v100.lines().last().unwrap();
        assert!(bot100.contains("Ctrl-P commands") && bot100.contains("F3 rat-dark"));
        assert!(bot100.contains("● 0:07") && bot100.contains("⬆ 40%"));
        insta::assert_snapshot!("browser_monitor_active_100", v100);

        // 2b. Phone & monitor hit-target expansion: min 5 cells, centred, no overlap, row-clamped.
        let mut hit_app = App::demo();
        hit_app.set_platform(Platform::Browser);
        hit_app.set_key_bar(true);
        hit_app.sync = Some(SyncStatus::Synced);
        let mut ops_hit = Room::new("ops", "ops", RoomKind::Room);
        ops_hit.unread = 1;
        ops_hit.mention = true;
        ops_hit.mentions = 1;
        hit_app.rooms.push(ops_hit);
        let solo_view = render(&mut hit_app, 41, 23);
        let solo_bot = solo_view.lines().last().unwrap().trim_matches('"');
        let at_col = solo_bot.find("@2").expect("@2 on phone bottom row") as u16;
        let solo_rect = hit_app
            .hits
            .rect_of(HitId::StatusMentions)
            .expect("StatusMentions hit rect");
        assert!(
            solo_rect.width >= 5,
            "solo @2 hit rect too narrow: {solo_rect:?}"
        );
        // Centred on [at_col, at_col + 2): includes 2 cells right of "@2"'s text.
        assert_eq!(solo_rect.x + solo_rect.width / 2, at_col + 1);
        assert_eq!(
            hit_app.hits.at(at_col + 3, 22),
            Some(HitId::StatusMentions),
            "2 cells right of @2 text must hit StatusMentions (rect={solo_rect:?}, at_col={at_col})"
        );

        // Two adjacent short items on phone (`@2` and `1 due`): non-overlapping hit rects.
        hit_app
            .bookmarks
            .store
            .add(crate::saved::SavedItem {
                room_id: "rust".into(),
                event_id: "$e1".into(),
                thread: None,
                saved_at: 0,
                remind_at: Some(0),
                done: false,
            })
            .unwrap();
        let _ = render(&mut hit_app, 41, 23);
        let men_rect = hit_app
            .hits
            .rect_of(HitId::StatusMentions)
            .expect("mentions hit rect");
        let rem_rect = hit_app
            .hits
            .rect_of(HitId::ReminderDue)
            .expect("reminder hit rect");
        assert!(men_rect.width >= 5 && rem_rect.width >= 5);
        assert!(
            men_rect.right() <= rem_rect.x,
            "adjacent hit rects must not overlap: {men_rect:?} vs {rem_rect:?}"
        );

        // Item flush with left row edge on monitor stays clamped to row bounds (x = 0) and
        // never intrudes on the right-hand buttons.
        let mut edge_mon = App::demo();
        edge_mon.set_platform(Platform::Browser);
        edge_mon.sync = Some(SyncStatus::Synced);
        let _ = render(&mut edge_mon, 100, 30);
        let mon_men = edge_mon
            .hits
            .rect_of(HitId::StatusMentions)
            .expect("monitor mentions hit rect");
        let mon_pal = edge_mon
            .hits
            .rect_of(HitId::Button(Button::Palette))
            .expect("monitor palette hit rect");
        assert_eq!(mon_men.x, 0, "first monitor item clamps cleanly at x=0");
        assert!(mon_men.right() <= mon_pal.x);

        // Monitor offline / connecting.
        mon_idle.sync = Some(SyncStatus::Offline);
        assert!(
            render(&mut mon_idle, 100, 30)
                .lines()
                .last()
                .unwrap()
                .contains("○ offline")
        );
        mon_idle.sync = Some(SyncStatus::Connecting);
        assert!(
            render(&mut mon_idle, 100, 30)
                .lines()
                .last()
                .unwrap()
                .contains("◌ connecting…")
        );

        // 3. Click/tap interactions: StatusPlayback, StatusRecording, StatusUpload,
        //    StatusMentions cycling, ‹ Rooms, and Button::Palette.
        let _ = render(&mut mon_active, 140, 30);
        let _ = mon_active.take_os_requests();
        click_hit(&mut mon_active, HitId::StatusPlayback);
        // The tap goes to the page's element (through the sound's control channel), which
        // then says it paused.
        assert_eq!(
            mon_active.take_os_requests(),
            [OsRequest::AudioControl {
                id: sound,
                control: Control::TogglePause,
            }]
        );
        mon_active.on_audio(PlayerUpdate {
            id: sound,
            event: PlayerEvent::State(Reported {
                position: Some(Duration::from_secs(12)),
                paused: true,
                length: Some(Duration::from_secs(45)),
            }),
        });
        assert_eq!(
            mon_active.playback_bar().unwrap().view,
            AudioView::Playing {
                position: Duration::from_secs(12),
                length: Some(Duration::from_secs(45)),
                paused: true,
            }
        );
        assert!(
            render(&mut mon_active, 140, 30)
                .lines()
                .last()
                .unwrap()
                .contains("‖ voice 0:12 / 0:45")
        );
        click_hit(&mut mon_active, HitId::StatusRecording);
        assert_eq!(mon_rec_rx.try_recv().ok(), Some(RecordControl::Stop));

        // StatusUpload jumps to the uploading room (`ops`).
        let ops_idx = mon_active.rooms.iter().position(|r| r.id == "ops").unwrap();
        assert_ne!(mon_active.open_index(), Some(ops_idx));
        click_hit(&mut mon_active, HitId::StatusUpload);
        assert_eq!(mon_active.open_index(), Some(ops_idx));

        // StatusMentions cycles through multiple mentioned rooms even if server restores counts.
        let mut cyc = App::demo();
        cyc.set_platform(Platform::Browser);
        cyc.set_key_bar(true);
        let mut ops2 = Room::new("ops", "ops", RoomKind::Room);
        ops2.unread = 1;
        ops2.mention = true;
        ops2.mentions = 2;
        cyc.rooms.push(ops2);
        let design_idx = cyc.rooms.iter().position(|r| r.id == "design").unwrap();
        let ops2_idx = cyc.rooms.iter().position(|r| r.id == "ops").unwrap();
        let _ = render(&mut cyc, 41, 23);
        click_hit(&mut cyc, HitId::StatusMentions);
        assert_eq!(cyc.open_index(), Some(design_idx));
        // Simulate server re-sending stale mention count on design while still open.
        cyc.rooms[design_idx].mention = true;
        cyc.rooms[design_idx].mentions = 1;
        let _ = render(&mut cyc, 41, 23);
        click_hit(&mut cyc, HitId::StatusMentions);
        assert_eq!(cyc.open_index(), Some(ops2_idx));

        // ‹ Rooms opens room list, Button::Palette opens Command palette.
        click_hit(&mut cyc, HitId::Do(Action::CloseChat));
        assert!(cyc.open_index().is_none());
        assert_eq!(cyc.focus, Pane::Sidebar);

        let _ = render(&mut mon_idle, 100, 30);
        click_hit(&mut mon_idle, HitId::Button(Button::Palette));
        assert!(matches!(mon_idle.modal, Some(Modal::Palette(_))));

        // 4. Browser Settings "Connection" row: all 6 states, read-only, absent on Terminal.
        let mut set_app = App::demo();
        set_app.set_platform(Platform::Browser);
        set_app.modal = Some(Modal::Settings(SettingsMenu::select_on(
            Setting::Connection,
            false,
            Platform::Browser,
        )));
        for (sync, expected) in [
            (None, "● demo data"),
            (Some(SyncStatus::Synced), "● synced"),
            (Some(SyncStatus::Connecting), "◌ connecting…"),
            (Some(SyncStatus::NoAnswer), "○ no answer"),
            (Some(SyncStatus::Offline), "○ offline"),
            (Some(SyncStatus::Stopped), "○ stopped"),
            (Some(SyncStatus::Error("err".into())), "✕ sync error"),
        ] {
            set_app.sync = sync;
            let screen = render(&mut set_app, 90, 50);
            assert!(
                screen.contains("Connection") && screen.contains(expected),
                "missing {expected} in:\n{screen}"
            );
        }
        set_app.sync = Some(SyncStatus::Synced);
        insta::assert_snapshot!("browser_settings_connection", render(&mut set_app, 90, 44));

        // Terminal keeps its original status bar and rooms bar untouched.
        let mut term = App::demo();
        term.set_platform(Platform::Terminal);
        let term_view = render(&mut term, 100, 30);
        let term_bot = term_view.lines().last().unwrap();
        assert!(
            term_bot.contains("● demo data")
                && term_bot.contains("Ctrl-P palette")
                && !term_bot.contains("Ctrl-P commands"),
            "{term_view}"
        );
    }

    #[test]
    fn emoji_picker_responsive_recent_categories_and_touch_snapshots() {
        use super::hit::HitId;
        use crate::action::Action;
        use crate::emoji::EmojiCategory;
        use crate::input::{
            InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use crate::modal::Modal;
        use crate::platform::Platform;
        use crate::storage::{Key, MemStorage, Storage};

        let storage = MemStorage::default();
        let make_app = |storage: &MemStorage, platform: Platform, touch: bool, seed: bool| {
            let mut app = App::new_in_scheme(
                &crate::config::Config::default(),
                Box::new(storage.clone()),
                Box::new(crate::probes::NothingHere),
                None,
                crate::theme::ColorScheme::Dark,
            );
            app.set_platform(platform);
            app.set_saved_stored(true);
            app.user_id = Some("@alice:example.org".into());
            app.recent_emoji = crate::emoji::RecentEmoji::for_owner("@alice:example.org");
            app.coarse_pointer = touch;
            if touch {
                app.set_key_bar(true);
            }
            if seed {
                app.recent_emoji.record_unicode("🐙");
                app.recent_emoji.record_unicode("🥳");
                app.recent_emoji.record_unicode("🚀");
            }
            app
        };

        // 1. Reaction flow across 80x24, 120x40, 200x60: `r` opens standalone Quick-React
        //    Pill; `+` morphs into the Option A sectioned picker.
        let mut react_app = make_app(&storage, Platform::Terminal, false, true);
        react_app.perform(Action::Focus(Pane::Timeline));
        react_app.timeline.selected = Some(0);
        react_app.perform(Action::React);
        assert!(matches!(react_app.modal, Some(Modal::QuickReact(_))));
        let qr80 = render(&mut react_app, 80, 24);
        assert!(qr80.contains("╭") && qr80.contains("│ + │"), "{qr80}");
        react_app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyModifiers::NONE,
        )));
        assert!(matches!(react_app.modal, Some(Modal::Emoji(_))));
        let s80 = render(&mut react_app, 80, 24);
        assert!(s80.contains("Esc close"), "hint line kept at 80x24:\n{s80}");
        insta::assert_snapshot!("emoji_picker_react_80x24", s80);
        let s120 = render(&mut react_app, 120, 40);
        insta::assert_snapshot!("emoji_picker_react_120x40", s120);
        let s200 = render(&mut react_app, 200, 60);
        insta::assert_snapshot!("emoji_picker_react_200x60", s200);

        // Verify Alt-Right / click jumps to sections in reaction flow.
        react_app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Right,
            KeyModifiers::ALT,
        )));
        assert!(matches!(
            &react_app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
        ));
        let _ = render(&mut react_app, 80, 24);
        let animals_idx = EmojiCategory::ALL
            .iter()
            .position(|c| *c == EmojiCategory::AnimalsAndNature)
            .unwrap();
        let tab = react_app
            .hits
            .rect_of(HitId::EmojiCategory(animals_idx))
            .expect("Animals category tab hit rect");
        react_app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tab.x,
            row: tab.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(
            &react_app.modal,
            Some(Modal::Emoji(p)) if p.category == EmojiCategory::AnimalsAndNature
        ));

        // 2. Composer flow at 80x24 (RECENT section first, category bar, Enter inserts).
        let mut comp_app = make_app(&storage, Platform::Terminal, false, true);
        comp_app.perform(Action::OpenEmoji);
        assert!(matches!(
            &comp_app.modal,
            Some(Modal::Emoji(p)) if p.react_to.is_none() && p.recent_len() == 3
        ));
        let comp80 = render(&mut comp_app, 80, 24);
        insta::assert_snapshot!("emoji_picker_composer_80x24", comp80);

        // 3. Phone touch grid (41x23): larger 5x2 touch cells AND 2-row category tabs for
        //    both reaction and composer flows (TUI surface; browser uses native HTML overlay).
        let mut phone_react = make_app(&storage, Platform::Terminal, true, true);
        phone_react.perform(Action::Focus(Pane::Timeline));
        phone_react.timeline.selected = Some(0);
        phone_react.perform(Action::React);
        phone_react.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyModifiers::NONE,
        )));
        let p_react = render(&mut phone_react, 41, 23);
        let cell0 = phone_react
            .hits
            .rect_of(HitId::Emoji(0))
            .expect("emoji cell 0 hit rect on phone");
        assert_eq!(cell0.width, crate::modal::EMOJI_CELL_TOUCH);
        assert_eq!(cell0.height, crate::modal::EMOJI_ROW_HEIGHT_TOUCH);
        let cat0 = phone_react
            .hits
            .rect_of(HitId::EmojiCategory(0))
            .expect("category 0 tab hit rect on phone");
        assert!(cat0.width >= 3, "touch category tab width {}", cat0.width);
        assert_eq!(cat0.height, crate::modal::EMOJI_ROW_HEIGHT_TOUCH);
        insta::assert_snapshot!("emoji_picker_react_phone", p_react);

        let mut phone_comp = make_app(&storage, Platform::Terminal, true, true);
        phone_comp.perform(Action::OpenEmoji);
        let p_comp = render(&mut phone_comp, 41, 23);
        let c_cell0 = phone_comp
            .hits
            .rect_of(HitId::Emoji(0))
            .expect("composer emoji cell 0 hit rect on phone");
        assert_eq!(c_cell0.width, crate::modal::EMOJI_CELL_TOUCH);
        assert_eq!(c_cell0.height, crate::modal::EMOJI_ROW_HEIGHT_TOUCH);
        insta::assert_snapshot!("emoji_picker_composer_phone", p_comp);

        // 4. Narrow viewport (24x20): without Recent/Custom, all 9 Unicode tabs fit cleanly
        //    with zero overflow; with Recent seeded (10 tabs > 18 cols), bar scrolls to Flags.
        let mut narrow = make_app(&storage, Platform::Terminal, false, false);
        narrow.perform(Action::OpenEmoji);
        if let Some(Modal::Emoji(p)) = &mut narrow.modal {
            p.set_category(EmojiCategory::Flags);
        }
        let s24 = render(&mut narrow, 24, 20);
        let flags_idx = EmojiCategory::ALL
            .iter()
            .position(|c| *c == EmojiCategory::Flags)
            .unwrap();
        assert!(
            narrow
                .hits
                .rect_of(HitId::EmojiCategory(flags_idx))
                .is_some(),
            "Flags tab must remain visible at 24x20:\n{s24}"
        );
        assert!(
            !s24.contains('‹') && s24.contains('🏁'),
            "all 9 Unicode tabs fit cleanly at 24x20:\n{s24}"
        );
        insta::assert_snapshot!("emoji_picker_narrow_flags", s24);

        let mut narrow_overflow = make_app(&storage, Platform::Terminal, false, true);
        narrow_overflow.perform(Action::OpenEmoji);
        if let Some(Modal::Emoji(p)) = &mut narrow_overflow.modal {
            p.set_category(EmojiCategory::Flags);
        }
        let s24_overflow = render(&mut narrow_overflow, 24, 20);
        assert!(
            narrow_overflow
                .hits
                .rect_of(HitId::EmojiCategory(flags_idx))
                .is_some()
                && s24_overflow.contains('‹')
                && s24_overflow.contains('🏁'),
            "overflow bar must scroll Flags into view:\n{s24_overflow}"
        );

        // 5. Starting from empty storage, pressing Enter persists the picked emoji at the
        //    front of Key::RecentEmoji for the logged-in owner.
        let fresh_storage = MemStorage::default();
        assert!(!fresh_storage.exists(&Key::RecentEmoji));
        let mut fresh_app = make_app(&fresh_storage, Platform::Browser, true, false);
        fresh_app.perform(Action::OpenEmoji);
        let _ = render(&mut fresh_app, 41, 23);
        fresh_app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(fresh_storage.exists(&Key::RecentEmoji));
        let reloaded = crate::emoji::RecentEmoji::load(&fresh_storage, "@alice:example.org");
        assert_eq!(
            reloaded.entries().first(),
            Some(&crate::emoji::RecentEntry::Unicode {
                emoji: "😀".to_owned(),
            })
        );
        assert!(fresh_app.composer.text().contains('😀'));
    }

    #[test]
    fn emoji_popup_size_and_category_bar_table_tests() {
        use crate::emoji::EmojiCategory;
        use ratatui::layout::Rect;

        let cases = [
            ((80, 24), false, Some((48, 15))),
            ((60, 20), false, Some((48, 15))),
            ((120, 40), false, Some((55, 16))),
            ((200, 60), false, Some((55, 16))),
            ((100, 8), false, Some((55, 7))),
            ((20, 6), false, Some((18, 5))),
            ((13, 24), false, None),
            ((80, 3), false, None),
            ((10, 3), false, None),
            ((41, 23), true, Some((39, 22))),
            ((36, 24), true, Some((34, 23))),
            ((100, 8), true, Some((72, 7))),
            ((20, 6), true, Some((18, 5))),
            ((13, 20), true, None),
            ((41, 3), true, None),
        ];
        for ((w, h), touch, expected) in cases {
            assert_eq!(
                super::modal::emoji_popup_size(Rect::new(0, 0, w, h), touch),
                expected,
                "size {w}x{h} touch={touch}"
            );
            let mut app = App::demo();
            app.coarse_pointer = touch;
            app.perform(crate::action::Action::OpenEmoji);
            let _ = render(&mut app, w, h);
        }

        // Category bar layout always keeps the active tab visible and within `0..width`.
        let cats = &EmojiCategory::UNICODE;
        for (width, touch) in [
            (44u16, false),
            (22, false),
            (16, false),
            (35, true),
            (20, true),
        ] {
            for &active in cats {
                let (left, right, pills) =
                    super::modal::category_bar_layout(cats, active, width, touch);
                assert!(
                    pills.iter().any(|(c, _, _)| *c == active),
                    "active {active:?} missing at width={width} touch={touch}"
                );
                for &(_, x, w) in &pills {
                    assert!(
                        x + w <= width.saturating_sub(u16::from(right)),
                        "pill {x}+{w} overflows width={width} right={right}"
                    );
                    if left {
                        assert!(x >= 1, "left indicator overwritten at width={width}");
                    }
                }
            }
        }
    }

    #[test]
    fn popup_left_border_clears_wide_glyph_under_edge() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::layout::Rect;
        use ratatui::text::Line;

        let mut app = App::demo();
        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let rect = Rect::new(10, 2, 24, 6);
        terminal
            .draw(|frame| {
                let area = frame.area();
                // Place a 2-column wide glyph at x=9 (straddling columns 9 and 10, right
                // underneath the popup's left border at rect.x = 10).
                frame.render_widget(Line::from("👍"), Rect::new(9, 4, 2, 1));
                let _ = super::modal::popup(frame, &mut app, area, rect, "Test", "Esc close");
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(
            buf[(9, 4)].symbol(),
            " ",
            "wide glyph left of popup border must be blanked"
        );
        assert_eq!(
            buf[(10, 4)].symbol(),
            "│",
            "popup left border must remain intact"
        );
    }

    /// Help, the find bar and the completion list draw their own borders over the chat.
    #[test]
    fn help_find_and_completion_keep_their_left_border_beside_a_wide_glyph() {
        use super::hit::HitId;
        use crate::model::Message;

        let (width, height) = (120, 30);
        let drawn = |app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| super::draw(frame, app)).unwrap();
            terminal.backend().buffer().clone()
        };
        type Overlay = (&'static str, fn(&mut App));
        let overlays: [Overlay; 3] = [
            ("help", |app| app.perform(Action::ToggleHelp)),
            ("the find bar", |app| app.perform(Action::Search)),
            ("the completion list", |app| {
                for letter in "some words and :smi".chars() {
                    app.on_event(key(KeyCode::Char(letter)));
                }
            }),
        ];
        let mut wrong = Vec::new();
        for (name, open) in overlays {
            let mut beside = 0;
            // The glyphs of the chat begin on every second column: these, or the others.
            for before in ["", "x"] {
                let mut app = App::demo();
                app.sidebar.hidden = true;
                let room = app.active;
                app.rooms[room].messages = (0..40)
                    .map(|index| Message {
                        id: format!("m{index}"),
                        sender: "bob".into(),
                        time: "12:00".into(),
                        day: "Today".into(),
                        body: format!("{before}{}", "漢".repeat(50)),
                        ..Message::default()
                    })
                    .collect();
                let chat = drawn(&mut app);
                open(&mut app);
                let buffer = drawn(&mut app);
                let rect = app
                    .hits
                    .last_rect_of(HitId::Overlay)
                    .unwrap_or_else(|| panic!("{name} is not open"));
                for y in rect.y..rect.bottom() {
                    if crate::text::width(chat[(rect.x - 1, y)].symbol()) < 2 {
                        continue;
                    }
                    beside += 1;
                    let (left, border) = (&buffer[(rect.x - 1, y)], &buffer[(rect.x, y)]);
                    if left.symbol() != " " || !["╭", "│", "╰"].contains(&border.symbol()) {
                        wrong.push(format!(
                            "{name}, row {y}: {:?}, then {:?}",
                            left.symbol(),
                            border.symbol()
                        ));
                    }
                }
            }
            assert!(beside > 0, "no wide glyph stood beside {name}");
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn emoji_picker_big_screen_cap_and_category_labels() {
        use crate::emoji::EmojiCategory;
        use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};
        use crate::modal::{EMOJI_CELL, Modal};
        use crate::platform::Platform;
        use ratatui::layout::Rect;

        // Browser uses the native HTML `#emoji-overlay`; the 55x16 TUI cap applies to Terminal.
        for platform in [Platform::Terminal] {
            for (w, h) in [(210u16, 60u16), (151, 42)] {
                let mut app = App::demo();
                app.set_platform(platform);
                app.recent_emoji.record_unicode("🚀");
                app.emotes.catalog = EmoteCatalog {
                    packs: vec![EmotePack {
                        id: "p".into(),
                        name: "Pack".into(),
                        emojis: vec![CustomEmoji {
                            shortcode: "rat".into(),
                            url: "mxc://example.org/rat".into(),
                            body: None,
                            pack_name: "Pack".into(),
                        }],
                        stickers: Vec::new(),
                        ..EmotePack::default()
                    }],
                };
                app.perform(Action::OpenEmoji);
                let _ = render(&mut app, w, h);
                let Some(Modal::Emoji(picker)) = &app.modal else {
                    panic!("expected emoji picker");
                };
                assert_eq!(picker.emoji_cell, EMOJI_CELL, "desktop spacing kept");
                // At 55×16 desktop cap: inner.width=51 (17 cols), inner.height=14 minus
                // search, tabs, hairline rule, footer = 10 grid rows (170 cells max).
                let per_page = picker.columns * picker.rows;
                assert!(
                    (140..=200).contains(&per_page),
                    "expected 140..=200 emoji per page at {w}x{h} on {platform:?}, got {per_page} ({}x{})",
                    picker.columns,
                    picker.rows
                );
                // All 11 category tabs (Recent, Custom, 9 Unicode groups) plus every active
                // category label (including the longest "Smileys & Emotion") must fit.
                let (outer_w, _) =
                    super::modal::emoji_popup_size(Rect::new(0, 0, w, h), false).unwrap();
                let inner_w = outer_w - 4;
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                for &cat in &EmojiCategory::ALL {
                    let (left, right, pills) =
                        super::modal::category_bar_layout(&EmojiCategory::ALL, cat, inner_w, false);
                    assert!(
                        !left && !right && pills.len() == EmojiCategory::ALL.len(),
                        "category bar overflowed at inner_w={inner_w} for {cat:?}: left={left} right={right} pills={}",
                        pills.len()
                    );
                    if let Some(Modal::Emoji(p)) = &mut app.modal {
                        p.set_category(cat);
                    }
                    term.draw(|f| super::draw(f, &mut app)).unwrap();
                    let overlay = app
                        .hits
                        .rect_of(super::hit::HitId::Overlay)
                        .expect("emoji popup overlay rect");
                    let cat_y = app
                        .hits
                        .rect_of(super::hit::HitId::EmojiCategory(1))
                        .expect("category 1 (Custom) tab rect")
                        .y;
                    let cat_right = overlay.right() - 2;
                    let label = cat.label();
                    let label_w = crate::text::width(label) as u16;
                    let label_x = cat_right - label_w;
                    let buf = term.backend().buffer();
                    let drawn: String = (label_x..cat_right)
                        .map(|x| buf[(x, cat_y)].symbol())
                        .collect();
                    assert_eq!(
                        drawn, label,
                        "category label at right end of category bar ({label_x}..{cat_right}, y={cat_y}) at {w}x{h} on {platform:?}"
                    );
                }
            }
        }

        // 80x24 desktop and 41x23 phone touch keep their compact sizes unchanged.
        assert_eq!(
            super::modal::emoji_popup_size(Rect::new(0, 0, 80, 24), false),
            Some((48, 15))
        );
        assert_eq!(
            super::modal::emoji_popup_size(Rect::new(0, 0, 41, 23), true),
            Some((39, 22))
        );
    }

    #[test]
    fn quick_react_pill_keys_morph_lifecycle_and_bordered_vs16_cut() {
        use super::hit::HitId;
        use crate::action::Action;
        use crate::input::{
            InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use crate::modal::Modal;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::layout::Rect;
        use ratatui::style::Modifier;
        use ratatui::text::Line;

        // 1. Bordered Quick-React Pill clears a wide VS16 emoji right underneath its left border.
        let mut pill_app = App::demo();
        let slots = pill_app.quick_reactions();
        assert_eq!(slots.len(), 7);
        let mut term = Terminal::new(TestBackend::new(60, 10)).unwrap();
        term.draw(|frame| {
            let area = frame.area();
            frame.render_widget(Line::from("❤️"), Rect::new(9, 4, 2, 1));
            let ok = super::menu::draw_quick_react_pill(
                frame,
                &mut pill_app,
                area,
                &slots,
                Some(0),
                crate::menu::Anchor::at(10, 6),
                None,
            );
            assert!(ok);
        })
        .unwrap();
        let buf = term.backend().buffer();
        assert_eq!(buf[(9, 4)].symbol(), " ");
        assert_eq!(buf[(10, 4)].symbol(), "│");
        assert_eq!(buf[(10, 3)].symbol(), "╭");
        assert_eq!(buf[(10, 5)].symbol(), "╰");

        // 2. Standalone `r` does NOT dim the chat; `1`–`7` reacts immediately and closes;
        //    `←/→`/`Tab` + `Enter` moves across slots and `+`.
        let mut app = App::demo();
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        let _ = render(&mut app, 80, 24);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
        )));
        assert!(matches!(app.modal, Some(Modal::QuickReact(_))));
        let mut undim_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        undim_term.draw(|f| super::draw(f, &mut app)).unwrap();
        let has_dim = undim_term
            .backend()
            .buffer()
            .content()
            .iter()
            .any(|cell| cell.modifier.contains(Modifier::DIM));
        assert!(!has_dim, "standalone QuickReact must not dim the chat");

        // Press `3` -> reacts with slot 2 (😂) immediately and closes.
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('3'),
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert_eq!(app.rooms[0].messages[0].reactions[0].key, "😂");

        // Re-open, step with `→` and `Tab`, then `Enter` on `+` morphs into full picker.
        app.perform(Action::React);
        for _ in 0..7 {
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Right,
                KeyModifiers::NONE,
            )));
        }
        assert!(matches!(&app.modal, Some(Modal::QuickReact(q)) if q.selected == 7));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(
            matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query.is_empty())
        );
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));

        // Typing `'c'`, `'h'`, `'l'`, `:` morphs straight into EmojiPicker query (`h`/`l` not hijacked).
        for ch in ['c', 'h', 'l', ':'] {
            app.perform(Action::React);
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
            assert!(
                matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query == ch.to_string()),
                "expected morph carrying {ch:?}"
            );
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )));
        }
        // Space morphs with empty query.
        app.perform(Action::React);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
        )));
        assert!(
            matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query.is_empty())
        );
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));

        // Click outside closes QuickReact cleanly.
        app.perform(Action::React);
        let _ = render(&mut app, 80, 24);
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.modal.is_none());

        // Right-click message context menu shows pill above menu when space permits,
        // reacts via `2` key, clicks `+` to open full picker, and falls back in tight viewports.
        app.timeline.scroll = 0;
        app.timeline.selected = Some(6);
        let _ = render(&mut app, 80, 24);
        let msg_rect = app.hits.rect_of(HitId::Message(6)).unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: msg_rect.x + 2,
            row: msg_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let menu_screen = render(&mut app, 80, 24);
        assert!(
            menu_screen.contains("│ + │"),
            "pill above menu:\n{menu_screen}"
        );
        assert!(app.hits.rect_of(HitId::QuickReact(0)).is_some());
        assert!(app.hits.rect_of(HitId::QuickReactMore).is_some());
        // Click `+` opens full EmojiPicker directly; the padding columns beside `+`
        // (from after `│` to the right border) also resolve to `QuickReactMore`.
        let more = app.hits.rect_of(HitId::QuickReactMore).unwrap();
        assert_eq!(more.width, 3, "expected ' + ' hit area, got {more:?}");
        for col in [more.x, more.x + 1, more.right() - 1] {
            assert_eq!(
                app.hits.at(col, more.y),
                Some(HitId::QuickReactMore),
                "col {col} should hit QuickReactMore ({more:?})"
            );
        }
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: more.x,
            row: more.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some()));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        // Tight height (e.g. 80x12 where menu starts at row 0..3): pill omitted, `"React…"` remains.
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 5,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        let _ = render(&mut app, 80, 12);
        // Even when menu is tight, `"React…"` stays accessible inside the menu.
        if let Some(Modal::Menu(menu)) = &app.modal {
            assert!(menu.items.iter().any(|i| i.label == "React…"));
        }
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));

        // Keys `1`–`7` work while the message context menu with Quick-React Pill is open.
        app.timeline.scroll = 0;
        app.timeline.selected = Some(6);
        let _ = render(&mut app, 80, 24);
        let msg_rect = app.hits.rect_of(HitId::Message(6)).unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: msg_rect.x + 2,
            row: msg_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let _ = render(&mut app, 80, 24);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('2'),
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert_eq!(app.rooms[0].messages[6].reactions[0].key, "❤️");

        // Target removal / room change closes standalone QuickReact cleanly via `menu_follow`.
        app.timeline.selected = Some(6);
        app.perform(Action::React);
        assert!(matches!(app.modal, Some(Modal::QuickReact(_))));
        app.rooms[0].messages[6].kind = crate::model::MsgKind::Redacted;
        app.menu_follow();
        assert!(app.modal.is_none());

        // Active category tab in Option A uses UNDERLINED (not Role::Pill background fill).
        app.perform(Action::OpenEmoji);
        let active_cat = match &app.modal {
            Some(Modal::Emoji(p)) => p.category,
            _ => panic!("expected Emoji picker"),
        };
        let mut opt_a_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        opt_a_term.draw(|f| super::draw(f, &mut app)).unwrap();
        let tab_rect = app
            .hits
            .rect_of(HitId::EmojiCategory(
                crate::emoji::EmojiCategory::ALL
                    .iter()
                    .position(|c| *c == active_cat)
                    .unwrap(),
            ))
            .unwrap();
        let tab_cell = &opt_a_term.backend().buffer()[(tab_rect.x, tab_rect.y)];
        assert!(tab_cell.modifier.contains(Modifier::UNDERLINED));
        assert_ne!(
            tab_cell.bg,
            app.theme
                .style(crate::theme::Role::Pill)
                .bg
                .unwrap_or_default()
        );
    }

    #[test]
    fn compose_shift_enter_and_shift_click_keep_picker_open_and_react_always_closes() {
        use super::hit::HitId;
        use crate::action::Action;
        use crate::input::{
            InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use crate::modal::Modal;

        let mut app = App::demo();
        app.perform(Action::OpenEmoji);
        let _ = render(&mut app, 80, 24);
        // Shift+Enter inserts and stays open.
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::SHIFT,
        )));
        assert!(matches!(app.modal, Some(Modal::Emoji(_))));
        assert_eq!(app.composer.text(), "😀");
        // Shift+click inserts a second emoji and stays open.
        let cell1 = app.hits.rect_of(HitId::Emoji(1)).unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: cell1.x,
            row: cell1.y,
            modifiers: KeyModifiers::SHIFT,
        }));
        assert!(matches!(app.modal, Some(Modal::Emoji(_))));
        assert_eq!(app.composer.text(), "😀😃");
        // Plain Enter inserts the emoji that has the mark, the clicked one, and closes.
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), "😀😃😃");
        assert_eq!(app.recent_emoji.entries().len(), 2);

        // React mode ignores Shift+Enter and always closes.
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.perform(Action::React);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('+'),
            KeyModifiers::NONE,
        )));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::SHIFT,
        )));
        assert!(app.modal.is_none());
    }

    #[test]
    fn settings_skin_tone_shows_live_preview_and_updates_quick_react_and_picker() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::emoji::SkinTone;
        use crate::modal::{Modal, Setting};

        let dir =
            std::env::temp_dir().join(format!("matrix-rat-ui-skintone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "# skin tone test\n").unwrap();

        let mut app = App::new(&Config::load(&file).unwrap(), file.clone(), None);
        app.set_config_file(&file);
        app.set_platform(crate::platform::Platform::Terminal);
        assert_eq!(app.skin_tone, SkinTone::Default);
        assert_eq!(app.setting_value(Setting::SkinTone), "👋 Default");
        app.perform(Action::Setting(Setting::SkinTone));
        assert_eq!(app.skin_tone, SkinTone::Light);
        assert_eq!(app.setting_value(Setting::SkinTone), "👋🏻 Light");
        assert_eq!(app.quick_reactions()[0].as_str(), "👍🏻");
        assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Light);
        app.perform(Action::OpenEmoji);
        assert!(matches!(
            &app.modal,
            Some(Modal::Emoji(p)) if p.skin_tone() == SkinTone::Light
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn action_react_toasts_when_message_cannot_be_reacted_to() {
        use crate::action::Action;
        use crate::model::{MsgKind, SendState};

        for (label, modify) in [
            (
                "sending",
                Box::new(|m: &mut crate::model::Message| m.state = SendState::Sending)
                    as Box<dyn FnOnce(&mut crate::model::Message)>,
            ),
            (
                "failed",
                Box::new(|m: &mut crate::model::Message| m.state = SendState::Failed),
            ),
            (
                "redacted",
                Box::new(|m: &mut crate::model::Message| m.kind = MsgKind::Redacted),
            ),
            (
                "undecryptable",
                Box::new(|m: &mut crate::model::Message| m.kind = MsgKind::Undecryptable),
            ),
        ] {
            let mut app = App::demo();
            app.perform(Action::Focus(Pane::Timeline));
            app.timeline.selected = Some(0);
            modify(&mut app.rooms[0].messages[0]);
            app.toast = None;
            app.perform(Action::React);
            assert!(app.modal.is_none(), "{label}: modal should stay closed");
            assert_eq!(
                app.toast.as_ref().map(|(msg, _)| msg.as_str()),
                Some("This message cannot be reacted to"),
                "{label}: expected toast"
            );
        }
    }

    #[test]
    fn quick_react_falls_back_to_full_picker_when_screen_is_too_narrow() {
        use crate::action::Action;
        use crate::modal::Modal;

        // Opening on a 25×24 screen opens Modal::Emoji directly.
        let mut app = App::demo();
        let _ = render(&mut app, 25, 24);
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.perform(Action::React);
        assert!(
            matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some()),
            "narrow screen should open full picker directly"
        );

        // Live resize shrinking from 80×24 to 25×24 while QuickReact is open promotes it
        // during draw instead of leaving an invisible modal open.
        let mut app = App::demo();
        let _ = render(&mut app, 80, 24);
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.perform(Action::React);
        assert!(matches!(app.modal, Some(Modal::QuickReact(_))));
        let drawn = render(&mut app, 25, 24);
        assert!(
            matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some()),
            "shrunk screen should promote QuickReact to Emoji picker"
        );
        assert!(
            drawn.contains("React"),
            "promoted picker should draw:\n{drawn}"
        );
    }

    #[test]
    fn kitty_custom_emoji_tiles_show_two_letter_shortcode_fallback_and_full_footer() {
        use crate::action::Action;
        use crate::images::{ImageStore, testing::kitty};
        use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};

        let mut app = App::demo();
        app.images = ImageStore::new(kitty());
        app.emotes.catalog = EmoteCatalog {
            packs: vec![EmotePack {
                id: "p1".into(),
                name: "Blobs".into(),
                emojis: vec![
                    CustomEmoji {
                        shortcode: "blob".into(),
                        url: "mxc://example.org/blob".into(),
                        body: None,
                        pack_name: "Blobs".into(),
                    },
                    CustomEmoji {
                        shortcode: "ratwave".into(),
                        url: "mxc://example.org/ratwave".into(),
                        body: None,
                        pack_name: "Blobs".into(),
                    },
                ],
                stickers: Vec::new(),
                ..EmotePack::default()
            }],
        };
        app.perform(Action::OpenEmoji);
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| super::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let cell_text = |idx: usize| -> String {
            let r = app.hits.rect_of(super::hit::HitId::Emoji(idx)).unwrap();
            (r.x..r.right())
                .map(|x| buf[(x, r.y)].symbol())
                .collect::<String>()
        };
        assert_eq!(cell_text(0), "bl ");
        assert_eq!(cell_text(1), "ra ");
        let screen = render(&mut app, 80, 24);
        assert!(
            !screen.contains('▫'),
            "non-empty shortcodes should not render bare '▫':\n{screen}"
        );
        assert!(
            screen.contains(":blob:  Blobs"),
            "expected full shortcode and pack name in footer:\n{screen}"
        );
    }

    #[test]
    fn the_longest_names_of_custom_emoji_are_cut_at_the_edge_of_a_narrow_window() {
        use crate::action::Action;
        use crate::images::{ImageStore, testing::kitty};
        use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack, MAX_SHORTCODE_LEN};

        let long = "wide_rat_".repeat(12)[..MAX_SHORTCODE_LEN].to_owned();
        let open = |pictures: bool| {
            let mut app = App::demo();
            if pictures {
                app.images = ImageStore::new(kitty());
            }
            app.emotes.catalog = EmoteCatalog {
                packs: vec![EmotePack {
                    id: "p1".into(),
                    name: "Rats".into(),
                    emojis: vec![CustomEmoji {
                        shortcode: long.clone(),
                        url: "mxc://example.org/rat".into(),
                        body: None,
                        pack_name: "Rats".into(),
                    }],
                    stickers: Vec::new(),
                    ..EmotePack::default()
                }],
            };
            app
        };
        // The window `app` has open, whole: nothing of it is drawn over its borders.
        let window = |app: &mut App| {
            let mut term = Terminal::new(TestBackend::new(40, 24)).unwrap();
            term.draw(|f| super::draw(f, app)).unwrap();
            let rect = app.hits.last_rect_of(super::hit::HitId::Overlay).unwrap();
            let buffer = term.backend().buffer();
            for y in rect.y + 1..rect.bottom() - 1 {
                for x in [rect.x, rect.right() - 1] {
                    assert_eq!(buffer[(x, y)].symbol(), "│", "{}", term.backend());
                }
            }
            let row = |y| (rect.x + 1..rect.right() - 1).map(move |x| buffer[(x, y)].symbol());
            let rows = rect.y + 1..rect.bottom() - 1;
            rows.map(|y| row(y).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        for pictures in [false, true] {
            let mut app = open(pictures);
            app.perform(Action::OpenEmoji);
            let shown = window(&mut app);
            assert!(shown.contains(":wide_rat_"), "{shown}");
            assert!(shown.contains('…') && !shown.contains(&long), "{shown}");

            let mut app = open(pictures);
            app.perform(Action::Focus(Pane::Composer));
            for c in "hi :wide".chars() {
                app.on_event(key(KeyCode::Char(c)));
            }
            let shown = window(&mut app);
            assert!(
                shown.contains(":wide_rat_") && shown.contains('…'),
                "{shown}"
            );
            // Chosen, it stands whole in the message.
            app.on_event(key(KeyCode::Tab));
            assert!(app.composer.text().contains(&format!(":{long}:")));
        }
    }

    #[test]
    fn browser_backdrop_dim_uses_overlay_rects_without_cell_dim_and_keeps_terminal_dim() {
        use super::hit::HitId;
        use crate::app::UpdateBanner;
        use crate::images::testing::remote_image;
        use crate::modal::Modal;
        use crate::platform::Platform;
        use ratatui::style::Modifier;

        let check_disjoint_and_exact =
            |app: &App, w: u16, h: u16, expected_dim: &dyn Fn(u16, u16) -> bool, ctx: &str| {
                let rects = app.backdrop_dim();
                assert!(!rects.is_empty(), "{ctx}: expected browser backdrop rects");
                for r in rects {
                    assert!(r.width > 0 && r.height > 0, "{ctx}: empty rect {r:?}");
                }
                for y in 0..h {
                    for x in 0..w {
                        let hits = rects.iter().filter(|r| r.contains(x, y)).count();
                        assert!(
                            hits <= 1,
                            "{ctx}: overlapping backdrop rects at ({x},{y}): {rects:?}"
                        );
                        assert_eq!(
                            hits == 1,
                            expected_dim(x, y),
                            "{ctx}: backdrop coverage mismatch at ({x},{y}): rects={rects:?}"
                        );
                    }
                }
            };

        let open_kind = |app: &mut App, kind: &str| match kind {
            "emoji" => app.perform(Action::OpenEmoji),
            "settings" => app.perform(Action::OpenSettings),
            "palette" => app.perform(Action::OpenPalette),
            "help" => app.perform(Action::ToggleHelp),
            _ => unreachable!(),
        };

        for kind in ["emoji", "settings", "palette", "help"] {
            // Browser: zero Modifier::DIM on backdrop cells; backdrop_dim() covers every
            // cell outside the popup rect exactly once; closing clears backdrop_dim().
            let mut browser = App::demo();
            browser.set_platform(Platform::Browser);
            let mut bterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
            bterm.draw(|f| super::draw(f, &mut browser)).unwrap();
            assert!(
                browser.backdrop_dim().is_empty(),
                "{kind}: idle browser frame must have no backdrop dim"
            );

            open_kind(&mut browser, kind);
            bterm.draw(|f| super::draw(f, &mut browser)).unwrap();
            let buf = bterm.backend().buffer();
            for y in 0..40u16 {
                for x in 0..120u16 {
                    if browser.hits.at(x, y) == Some(HitId::Backdrop) {
                        assert!(
                            !buf[(x, y)].modifier.contains(Modifier::DIM),
                            "{kind}: browser backdrop cell ({x},{y}) must not carry Modifier::DIM"
                        );
                    }
                }
            }
            if kind == "emoji" {
                // On Browser, `#emoji-overlay` is native HTML above `#backdrop`, so the
                // entire grid is dimmed cleanly without carving a TUI cutout rectangle.
                assert_eq!(browser.backdrop_dim().len(), 1);
                check_disjoint_and_exact(&browser, 120, 40, &|_, _| true, kind);
            } else {
                let overlay = browser
                    .hits
                    .rect_of(HitId::Overlay)
                    .expect("popup overlay rect");
                assert!(
                    browser.backdrop_dim().len() <= 4,
                    "{kind}: desktop popup should need <= 4 strips, got {:?}",
                    browser.backdrop_dim()
                );
                check_disjoint_and_exact(
                    &browser,
                    120,
                    40,
                    &|x, y| {
                        !(x >= overlay.x
                            && x < overlay.right()
                            && y >= overlay.y
                            && y < overlay.bottom())
                    },
                    kind,
                );
            }

            // Close popup -> backdrop_dim clears.
            browser.modal = None;
            browser.help_open = false;
            bterm.draw(|f| super::draw(f, &mut browser)).unwrap();
            assert!(
                browser.backdrop_dim().is_empty(),
                "{kind}: closing popup must clear browser backdrop dim"
            );

            // Terminal: backdrop_dim stays empty and background cells still carry Modifier::DIM.
            let mut term_app = App::demo();
            term_app.set_platform(Platform::Terminal);
            open_kind(&mut term_app, kind);
            let mut tterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
            tterm.draw(|f| super::draw(f, &mut term_app)).unwrap();
            assert!(
                term_app.backdrop_dim().is_empty(),
                "{kind}: terminal must never emit browser backdrop rects"
            );
            let tbuf = tterm.backend().buffer();
            let mut backdrop_cells = 0usize;
            for y in 0..40u16 {
                for x in 0..120u16 {
                    let wide_follower = x > 0 && crate::text::width(tbuf[(x - 1, y)].symbol()) > 1;
                    if term_app.hits.at(x, y) == Some(HitId::Backdrop) && !wide_follower {
                        backdrop_cells += 1;
                        assert!(
                            tbuf[(x, y)].modifier.contains(Modifier::DIM),
                            "{kind}: terminal backdrop cell ({x},{y}) must still carry Modifier::DIM"
                        );
                    }
                }
            }
            assert!(
                backdrop_cells > 0,
                "{kind}: expected non-empty terminal backdrop"
            );
        }

        // Non-dimming overlays (Search bar and Context menu) emit no backdrop rects in browser.
        let mut search_app = App::demo();
        search_app.set_platform(Platform::Browser);
        let mut sterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
        sterm.draw(|f| super::draw(f, &mut search_app)).unwrap();
        search_app.perform(Action::Search);
        assert!(matches!(search_app.modal, Some(Modal::Search(_))));
        sterm.draw(|f| super::draw(f, &mut search_app)).unwrap();
        assert!(
            search_app.backdrop_dim().is_empty(),
            "Search bar must not dim the browser backdrop"
        );
        search_app.modal = None;
        search_app.perform(Action::ContextMenu);
        assert!(matches!(search_app.modal, Some(Modal::Menu(_))));
        sterm.draw(|f| super::draw(f, &mut search_app)).unwrap();
        assert!(
            search_app.backdrop_dim().is_empty(),
            "Context menu must not dim the browser backdrop"
        );

        // Picture viewer + stacked Command palette on desktop: palette cutout stays bright
        // and the viewer frame behind it is dimmed via backdrop_dim().
        let mut viewer_app = App::demo();
        viewer_app.set_platform(Platform::Browser);
        viewer_app
            .images
            .open_viewer(&remote_image("mxc://example.org/pic", Some((64, 64))));
        let mut vterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
        vterm.draw(|f| super::draw(f, &mut viewer_app)).unwrap();
        assert!(
            viewer_app.backdrop_dim().is_empty(),
            "desktop full-screen viewer alone needs no backdrop dim"
        );
        viewer_app.perform(Action::OpenPalette);
        vterm.draw(|f| super::draw(f, &mut viewer_app)).unwrap();
        let pal_rect = viewer_app
            .hits
            .rect_of(HitId::Overlay)
            .expect("palette overlay over viewer");
        check_disjoint_and_exact(
            &viewer_app,
            120,
            40,
            &|x, y| {
                !(x >= pal_rect.x
                    && x < pal_rect.right()
                    && y >= pal_rect.y
                    && y < pal_rect.bottom())
            },
            "palette over viewer",
        );

        // Phone (41x23 with key bar) + picture viewer alone: viewer area and key bar stay
        // uncovered while composer + status below the key bar are dimmed.
        let mut phone_v = App::demo();
        phone_v.set_platform(Platform::Browser);
        phone_v.set_key_bar(true);
        phone_v
            .images
            .open_viewer(&remote_image("mxc://example.org/pic", Some((64, 64))));
        let mut pvterm = Terminal::new(TestBackend::new(41, 23)).unwrap();
        pvterm.draw(|f| super::draw(f, &mut phone_v)).unwrap();
        let esc_r = phone_v
            .hits
            .rect_of(HitId::KeyBar(crate::keybar::BarKey::Esc))
            .expect("phone keybar Esc");
        assert!(
            !phone_v.backdrop_dim().iter().any(|r| r.contains(5, 2)),
            "phone viewer area must stay uncovered"
        );
        assert!(
            !phone_v
                .backdrop_dim()
                .iter()
                .any(|r| r.contains(esc_r.x, esc_r.y)),
            "phone keybar must stay uncovered under viewer"
        );
        assert!(
            phone_v.backdrop_dim().iter().any(|r| r.contains(0, 22)),
            "phone status line below keybar must be dimmed under viewer"
        );

        // Desktop Help + UpdateReload offer: both Help and the bottom status row stay
        // uncovered while the rest of the screen is dimmed.
        let mut upd_app = App::demo();
        upd_app.set_platform(Platform::Browser);
        upd_app.set_update_banner(UpdateBanner::Offer);
        upd_app.perform(Action::ToggleHelp);
        let mut uterm = Terminal::new(TestBackend::new(100, 30)).unwrap();
        uterm.draw(|f| super::draw(f, &mut upd_app)).unwrap();
        let help_rect = upd_app.hits.rect_of(HitId::Overlay).expect("help rect");
        check_disjoint_and_exact(
            &upd_app,
            100,
            30,
            &|x, y| {
                y < 29
                    && !(x >= help_rect.x
                        && x < help_rect.right()
                        && y >= help_rect.y
                        && y < help_rect.bottom())
            },
            "help with update reload banner",
        );

        // Stacked Help + modal: Help stays dimmed and ONLY the topmost modal box is cut
        // out with pairwise-disjoint strips (catches missing subtract_backdrop(area)).
        let mut stack_app = App::demo();
        stack_app.set_platform(Platform::Browser);
        let mut st_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        stack_app.perform(Action::ToggleHelp);
        st_term.draw(|f| super::draw(f, &mut stack_app)).unwrap();
        let stacked_help = stack_app.hits.rect_of(HitId::Overlay).expect("help rect");
        stack_app.perform(Action::OpenSettings);
        stack_app.help_open = true;
        assert!(stack_app.help_open && matches!(stack_app.modal, Some(Modal::Settings(_))));
        st_term.draw(|f| super::draw(f, &mut stack_app)).unwrap();
        let modal_rect = stack_app
            .hits
            .last_rect_of(HitId::Overlay)
            .expect("settings modal rect over help");
        assert_ne!(modal_rect, stacked_help);
        check_disjoint_and_exact(
            &stack_app,
            120,
            40,
            &|x, y| {
                !(x >= modal_rect.x
                    && x < modal_rect.right()
                    && y >= modal_rect.y
                    && y < modal_rect.bottom())
            },
            "settings modal stacked over help",
        );
        // Verify at least one cell inside Help (outside Settings) IS dimmed.
        assert!(
            stack_app
                .backdrop_dim()
                .iter()
                .any(|r| r.contains(stacked_help.x, stacked_help.y)),
            "Help box behind Settings modal must be dimmed"
        );

        // Menu drawn over Help: focus the sidebar so the room menu anchors near x=4
        // and protrudes outside Help's centered box, genuinely exercising ui/menu.rs's
        // undim_backdrop call.
        let mut menu_help = App::demo();
        menu_help.set_platform(Platform::Browser);
        menu_help.perform(Action::Focus(crate::action::Pane::Sidebar));
        let mut mh_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
        menu_help.perform(Action::ContextMenu);
        assert!(matches!(menu_help.modal, Some(Modal::Menu(_))));
        menu_help.help_open = true;
        mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
        let mh_menu = menu_help
            .hits
            .last_rect_of(HitId::Overlay)
            .expect("menu rect over help");
        let mh_help_union = menu_help.hits.rect_of(HitId::Overlay).expect("union rect");
        // Draw Help alone at the same size to obtain Help's exact rect.
        menu_help.modal = None;
        mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
        let mh_help = menu_help.hits.rect_of(HitId::Overlay).expect("help rect");
        assert_ne!(mh_menu, mh_help);
        assert_eq!(mh_help_union, mh_help.union(mh_menu));
        let menu_sticks_out = (mh_menu.y..mh_menu.bottom()).any(|y| {
            (mh_menu.x..mh_menu.right()).any(|x| {
                !(x >= mh_help.x && x < mh_help.right() && y >= mh_help.y && y < mh_help.bottom())
            })
        });
        assert!(
            menu_sticks_out,
            "precondition: menu {mh_menu:?} must extend outside Help {mh_help:?} so undim_backdrop is exercised"
        );
        // Re-open sidebar room menu over Help and verify exact disjoint dim excluding
        // both Help and the protruding Menu.
        menu_help.help_open = false;
        menu_help.perform(Action::Focus(crate::action::Pane::Sidebar));
        mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
        menu_help.perform(Action::ContextMenu);
        assert!(matches!(menu_help.modal, Some(Modal::Menu(_))));
        menu_help.help_open = true;
        mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
        let mh_menu = menu_help
            .hits
            .last_rect_of(HitId::Overlay)
            .expect("menu rect over help");
        check_disjoint_and_exact(
            &menu_help,
            120,
            40,
            &|x, y| {
                let in_help =
                    x >= mh_help.x && x < mh_help.right() && y >= mh_help.y && y < mh_help.bottom();
                let in_menu =
                    x >= mh_menu.x && x < mh_menu.right() && y >= mh_menu.y && y < mh_menu.bottom();
                !(in_help || in_menu)
            },
            "menu over help",
        );

        // video_open() in the browser:
        // (a) desktop: #video-overlay brings its own scrim, so backdrop_dim is empty and
        //     zero cells carry Modifier::DIM;
        // (b) phone with key bar: below-band dimmed with key bar cut out;
        // (c) Help over video: Help dims overlay_area with Help box cut out.
        let make_video_app = |phone: bool| {
            use crate::matrix::{MatrixHandle, SyncStatus};
            use crate::model::{
                Attachment, ItemRef, MediaKind, Message, Room, RoomKind, SendState,
            };
            use matrix_sdk::ruma::events::room::MediaSource;
            let (handle, _cmds) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &crate::config::Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::NothingHere),
                Some(handle),
                crate::theme::ColorScheme::Dark,
            );
            let url = "mxc://example.org/vid1".to_owned();
            let msg = Message {
                id: "vid1".to_owned(),
                item: Some(ItemRef::Event("$vid1".to_owned())),
                sender: "alice".to_owned(),
                time: "10:00".to_owned(),
                day: "Today".to_owned(),
                body: "🎞 clip.mp4".to_owned(),
                state: SendState::Sent,
                file: Some(Attachment {
                    key: url.clone(),
                    name: "clip.mp4".to_owned(),
                    size: Some(1024),
                    kind: MediaKind::Video,
                    source: Box::new(MediaSource::Plain(url.into())),
                    audio: None,
                    mime: Some("video/mp4".to_owned()),
                    gif_loop: false,
                }),
                ..Message::default()
            };
            let mut room = Room::new("!alpha", "Alpha", RoomKind::Room);
            room.messages.push(msg);
            app.rooms = vec![room];
            app.active = 0;
            app.sync = Some(SyncStatus::Synced);
            app.set_platform(Platform::Browser);
            app.set_coarse_pointer(phone);
            app.set_key_bar(phone);
            app.set_video_formats(crate::video::Formats::ALL);
            app.perform(Action::Focus(Pane::Timeline));
            app.timeline.selected = Some(0);
            app.perform(Action::Open);
            assert!(
                app.video_open(),
                "video overlay should open (phone={phone})"
            );
            app
        };

        let mut vid_desk = make_video_app(false);
        let mut vd_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        vd_term.draw(|f| super::draw(f, &mut vid_desk)).unwrap();
        assert!(
            vid_desk.backdrop_dim().is_empty(),
            "desktop browser video overlay alone needs no #backdrop rects"
        );
        let vd_buf = vd_term.backend().buffer();
        for y in 0..40u16 {
            for x in 0..120u16 {
                assert!(
                    !vd_buf[(x, y)].modifier.contains(Modifier::DIM),
                    "desktop browser video cell ({x},{y}) must not carry Modifier::DIM"
                );
            }
        }
        // Help over desktop browser video: dims everything outside Help's box.
        vid_desk.perform(Action::ToggleHelp);
        vd_term.draw(|f| super::draw(f, &mut vid_desk)).unwrap();
        let vid_help = vid_desk
            .hits
            .rect_of(HitId::Overlay)
            .expect("help rect over video");
        check_disjoint_and_exact(
            &vid_desk,
            120,
            40,
            &|x, y| {
                !(x >= vid_help.x
                    && x < vid_help.right()
                    && y >= vid_help.y
                    && y < vid_help.bottom())
            },
            "help over desktop browser video",
        );

        // Phone with key bar + browser video: overlay_area (above band) and keybar stay
        // uncovered, while the below-band margins, composer, and status line are dimmed.
        let mut vid_phone = make_video_app(true);
        let mut vp_term = Terminal::new(TestBackend::new(41, 23)).unwrap();
        vp_term.draw(|f| super::draw(f, &mut vid_phone)).unwrap();
        let band_top = 23u16 - vid_phone.video_bottom_rows();
        let kb_rect = vid_phone
            .hits
            .last_rect_of(HitId::Overlay)
            .expect("phone keybar overlay rect");
        assert!(
            band_top < 23 && kb_rect.y >= band_top,
            "expected keybar in below band: band_top={band_top}, kb={kb_rect:?}"
        );
        check_disjoint_and_exact(
            &vid_phone,
            41,
            23,
            &|x, y| {
                y >= band_top
                    && !(x >= kb_rect.x
                        && x < kb_rect.right()
                        && y >= kb_rect.y
                        && y < kb_rect.bottom())
            },
            "phone browser video below-band with key bar cut out",
        );
    }

    #[test]
    fn browser_overlay_cutouts_are_pairwise_disjoint_and_suppressed_when_background_covered() {
        use crate::action::Action;
        use crate::model::{Message, Room, RoomKind, SendState};
        use crate::platform::Platform;
        use ratatui::layout::Rect;

        // 1. Overlapping cutouts normalize to strictly pairwise-disjoint rectangles.
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let mut room = Room::new("!cutout:example.org", "cutout", RoomKind::Room);
        for i in 0..30 {
            room.messages.push(Message {
                id: format!("m-{i}"),
                state: SendState::Sent,
                sender: "alice".into(),
                time: "10:00".into(),
                day: "Today".into(),
                body: format!("message {i}"),
                ..Message::default()
            });
        }
        app.rooms = vec![room];
        app.active = 0;
        app.timeline.scroll = 5;

        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|frame| {
            super::draw(frame, &mut app);
            assert!(
                !app.overlay_cutouts().is_empty(),
                "scrolled timeline must record corner pill cutout"
            );
            let a = Rect::new(10, 5, 20, 8);
            let b = Rect::new(18, 8, 16, 10);
            super::add_overlay_cutout(frame, &mut app, a);
            super::add_overlay_cutout(frame, &mut app, b);
            super::add_overlay_cutout(frame, &mut app, Rect::new(0, 0, 0, 5));
            super::add_overlay_cutout(frame, &mut app, Rect::new(75, 20, 20, 20));
        })
        .unwrap();

        let cutouts = app.overlay_cutouts();
        assert!(cutouts.len() >= 3);
        for i in 0..cutouts.len() {
            let ri = Rect::new(
                cutouts[i].x,
                cutouts[i].y,
                cutouts[i].width,
                cutouts[i].height,
            );
            assert!(!ri.is_empty());
            assert!(ri.right() <= 80 && ri.bottom() <= 24, "must clamp: {ri:?}");
            for rj_src in &cutouts[i + 1..] {
                let rj = Rect::new(rj_src.x, rj_src.y, rj_src.width, rj_src.height);
                assert!(
                    ri.intersection(rj).is_empty(),
                    "overlay_cutouts must be strictly disjoint: {ri:?} vs {rj:?}"
                );
            }
        }
        assert!(
            cutouts.iter().any(|c| c.contains(19, 9)),
            "overlap cell must stay covered by exactly one cutout"
        );

        // 2. Dimming modals (Settings, Help) must NOT leak background corner-pill cutouts.
        app.perform(Action::OpenSettings);
        assert!(super::image::background_covered(&app));
        term.draw(|frame| super::draw(frame, &mut app)).unwrap();
        assert!(
            app.overlay_cutouts().is_empty(),
            "Settings must not leak corner pill cutouts: {:?}",
            app.overlay_cutouts()
        );
        app.modal = None;
        app.perform(Action::ToggleHelp);
        assert!(super::image::background_covered(&app));
        term.draw(|frame| super::draw(frame, &mut app)).unwrap();
        assert!(
            app.overlay_cutouts().is_empty(),
            "Help must not leak corner pill cutouts: {:?}",
            app.overlay_cutouts()
        );
    }

    #[test]
    fn empty_account_shows_connecting_until_synced_and_keeps_login_text() {
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle, SyncStatus};

        // Before LoggedIn or NeedLogin nobody knows yet whether there are rooms: at every
        // start the saved login is opened first.
        let (handle, _rx) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        let before_login = render(&mut app, 100, 30);
        assert!(before_login.contains("│ connecting…"), "{before_login}");
        assert!(before_login.contains("│ Connecting…"), "{before_login}");
        assert!(!before_login.contains("│ no rooms yet"), "{before_login}");
        assert!(!before_login.contains("│ No rooms yet."), "{before_login}");

        // Real worker order: LoggedIn -> Sync(Connecting) -> Sync(Synced) stays connecting
        // until MatrixEvent::CaughtUp arrives.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
        let connecting = render(&mut app, 100, 30);
        assert!(connecting.contains("│ connecting…"), "{connecting}");
        assert!(connecting.contains("│ Connecting…"), "{connecting}");
        assert!(!connecting.contains("│ no rooms yet"), "{connecting}");
        assert!(!connecting.contains("│ No rooms yet."), "{connecting}");

        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        let synced_not_caught_up = render(&mut app, 100, 30);
        assert!(
            synced_not_caught_up.contains("│ connecting…"),
            "{synced_not_caught_up}"
        );
        assert!(
            synced_not_caught_up.contains("│ Connecting…"),
            "{synced_not_caught_up}"
        );

        app.on_matrix(MatrixEvent::CaughtUp);
        let caught_up = render(&mut app, 100, 30);
        assert!(caught_up.contains("│ no rooms yet"), "{caught_up}");
        assert!(caught_up.contains("│ No rooms yet."), "{caught_up}");
        assert!(!caught_up.contains("│ connecting…"), "{caught_up}");
        assert!(!caught_up.contains("│ Connecting…"), "{caught_up}");

        // Re-login clears caught_up so connecting text returns until the new CaughtUp.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
        let relogin = render(&mut app, 100, 30);
        assert!(relogin.contains("│ connecting…"), "{relogin}");
        assert!(relogin.contains("│ Connecting…"), "{relogin}");

        // Offline, Error, and Stopped suppress connecting text even before CaughtUp.
        for status in [
            SyncStatus::Offline,
            SyncStatus::Error("network: failed".into()),
            SyncStatus::Stopped,
        ] {
            app.on_matrix(MatrixEvent::Sync(status));
            let text = render(&mut app, 100, 30);
            assert!(text.contains("│ no rooms yet"), "{text}");
            assert!(text.contains("│ No rooms yet."), "{text}");
            assert!(!text.contains("│ connecting…"), "{text}");
            assert!(!text.contains("│ Connecting…"), "{text}");
        }

        // NeedLogin / logged-out states keep existing text.
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let login = render(&mut app, 100, 30);
        assert!(login.contains("│ no rooms yet"), "{login}");
        assert!(login.contains("│ No rooms yet."), "{login}");

        // Filtered or space-scoped views keep their specific empty-state labels.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Connecting));
        app.sidebar.filter.set("zzz");
        let filtered = render(&mut app, 100, 30);
        assert!(filtered.contains("│ no rooms match"), "{filtered}");
        app.sidebar.filter.clear();
        app.space = Some("!space:example.org".to_owned());
        let scoped = render(&mut app, 100, 30);
        assert!(scoped.contains("│ no rooms here"), "{scoped}");
    }

    #[test]
    fn cursor_kind_at_reports_default_pointer_text_and_col_resize() {
        use super::hit::{self, HitId};
        use crate::app::CursorHint;
        use ratatui::layout::Rect;

        let mut app = App::demo();
        let _ = render(&mut app, 120, 36);

        let room = app.hits.rect_of(HitId::Room(0)).unwrap();
        assert_eq!(app.cursor_kind_at(room.x, room.y), CursorHint::Pointer);

        let split = app.hits.rect_of(HitId::Splitter).unwrap();
        assert_eq!(
            app.cursor_kind_at(split.x, split.y + 1),
            CursorHint::ColResize
        );

        let composer = app.hits.rect_of(HitId::ComposerText).unwrap();
        assert_eq!(app.cursor_kind_at(composer.x, composer.y), CursorHint::Text);
        let composer_box = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!(
            app.cursor_kind_at(composer_box.x, composer_box.y),
            CursorHint::Text
        );

        let filter = app.hits.rect_of(HitId::RoomFilter).unwrap();
        assert_eq!(app.cursor_kind_at(filter.x, filter.y), CursorHint::Text);

        let timeline = app.hits.rect_of(HitId::Pane(Pane::Timeline)).unwrap();
        let mut found_default = false;
        'scan: for y in timeline.y..timeline.bottom() {
            for x in timeline.x..timeline.right() {
                if matches!(
                    app.hits.at(x, y),
                    Some(HitId::Pane(Pane::Timeline) | HitId::Message(_))
                ) {
                    assert_eq!(app.cursor_kind_at(x, y), CursorHint::Default);
                    found_default = true;
                    break 'scan;
                }
            }
        }
        assert!(found_default, "expected a bare timeline cell");

        // Out-of-bounds cell defaults cleanly.
        assert_eq!(app.cursor_kind_at(999, 999), CursorHint::Default);

        // Backdrop and Overlay remain Default while Link / Button / InputLabel are Pointer.
        app.hits.clear();
        app.hits.add(Rect::new(0, 0, 10, 10), HitId::Backdrop);
        assert_eq!(app.cursor_kind_at(1, 1), CursorHint::Default);
        app.hits.add(Rect::new(2, 2, 4, 1), HitId::Overlay);
        assert_eq!(app.cursor_kind_at(2, 2), CursorHint::Default);
        app.hits.add(Rect::new(3, 3, 2, 1), HitId::SavedGap);
        assert_eq!(app.cursor_kind_at(3, 3), CursorHint::Default);
        app.hits.add(Rect::new(4, 4, 3, 1), HitId::Link(0, 0));
        assert_eq!(app.cursor_kind_at(4, 4), CursorHint::Pointer);
        app.hits.add(Rect::new(5, 5, 3, 1), HitId::Reaction(0, 0));
        assert_eq!(app.cursor_kind_at(5, 5), CursorHint::Pointer);
        app.hits.add(
            Rect::new(6, 6, 3, 1),
            HitId::Input(hit::InputTarget::SearchQuery),
        );
        assert_eq!(app.cursor_kind_at(6, 6), CursorHint::Text);
        app.hits.add(
            Rect::new(7, 7, 3, 1),
            HitId::InputLabel(hit::InputTarget::SearchQuery),
        );
        assert_eq!(app.cursor_kind_at(7, 7), CursorHint::Pointer);

        // Login field labels stay Pointer when idle and switch to Default while submitting.
        app.hits.add(Rect::new(8, 8, 5, 1), HitId::Field(2));
        app.modal = Some(crate::modal::Modal::Login(crate::modal::LoginForm::new(
            None,
        )));
        assert_eq!(app.cursor_kind_at(8, 8), CursorHint::Pointer);
        if let Some(crate::modal::Modal::Login(form)) = &mut app.modal {
            form.busy = Some("Logging in…".to_owned());
        }
        assert_eq!(app.cursor_kind_at(8, 8), CursorHint::Default);
    }

    #[test]
    fn invite_result_toast_keeps_outcome_visible_at_41_cols() {
        use crate::manage::{invited_text, invited_without_text};
        use crate::matrix::PastShared;

        // 30-column user ID: accepted status-line toasts must put the outcome before it.
        const LONG_USER: &str = "@longusername12345:example.org";
        assert_eq!(crate::text::width(LONG_USER), 30);

        let cases = [
            (
                invited_text(false, PastShared::Given).to_owned(),
                "past messages shared",
            ),
            (
                invited_text(false, PastShared::NoVerifiedDevice).to_owned(),
                "no past messages",
            ),
            (
                invited_text(false, PastShared::Unsure).to_owned(),
                "past shared if they have",
            ),
            (
                invited_without_text(false, true).to_owned(),
                "past messages not shared",
            ),
            (
                invited_without_text(false, false).to_owned(),
                "no past messages",
            ),
            (
                format!("{} · {LONG_USER}", invited_text(true, PastShared::Given)),
                "past messages shared",
            ),
            (
                format!(
                    "{} · {LONG_USER}",
                    invited_text(true, PastShared::NoVerifiedDevice)
                ),
                "no past messages",
            ),
            (
                format!("{} · {LONG_USER}", invited_text(true, PastShared::Unsure)),
                "past shared if they have",
            ),
            (
                format!("{} · {LONG_USER}", invited_without_text(true, true)),
                "past messages not shared",
            ),
            (
                format!("{} · {LONG_USER}", invited_without_text(true, false)),
                "no past messages",
            ),
        ];
        for (text, expected) in cases {
            let mut app = App::demo();
            app.set_key_bar(true);
            app.show_toast(text.as_str());
            let shown = render(&mut app, 41, 23);
            assert!(
                shown.contains(expected),
                "expected {expected:?} in 41-col toast for {text:?}:\n{shown}"
            );
        }
    }
}
