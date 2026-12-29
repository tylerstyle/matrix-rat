//! The grid of cells that ratatui draws on: a layer around ratzilla's, which marks the cursor and
//! the characters two cells wide. Its colours, where a cell lies on the page, and the mouse pointer
//! over it. When it is drawn is decided in `shell.rs` (`draw`).

use super::Shell;
use crate::{dom, page, pointer, viewport};
use matrix_rat_engine::engine::{ColorScheme, CursorHint, PageColors};
use ratzilla::ratatui::backend::{Backend, ClearType, WindowSize};
use ratzilla::ratatui::buffer::Cell as BufferCell;
use ratzilla::ratatui::layout::{Position, Size};
use ratzilla::{CellSized, DomBackend};
use web_sys::{Element, HtmlElement};

/// Wide-span tracking state for one cell of ratzilla's DOM grid.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WideState {
    None,
    /// True width-2 glyph (`mr-wide` on `x`, `mr-wide-tail` on `x + 1`).
    Wide,
    /// Single-width pictograph (`🖼`) followed by `" "` (`mr-wide` on `x`, `mr-wide-tail` on `x + 1`).
    PictographOverSpace,
    /// Single-width pictograph (`🖼`) not followed by `" "` (stays 1 cell wide).
    PictographSingle,
}

impl WideState {
    const fn is_marked(self) -> bool {
        matches!(self, Self::Wide | Self::PictographOverSpace)
    }
}

/// Wraps ratzilla's [`DomBackend`] to track ratatui's cursor visibility/position and to
/// mark wide cells (`mr-wide` / `mr-wide-tail`) for exact pixel column geometry.
///
/// Ratzilla's `DomBackend` defaults to `CursorShape::SteadyBlock`, whose DOM styling emits
/// `text-decoration: none` (invisible) and leaves `cursor_position` populated on
/// `hide_cursor()`. Tracking `show_cursor`/`hide_cursor`/`set_cursor_position` here lets
/// [`Shell`] mark the exact cursor cell with the `mr-cursor` CSS class after each draw.
pub(super) struct GridBackend {
    inner: DomBackend,
    cursor: Option<Position>,
    cursor_visible: bool,
    grid_size: Size,
    wide: Vec<WideState>,
    pending_wide: Vec<(u16, u16, viewport::CellSpanKind, bool)>,
}

impl GridBackend {
    pub(super) fn new(inner: DomBackend) -> Self {
        Self {
            inner,
            cursor: None,
            cursor_visible: false,
            grid_size: Size::new(0, 0),
            wide: Vec::new(),
            pending_wide: Vec::new(),
        }
    }

    fn visible_cursor(&self) -> Option<(u16, u16)> {
        self.cursor_visible
            .then_some(self.cursor)
            .flatten()
            .map(|pos| (pos.x, pos.y))
    }

    pub(super) fn visible_cursor_element(&self) -> Option<&HtmlElement> {
        let (x, y) = self.visible_cursor()?;
        self.inner.cell_element(x, y)
    }

    pub(super) fn cell_size_css_px(&self) -> (f32, f32) {
        self.inner.cell_size_css_px()
    }

    fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
        self.inner.set_default_colors(fg, bg);
    }

    fn set_wide_classes(inner: &DomBackend, x: u16, y: u16, width: u16, marked: bool) {
        if let Some(span) = inner.cell_element(x, y) {
            let classes = span.class_list();
            if marked {
                let _ = classes.add_1("mr-wide");
            } else {
                let _ = classes.remove_1("mr-wide");
            }
        }
        if x + 1 < width
            && let Some(tail) = inner.cell_element(x + 1, y)
        {
            let classes = tail.class_list();
            if marked {
                let _ = classes.add_1("mr-wide-tail");
            } else {
                let _ = classes.remove_1("mr-wide-tail");
            }
        }
    }

    fn sync_wide_cells(&mut self) {
        let Ok(size) = self.inner.size() else {
            return;
        };
        let width = usize::from(size.width);
        let total = width.saturating_mul(usize::from(size.height));
        if self.grid_size != size {
            self.grid_size = size;
            self.wide.clear();
            self.wide.resize(total, WideState::None);
        }
        if width == 0 || self.pending_wide.is_empty() {
            return;
        }
        let needs_dom = self.pending_wide.iter().any(|&(x, y, kind, _)| {
            let idx = usize::from(y) * width + usize::from(x);
            kind != viewport::CellSpanKind::Normal
                || self.wide.get(idx).copied().unwrap_or(WideState::None) != WideState::None
                || (x > 0
                    && matches!(
                        self.wide.get(idx - 1).copied().unwrap_or(WideState::None),
                        WideState::PictographOverSpace | WideState::PictographSingle
                    ))
        });
        if !needs_dom {
            return;
        }
        for &(x, y, kind, is_space) in &self.pending_wide {
            let idx = usize::from(y) * width + usize::from(x);
            if idx >= self.wide.len() {
                continue;
            }
            let prev = self.wide[idx];
            let next = match kind {
                viewport::CellSpanKind::Normal => WideState::None,
                viewport::CellSpanKind::Wide => {
                    if x + 1 < size.width {
                        WideState::Wide
                    } else {
                        WideState::None
                    }
                }
                viewport::CellSpanKind::WideOverSpace => {
                    if x + 1 < size.width
                        && self
                            .inner
                            .cell_element(x + 1, y)
                            .and_then(|el| el.text_content())
                            .as_deref()
                            == Some(" ")
                    {
                        WideState::PictographOverSpace
                    } else {
                        WideState::PictographSingle
                    }
                }
            };
            if next.is_marked() != prev.is_marked() {
                Self::set_wide_classes(&self.inner, x, y, size.width, next.is_marked());
            }
            self.wide[idx] = next;

            // If a cell immediately to the right of a single-width pictograph changed
            // between `" "` and non-space, update that pictograph's 2-cell span too.
            if x > 0 {
                let left_prev = self.wide[idx - 1];
                if matches!(
                    left_prev,
                    WideState::PictographOverSpace | WideState::PictographSingle
                ) {
                    let left_next = if is_space {
                        WideState::PictographOverSpace
                    } else {
                        WideState::PictographSingle
                    };
                    if left_next.is_marked() != left_prev.is_marked() {
                        Self::set_wide_classes(
                            &self.inner,
                            x - 1,
                            y,
                            size.width,
                            left_next.is_marked(),
                        );
                        self.wide[idx - 1] = left_next;
                    }
                }
            }
        }
    }
}

impl Backend for GridBackend {
    type Error = <DomBackend as Backend>::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a BufferCell)>,
    {
        let Self {
            inner,
            pending_wide,
            ..
        } = self;
        pending_wide.clear();
        let inspected = content.inspect(|&(x, y, cell)| {
            let sym = cell.symbol();
            pending_wide.push((x, y, viewport::cell_span_kind(sym), sym == " "));
        });
        inner.draw(inspected)?;
        self.sync_wide_cells();
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor_visible = false;
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor_visible = true;
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        Ok(self.cursor.unwrap_or_default())
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        let pos = position.into();
        self.cursor = Some(pos);
        self.inner.set_cursor_position(pos)
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.cursor = None;
        self.cursor_visible = false;
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

pub(super) type DefaultCellColors = ((u8, u8, u8), (u8, u8, u8));

impl Shell {
    /// Mirrors the active theme's palette colours to `:root` if `App::theme_rev()` moved.
    pub(super) fn sync_theme(&self) {
        let update = self.app.try_borrow().ok().and_then(|app| {
            let rev = app.theme_rev();
            (self.theme_rev.get() != Some(rev)).then(|| {
                self.theme_rev.set(Some(rev));
                app.page_colors()
            })
        });
        if let Some(colors) = update {
            self.apply_theme_colors(colors);
        }
    }

    pub(super) fn apply_theme_colors(&self, colors: PageColors) {
        dom::apply_page_colors(colors);
        self.apply_default_cell_colors(colors);
        self.keep_page_colors();
    }

    /// Keeps the colours the page starts with next time, for the system in dark and in light
    /// mode: `early.js` gives them to the page before the first paint. The demo writes
    /// nothing.
    fn keep_page_colors(&self) {
        if self.demo {
            return;
        }
        let schemes = [ColorScheme::Dark, ColorScheme::Light];
        let Ok(kept) = self
            .app
            .try_borrow()
            .map(|app| schemes.map(|scheme| app.page_colors_in(scheme).map(page::kept_colors)))
        else {
            return;
        };
        for (scheme, colors) in schemes.into_iter().zip(kept) {
            let key = page::kept_colors_key(scheme);
            // Refused by a full or forbidden storage: that start has the system's colours.
            let _ = match colors {
                Some(colors) => dom::local_set(key, &colors),
                None => dom::local_remove(key),
            };
        }
    }

    pub(super) fn apply_default_cell_colors(&self, colors: PageColors) {
        let next = default_cell_colors(colors, self.color_scheme.get());
        if self.default_colors.get() != next {
            self.default_colors.set(next);
            if let Ok(mut terminal) = self.terminal.try_borrow_mut() {
                terminal.backend_mut().set_default_colors(next.0, next.1);
            }
        }
    }

    /// The grid as it is on the page now, for the pointer's cell.
    pub(crate) fn grid(&self, term: &Element) -> Option<pointer::Grid> {
        let terminal = self.terminal.try_borrow().ok()?;
        let size = terminal.size().ok()?;
        let (cell_width, cell_height) = terminal.backend().cell_size_css_px();
        let rect = term.get_bounding_client_rect();
        let grid = pointer::Grid {
            left: rect.left(),
            top: rect.top(),
            cell_width: f64::from(cell_width),
            cell_height: f64::from(cell_height),
            columns: size.width,
            rows: size.height,
        };
        self.cached_grid.set(Some(grid));
        Some(grid)
    }

    /// Cached grid geometry from the last draw/resize/scroll (zero reflow on `pointermove`).
    pub(crate) fn cached_grid(&self) -> Option<pointer::Grid> {
        self.cached_grid.get()
    }

    /// Refreshes [`Self::cached_grid`] on resize or visual-viewport scroll events.
    pub(crate) fn refresh_cached_grid(&self) {
        if self.stopped() {
            return;
        }
        let (Some((left, top, _, _)), Some((cell_w, cell_h)), Some(size)) =
            (dom::term_rect(), self.cell_metrics.get(), self.told.get())
        else {
            return;
        };
        self.cached_grid.set(Some(pointer::Grid {
            left,
            top,
            cell_width: f64::from(cell_w),
            cell_height: f64::from(cell_h),
            columns: size.width,
            rows: size.height,
        }));
    }

    /// Updates `#term`'s hover cursor class for grid cell `(col, row)` only when the hint
    /// changes (zero DOM writes on steady hover; skips while busy to avoid borrow panics).
    pub(crate) fn update_hover_cursor(&self, col: u16, row: u16) {
        if self.stopped() {
            return;
        }
        self.last_hover_cell.set(Some((col, row)));
        if self.busy.get() {
            return;
        }
        let Ok(app) = self.app.try_borrow() else {
            return;
        };
        let hint = app.cursor_kind_at(col, row);
        drop(app);
        self.set_term_cursor(hint);
    }

    /// Tracks whether a non-touch mouse/pen press is currently held on `#term` so
    /// redraws during a drag preserve the drag-start hover cursor.
    pub(crate) fn set_pointer_held(&self, held: bool) {
        self.pointer_held.set(held);
    }

    /// Resets `#term`'s hover cursor class to the default arrow and clears the resting cell.
    pub(crate) fn reset_hover_cursor(&self) {
        self.last_hover_cell.set(None);
        self.set_term_cursor(CursorHint::Default);
    }

    /// Applies `hint` to `#term` only when it differs from `last_cursor`.
    pub(crate) fn set_term_cursor(&self, hint: CursorHint) {
        if self.last_cursor.replace(hint) == hint {
            return;
        }
        dom::set_term_cursor(hint);
    }
}

fn default_cell_colors(colors: PageColors, scheme: ColorScheme) -> DefaultCellColors {
    let (fallback_fg, fallback_bg) = match scheme {
        ColorScheme::Light => ((0, 0, 0), (244, 241, 234)),
        ColorScheme::Dark => ((220, 215, 186), (22, 22, 29)),
    };
    let fg = colors.fg.map_or(fallback_fg, |[r, g, b]| (r, g, b));
    let bg = colors.bg.map_or(fallback_bg, |[r, g, b]| (r, g, b));
    (fg, bg)
}
