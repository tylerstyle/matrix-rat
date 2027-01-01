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
mod dialog;
mod doctor;
mod emoji;
mod field;
mod form;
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
mod ignored_users;
pub(crate) mod image;
pub(crate) mod jumbo;
mod keybar;
mod keybinds;
mod keywords;
mod login;
mod menu;
mod modal;
mod moderation;
mod nochat;
mod palette;
mod people;
mod pills;
mod pinned;
mod poll;
mod qr_login;
mod reason_confirm;
mod recovery;
mod report;
mod roominfo;
mod rooms_bar;
mod row_words;
#[cfg(test)]
pub(crate) mod rows_in_view;
mod saved;
mod search;
mod settings;
mod sidebar;
mod status;
mod stickers;
mod text_popup;
mod threads;
mod timeline;
mod toast;
mod verify;

pub use composer::Mic;
#[cfg(test)]
pub use composer::SYMBOLS;
pub use jumbo::JumboPlacement;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use status::height as status_height;
pub(crate) use status::notice_fits;
pub(crate) use status::sync_status_label;
#[cfg(test)]
pub(crate) use status::timeline_open_hint;
#[cfg(test)]
pub(crate) use timeline::COLOUR_TRIES;
pub use timeline::RowCache;
pub(crate) use timeline::outdated_by_drawing;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use timeline::outdated_row;
#[cfg(test)]
pub(crate) use timeline::{kept_rows, samples as timeline_samples};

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
    app.controls.frame_begins();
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
    let cut_send = app.cut_send_is_to_be_read();
    let cut_send = cut_send.then(|| status::written(frame, status_area));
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
        // (A high window may cover a part of the pill, on the upper one of two rows: then the
        // place is the window's.)
        if let Some(pill_rect) = rect
            && app.hits.is_beside_windows(pill_rect)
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
    // (A high window may be above the line.)
    if let Some(line) = cut_send
        && !line.is_empty()
        && line == status::written(frame, status_area)
    {
        app.cut_send_is_drawn();
    }
    app.rows_are_drawn();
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
mod tests;
