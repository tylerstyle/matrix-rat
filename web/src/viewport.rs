//! Visual viewport tracking and grid dimension geometry (docs/developers/WEB-PHASE-2.md §3, "The
//! grid follows the visual viewport", §6).
//!
//! Mobile browsers (especially iOS Safari) open the soft keyboard over the page and shrink
//! only `window.visualViewport` without firing a `window` `resize`. Pinning `body` to
//! `--vv-width`, `--vv-height`, `--vv-top`, and `--vv-left` at normal scale (and dropping
//! them while pinch-zoomed) keeps the grid, composer, and key bar above the keyboard.

mod after_turn;

use after_turn::AfterTurn;

/// Scale deviation from `1.0` beyond which the page counts as pinch-zoomed and keeps its
/// full layout size instead of shrinking the grid to the zoomed window.
pub const ZOOM_EPSILON: f64 = 0.01;

/// How much height (CSS pixels) has to be missing to treat the on-screen soft keyboard as
/// open: of the visual viewport against the layout viewport ([`soft_keyboard_open`]) or
/// against the page's own height before ([`KeyboardTracker`]).
pub const KEYBOARD_OPEN_THRESHOLD_PX: f64 = 120.0;

/// The part of the screen's height below which a page as wide as the screen is taken to
/// have a soft keyboard under it, when it is first seen at that width with a text field
/// focused (turned while typing). Browser bars alone leave more than four fifths, except on
/// a small phone held sideways, where they stay below [`KEYBOARD_OPEN_THRESHOLD_PX`]; the
/// flattest keyboard (a large tablet held upright) leaves about three quarters.
const KEYBOARD_SCREEN_SHARE: f64 = 0.78;

/// Fixed chrome heights (in CSS pixels) around `#term` inside `body`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ChromeHeights {
    /// Top version/status bar (`#bar`).
    pub top_bar: f64,
    /// Key bar (`#keybar`), `0.0` when hidden.
    pub key_bar: f64,
    /// Native text field row (`#field`), `0.0` when it takes no height.
    pub text_field: f64,
}

impl ChromeHeights {
    /// Total non-grid vertical chrome in CSS pixels, with negative components clamped to
    /// `0.0`.
    pub fn total(self) -> f64 {
        self.top_bar.max(0.0) + self.key_bar.max(0.0) + self.text_field.max(0.0)
    }
}

/// Snapshot of `window.visualViewport` fields, in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualViewportMetrics {
    pub width: f64,
    pub height: f64,
    pub offset_top: f64,
    pub offset_left: f64,
    pub scale: f64,
}

/// CSS custom property values for pinning `body` to the visual viewport (`--vv-width`,
/// `--vv-height`, `--vv-top`, `--vv-left`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportPin {
    pub width: f64,
    pub height: f64,
    pub top: f64,
    pub left: f64,
}

/// Decides how `body` should be pinned to `viewport`.
///
/// Returns `Some(ViewportPin)` at normal scale (`|scale - 1.0| <= ZOOM_EPSILON`), or
/// `None` while pinch-zoomed or when any metric is non-finite or `width`/`height <= 0.0`
/// (in which case the CSS custom properties are removed so `body` keeps its full layout
/// size). Negative rubber-band offsets are clamped to `0.0`.
pub fn viewport_pin(viewport: VisualViewportMetrics) -> Option<ViewportPin> {
    if !viewport.width.is_finite()
        || !viewport.height.is_finite()
        || !viewport.offset_top.is_finite()
        || !viewport.offset_left.is_finite()
        || !viewport.scale.is_finite()
    {
        return None;
    }
    if viewport.width <= 0.0 || viewport.height <= 0.0 {
        return None;
    }
    if (viewport.scale - 1.0).abs() > ZOOM_EPSILON {
        return None;
    }
    Some(ViewportPin {
        width: viewport.width,
        height: viewport.height,
        top: viewport.offset_top.max(0.0),
        left: viewport.offset_left.max(0.0),
    })
}

/// Whether the on-screen soft keyboard appears open (not pinch-zoomed, valid finite
/// dimensions, and `layout_h - metrics.height >= KEYBOARD_OPEN_THRESHOLD_PX`).
pub fn soft_keyboard_open(layout_h: f64, metrics: VisualViewportMetrics) -> bool {
    if !layout_h.is_finite()
        || layout_h <= 0.0
        || !metrics.height.is_finite()
        || metrics.height <= 0.0
        || !metrics.scale.is_finite()
    {
        return false;
    }
    if (metrics.scale - 1.0).abs() > ZOOM_EPSILON {
        return false;
    }
    layout_h - metrics.height >= KEYBOARD_OPEN_THRESHOLD_PX
}

/// What the page looks like at one moment, for [`KeyboardTracker::update`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyboardSample {
    /// Height of the layout viewport.
    pub layout_h: f64,
    pub metrics: VisualViewportMetrics,
    /// Whether a control that brings up the keyboard has the focus.
    pub text_focused: bool,
    /// Width and height of the screen, in either order (iOS never turns them), if known.
    pub screen: Option<(f64, f64)>,
    /// How far the page is scrolled down (`window.scrollY`). Nothing in it scrolls the page
    /// itself, so only the browser does ([`KeyboardTracker::pushed_up`]).
    pub scroll_y: f64,
    /// When it was taken (milliseconds, on a clock that only goes on).
    pub at_ms: f64,
}

impl KeyboardSample {
    /// The screen's height at the page's width, if the page is as wide as the screen.
    fn screen_height(self) -> Option<f64> {
        let (a, b) = self.screen?;
        let (short, long) = (a.min(b), a.max(b));
        if (self.metrics.width - long).abs() <= 1.0 {
            Some(short)
        } else if (self.metrics.width - short).abs() <= 1.0 {
            Some(long)
        } else {
            None
        }
    }
}

/// What [`KeyboardTracker`] has found out about the on-screen soft keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyboardState {
    /// Whether it is open. While the page is pinch-zoomed, as it was before: its sizes say
    /// nothing about a keyboard then.
    pub open: bool,
    /// How often it was seen to open.
    pub openings: u32,
}

/// Tells from one sample to the next whether the on-screen soft keyboard is open. Everything
/// that goes by the keyboard asks the page's one tracker: the margins at the edge that it
/// covers, and what Enter does ([`crate::field::HardwareKeyboard`]).
///
/// Where the keyboard covers only the visual viewport, [`soft_keyboard_open`] sees it at
/// once. Browsers that follow the page's `interactive-widget=resizes-content` (Chrome on
/// Android, web apps on the iOS home screen) shrink the layout viewport along with it, and
/// the two heights stay equal; there, the page's own height before is what tells. And where iOS
/// says too little of its keyboard, `after_turn` knows better.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct KeyboardTracker {
    /// The width `full` was seen at.
    width: f64,
    /// The height without a keyboard.
    full: f64,
    /// The smallest height since the keyboard opened, while it is open.
    low: Option<f64>,
    /// Whether it is taken for open at a width where the height without it was not seen since.
    guessed: bool,
    /// What the last sample at normal scale said.
    state: KeyboardState,
    /// What iOS does not say after a turn.
    after_turn: AfterTurn,
}

/// Whether `height` misses so much of `full`, which may be the whole screen's, that the
/// browser's bars alone cannot be the reason.
fn lower_by_a_keyboard(full: f64, height: f64) -> bool {
    height < full * KEYBOARD_SCREEN_SHARE && full - height >= KEYBOARD_OPEN_THRESHOLD_PX
}

impl KeyboardTracker {
    /// For a page that has just started, in a browser of iOS or in another one.
    pub fn new(ios: bool) -> Self {
        Self {
            after_turn: AfterTurn::new(ios),
            ..Self::default()
        }
    }

    /// Takes the next sample and says whether the page has to leave its edge to an open
    /// keyboard. A pinch-zoomed page and invalid values never count as that, and leave what is
    /// known as it is ([`KeyboardTracker::state`]).
    pub fn update(&mut self, sample: KeyboardSample) -> bool {
        if viewport_pin(sample.metrics).is_none() {
            return false;
        }
        self.follow(sample);
        let told = self.low.is_some() || soft_keyboard_open(sample.layout_h, sample.metrics);
        let left = told.then(|| self.height_left(sample));
        let hidden = self.after_turn.hides_one(sample, self.state.open, left);
        let open = told || hidden;
        if open && !self.state.open {
            self.state.openings = self.state.openings.wrapping_add(1);
        }
        self.state.open = open;
        open
    }

    /// What the samples so far say of the keyboard.
    pub const fn state(&self) -> KeyboardState {
        self.state
    }

    /// How the page should be pinned ([`viewport_pin`]), for a sample already taken
    /// ([`KeyboardTracker::update`]): above the whole keyboard, also where iOS tells only of a
    /// part of it.
    pub fn pin(&self, sample: KeyboardSample) -> Option<ViewportPin> {
        let told = viewport_pin(sample.metrics)?;
        let height = self.after_turn.height(sample).unwrap_or(told.height);
        Some(ViewportPin { height, ..told })
    }

    /// A key was pressed that only a real keyboard has
    /// ([`crate::keys::only_on_a_real_keyboard`]): what the browser says of the sizes is right
    /// again, and what looked like the phone's keyboard is the browser's bars and the strip for a
    /// real one. Returns whether that is news, and the page has to be looked at anew.
    ///
    /// Elsewhere than on iOS some keyboards on the screen have arrows, too. There such a key
    /// speaks only against one that was taken for open by a turn.
    pub fn real_key(&mut self) -> bool {
        let doubted = self.after_turn.trust();
        let taken_for_open = self.low.is_some() && (self.guessed || self.after_turn.on_ios());
        if taken_for_open {
            self.low = None;
            // The next sample says how high the page is without one.
            self.full = 0.0;
        }
        doubted || taken_for_open
    }

    /// Whether the browser pushed the page up although the page made room for the keyboard
    /// itself, for a sample already taken ([`KeyboardTracker::update`]).
    ///
    /// Safari on iOS, in a tab, scrolls the page to show the focused field when the keyboard
    /// opens, by the height its own bars need. The layout viewport has followed
    /// `interactive-widget=resizes-content` by then, so the page ends within the window: the
    /// visual viewport stops there, and an empty strip as high as the scroll stays above the
    /// keyboard. Scrolled back, the visual viewport has the layout viewport's height again.
    /// Where the browser shrinks only the visual viewport, the scroll is what shows the
    /// field, and [`viewport_pin`]'s offset follows it.
    pub fn pushed_up(&self, sample: KeyboardSample) -> bool {
        self.low.is_some()
            && sample.scroll_y.is_finite()
            && sample.scroll_y >= 1.0
            && viewport_pin(sample.metrics).is_some()
            && self.made_room(sample)
    }

    /// Whether the layout viewport is lower by a keyboard than the page was without one.
    /// `full` may be the screen's height (turned while typing), so the browser's bars must
    /// not pass for a keyboard ([`KEYBOARD_SCREEN_SHARE`]).
    fn made_room(&self, sample: KeyboardSample) -> bool {
        sample.layout_h.is_finite()
            && sample.layout_h > 0.0
            && lower_by_a_keyboard(self.full, sample.layout_h)
    }

    /// The height the keyboard leaves: of the visual viewport, or of the layout viewport
    /// where that made room and a push ([`Self::pushed_up`]) hides a part of it.
    fn height_left(&self, sample: KeyboardSample) -> f64 {
        if self.made_room(sample) {
            sample.metrics.height.max(sample.layout_h)
        } else {
            sample.metrics.height
        }
    }

    /// Whether `height` says that the keyboard is gone, which left `low` at the least. More
    /// height alone does not, while a keyboard's is still missing: a browser may tell of a turn
    /// in steps, the new width with the old keyboard's height first.
    fn is_back(&self, low: f64, height: f64) -> bool {
        self.full - height < KEYBOARD_OPEN_THRESHOLD_PX
            || (height - low >= KEYBOARD_OPEN_THRESHOLD_PX
                && !lower_by_a_keyboard(self.full, height))
    }

    fn follow(&mut self, sample: KeyboardSample) {
        let height = sample.metrics.height;
        if (sample.metrics.width - self.width).abs() > 0.5 {
            // Turned, or a window of another size. A keyboard that was closed before is not open
            // for that, or a real one would pass for it: on a tablet held sideways the browser's
            // bars and the strip for a real keyboard can take as much as it does. Only what iOS
            // said of it may have been too little.
            let may_be_open = self.low.is_some()
                || (sample.text_focused && (self.width == 0.0 || self.after_turn.doubted()));
            self.width = sample.metrics.width;
            let open = match sample.screen_height() {
                // As wide as the screen: its height says what is missing.
                Some(screen) => {
                    self.full = screen;
                    may_be_open && lower_by_a_keyboard(screen, height)
                }
                // A part of the screen: an open keyboard stays open unless the height is back.
                None => self.low.is_some_and(|low| !self.is_back(low, height)),
            };
            self.low = open.then(|| self.height_left(sample));
            self.guessed = open;
            if !open {
                self.full = height;
            }
            return;
        }
        match self.low {
            // Open until the height comes back, not until the focus goes: the keyboard's way
            // down takes a moment, and another field may take the focus before it is gone.
            Some(low) => {
                let height = self.height_left(sample);
                if self.is_back(low, height) {
                    self.low = None;
                    self.full = height;
                } else {
                    self.low = Some(low.min(height));
                }
            }
            None if sample.text_focused => {
                self.full = self.full.max(height);
                if self.full - height >= KEYBOARD_OPEN_THRESHOLD_PX {
                    self.low = Some(self.height_left(sample));
                    self.guessed = false;
                }
            }
            // No keyboard without a text field: a window made lower, a split screen.
            None => self.full = height,
        }
    }
}

/// How often in a row a page that was pushed up is scrolled back before it is left alone
/// (the pin's offset then shows what the browser shows). The push can come more than once
/// while the keyboard moves; a browser that insists must not be asked on every beat.
pub const PUSH_BACK_TRIES: u8 = 8;

/// Counts the tries to scroll a pushed page back ([`KeyboardTracker::pushed_up`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PushBack {
    tries: u8,
}

impl PushBack {
    /// Whether to scroll the page back now. A page that is not pushed starts the count anew.
    pub fn take(&mut self, pushed_up: bool) -> bool {
        if !pushed_up {
            self.tries = 0;
            return false;
        }
        if self.tries >= PUSH_BACK_TRIES {
            return false;
        }
        self.tries += 1;
        true
    }
}

/// Whether transitioning from `before` to `after` changes the pinned container's width or
/// height (or enters/leaves pinch-zoom) and therefore requires dispatching a `window`
/// `resize` event so ratzilla re-measures `#term`.
///
/// Offset-only pans (`top` / `left` changed while `width` and `height` stayed equal)
/// return `false` so ratzilla does not tear down the grid unnecessarily.
pub fn size_changed(before: Option<ViewportPin>, after: Option<ViewportPin>) -> bool {
    match (before, after) {
        (None, None) => false,
        (Some(prev), Some(next)) => prev.width != next.width || prev.height != next.height,
        (Some(_), None) | (None, Some(_)) => true,
    }
}

/// How long after `#field-text` or `#field-secret` loses the focus the pin is checked again
/// (milliseconds): the keyboard's way down takes a moment, and iOS standalone web apps
/// sometimes end it without a last `visualViewport` `resize`. Twice, as that moment's
/// length varies; the shell's beat (250 ms) catches whatever comes later.
pub const SETTLE_AFTER_BLUR_MS: [u64; 2] = [150, 400];

/// What a sample of the visual viewport asks of the page, against the pin written last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinChange {
    /// The pin written last still holds: nothing is written.
    Unchanged,
    /// Write the new pin; the grid keeps its size (an offset-only pan).
    Moved,
    /// Write the new pin and dispatch `resize` on `window`, so ratzilla measures `#term`
    /// again ([`size_changed`]).
    Resized,
}

/// The pin last written to `:root` (`--vv-*`), kept in one place for the visual
/// viewport's listeners and for the checks that ask again without an event (the shell's
/// beat, the settle checks after the text field's blur).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PinTracker {
    last: Option<ViewportPin>,
}

impl PinTracker {
    /// A tracker for `initial`, the pin written when the page started.
    pub fn new(initial: Option<ViewportPin>) -> Self {
        Self { last: initial }
    }

    /// The pin written last.
    pub fn last(self) -> Option<ViewportPin> {
        self.last
    }

    /// Takes `next` as the pin now (to be) written and says what changed since the last.
    /// [`viewport_pin`] gives no NaN, so a steady viewport compares equal every time.
    pub fn update(&mut self, next: Option<ViewportPin>) -> PinChange {
        let before = std::mem::replace(&mut self.last, next);
        if before == next {
            PinChange::Unchanged
        } else if size_changed(before, next) {
            PinChange::Resized
        } else {
            PinChange::Moved
        }
    }
}

/// Computes the terminal grid dimensions `(columns, rows)` that fit inside a visual
/// viewport of `(viewport_width, viewport_height)` after subtracting `chrome`, given a
/// single cell's `(cell_width, cell_height)` in CSS pixels.
///
/// Matches ratzilla's `DomBackend::calculate_size` (`floor(available / cell)`, clamped to
/// `0..=u16::MAX`). Returns `(0, 0)` if any dimension or chrome height is non-finite or
/// if the viewport or cell size is non-positive. When `chrome` consumes the entire
/// viewport height, `rows` is `0`.
pub fn grid_size(
    viewport_width: f64,
    viewport_height: f64,
    chrome: ChromeHeights,
    cell_width: f64,
    cell_height: f64,
) -> (u16, u16) {
    if !viewport_width.is_finite()
        || !viewport_height.is_finite()
        || !cell_width.is_finite()
        || !cell_height.is_finite()
        || !chrome.top_bar.is_finite()
        || !chrome.key_bar.is_finite()
        || !chrome.text_field.is_finite()
    {
        return (0, 0);
    }
    if viewport_width <= 0.0 || viewport_height <= 0.0 || cell_width <= 0.0 || cell_height <= 0.0 {
        return (0, 0);
    }
    let avail_height = (viewport_height - chrome.total()).max(0.0);
    let cols = (viewport_width / cell_width).floor();
    let rows = (avail_height / cell_height).floor();
    (clamp_u16(cols), clamp_u16(rows))
}

fn clamp_u16(value: f64) -> u16 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else if value >= f64::from(u16::MAX) {
        u16::MAX
    } else {
        value as u16
    }
}

/// How a single terminal cell's glyph spans columns in ratzilla's DOM grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellSpanKind {
    /// Ordinary 1-cell glyph (ASCII, box drawing, half-blocks, braille spinner, etc.).
    Normal,
    /// Full-width 2-cell glyph (`unicode-width == 2`: standard emoji, CJK). Ratzilla
    /// empties the following cell `x + 1`.
    Wide,
    /// Single-width supplementary-plane pictograph/emoji (e.g. `🖼` U+1F5BC without
    /// U+FE0F) that `unicode-width` measures as 1 cell while Apple Color Emoji renders at
    /// full 2-cell emoji width. Drawn across 2 cells when followed by a blank space.
    WideOverSpace,
}

/// Classifies a ratatui cell symbol for DOM grid column locking.
pub fn cell_span_kind(symbol: &str) -> CellSpanKind {
    if symbol.len() <= 1 {
        return CellSpanKind::Normal;
    }
    if matrix_rat_engine::engine::display_width(symbol) == 2 {
        return CellSpanKind::Wide;
    }
    if symbol.chars().next().is_some_and(|ch| ch >= '\u{1F000}') {
        return CellSpanKind::WideOverSpace;
    }
    CellSpanKind::Normal
}

/// Scale factor (`0.5..=1.0`) applied to 2-cell emoji/wide spans (`--mr-wide-scale`) so
/// fallback emoji fonts wider or taller than two `MatrixRatMono` cells (such as Apple
/// Color Emoji on iOS) fit cleanly inside `2 * cell_w × cell_h` without overflowing.
pub fn wide_glyph_scale(cell_w: f32, cell_h: f32, glyph_w: f32, glyph_h: f32) -> f32 {
    if !(cell_w.is_finite()
        && cell_h.is_finite()
        && glyph_w.is_finite()
        && glyph_h.is_finite()
        && cell_w > 0.0
        && cell_h > 0.0
        && glyph_w > 0.0
        && glyph_h > 0.0)
    {
        return 1.0;
    }
    let sx = (cell_w * 2.0) / glyph_w;
    let sy = cell_h / glyph_h;
    sx.min(sy).clamp(0.5, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL_W: f64 = 9.0;
    const CELL_H: f64 = 18.0;

    fn vv(
        width: f64,
        height: f64,
        offset_top: f64,
        offset_left: f64,
        scale: f64,
    ) -> VisualViewportMetrics {
        VisualViewportMetrics {
            width,
            height,
            offset_top,
            offset_left,
            scale,
        }
    }

    #[test]
    fn grid_size_computes_columns_and_rows_with_and_without_chrome() {
        let desktop = ChromeHeights {
            top_bar: 20.0,
            key_bar: 0.0,
            text_field: 0.0,
        };
        // 1280 / 9 = 142.22 -> 142 cols; (800 - 20) / 18 = 43.33 -> 43 rows.
        assert_eq!(grid_size(1280.0, 800.0, desktop, CELL_W, CELL_H), (142, 43));

        // Phone portrait with top bar (20 px) + key bar (44 px).
        let phone = ChromeHeights {
            top_bar: 20.0,
            key_bar: 44.0,
            text_field: 0.0,
        };
        // 390 / 9 = 43.33 -> 43 cols; (844 - 64) / 18 = 43.33 -> 43 rows.
        assert_eq!(grid_size(390.0, 844.0, phone, CELL_W, CELL_H), (43, 43));
        // Soft keyboard opens, shrinking visual viewport height to 440 px:
        // (440 - 64) / 18 = 20.88 -> 20 rows (fewer rows, still room for messages + composer).
        assert_eq!(grid_size(390.0, 440.0, phone, CELL_W, CELL_H), (43, 20));

        // With the visible text field (52 px) added: (440 - 116) / 18 = 18.0 -> 18 rows.
        let with_field = ChromeHeights {
            text_field: 52.0,
            ..phone
        };
        assert_eq!(
            grid_size(390.0, 440.0, with_field, CELL_W, CELL_H),
            (43, 18)
        );
    }

    #[test]
    fn grid_size_guards_invalid_and_extreme_dimensions() {
        let chrome = ChromeHeights {
            top_bar: 20.0,
            key_bar: 44.0,
            text_field: 0.0,
        };
        // Chrome taller than the viewport leaves 0 rows, not underflow or panic.
        assert_eq!(grid_size(390.0, 50.0, chrome, CELL_W, CELL_H), (43, 0));
        assert_eq!(grid_size(390.0, 64.0, chrome, CELL_W, CELL_H), (43, 0));

        // Zero, negative, NaN and infinite viewport or cell sizes return (0, 0).
        for (vw, vh, cw, ch) in [
            (0.0, 800.0, CELL_W, CELL_H),
            (800.0, 0.0, CELL_W, CELL_H),
            (-10.0, 800.0, CELL_W, CELL_H),
            (800.0, -10.0, CELL_W, CELL_H),
            (800.0, 600.0, 0.0, CELL_H),
            (800.0, 600.0, CELL_W, 0.0),
            (800.0, 600.0, -1.0, CELL_H),
            (f64::NAN, 600.0, CELL_W, CELL_H),
            (800.0, f64::INFINITY, CELL_W, CELL_H),
            (800.0, 600.0, f64::NAN, CELL_H),
            (800.0, 600.0, CELL_W, f64::INFINITY),
        ] {
            assert_eq!(grid_size(vw, vh, chrome, cw, ch), (0, 0));
        }

        // Non-finite chrome heights return (0, 0); negative chrome components clamp to 0.
        assert_eq!(
            grid_size(
                800.0,
                600.0,
                ChromeHeights {
                    top_bar: f64::NAN,
                    ..chrome
                },
                CELL_W,
                CELL_H,
            ),
            (0, 0)
        );
        assert_eq!(
            grid_size(
                90.0,
                180.0,
                ChromeHeights {
                    top_bar: -20.0,
                    key_bar: 0.0,
                    text_field: 0.0,
                },
                CELL_W,
                CELL_H,
            ),
            (10, 10)
        );

        // Huge viewports saturate at u16::MAX rather than wrapping.
        assert_eq!(
            grid_size(1e9, 1e9, ChromeHeights::default(), 1.0, 1.0),
            (u16::MAX, u16::MAX)
        );
    }

    #[test]
    fn viewport_pin_follows_normal_scale_and_drops_while_pinch_zoomed() {
        let normal = viewport_pin(vv(390.0, 440.0, 24.0, 0.0, 1.0));
        assert_eq!(
            normal,
            Some(ViewportPin {
                width: 390.0,
                height: 440.0,
                top: 24.0,
                left: 0.0,
            })
        );
        // Tiny sub-percent scale jitter stays pinned.
        assert!(viewport_pin(vv(390.0, 440.0, 0.0, 0.0, 1.005)).is_some());
        assert!(viewport_pin(vv(390.0, 440.0, 0.0, 0.0, 0.995)).is_some());

        // Pinch-zoomed in or out drops the pin so body keeps full layout size.
        assert_eq!(viewport_pin(vv(195.0, 422.0, 100.0, 50.0, 2.0)), None);
        assert_eq!(viewport_pin(vv(500.0, 900.0, 0.0, 0.0, 0.8)), None);

        // Negative rubber-band offsets clamp to 0.
        assert_eq!(
            viewport_pin(vv(390.0, 844.0, -12.0, -4.0, 1.0)),
            Some(ViewportPin {
                width: 390.0,
                height: 844.0,
                top: 0.0,
                left: 0.0,
            })
        );

        // Non-finite or non-positive metrics drop the pin.
        assert_eq!(viewport_pin(vv(0.0, 844.0, 0.0, 0.0, 1.0)), None);
        assert_eq!(viewport_pin(vv(390.0, 0.0, 0.0, 0.0, 1.0)), None);
        assert_eq!(viewport_pin(vv(390.0, f64::NAN, 0.0, 0.0, 1.0)), None);
        assert_eq!(viewport_pin(vv(390.0, 844.0, 0.0, 0.0, f64::NAN)), None);
    }

    #[test]
    fn size_changed_ignores_offset_only_scroll_and_flags_size_or_zoom_changes() {
        let base = ViewportPin {
            width: 390.0,
            height: 844.0,
            top: 0.0,
            left: 0.0,
        };
        let full = Some(base);
        let panned = Some(ViewportPin {
            top: 40.0,
            left: 10.0,
            ..base
        });
        let keyboard_open = Some(ViewportPin {
            height: 440.0,
            ..base
        });
        let rotated = Some(ViewportPin {
            width: 844.0,
            height: 390.0,
            top: 0.0,
            left: 0.0,
        });

        assert!(!size_changed(full, panned));
        assert!(size_changed(full, keyboard_open));
        assert!(size_changed(full, rotated));
        assert!(size_changed(full, None));
        assert!(!size_changed(None, None));
        assert!(size_changed(None, full));
    }

    #[test]
    fn a_keyboard_gone_without_a_last_resize_event_is_found_by_the_next_check() {
        let full = viewport_pin(vv(390.0, 844.0, 0.0, 0.0, 1.0));
        let keyboard = viewport_pin(vv(390.0, 440.0, 12.0, 0.0, 1.0));
        // The keyboard opened: its `visualViewport` `resize` wrote the short pin.
        let mut pins = PinTracker::new(full);
        assert_eq!(pins.update(keyboard), PinChange::Resized);
        assert_eq!(pins.last(), keyboard);
        // It went away, and no event said so: until 1.6.1 nothing asked again, and the
        // short pin stayed (a blank band the keyboard's height under the grid). The next
        // check finds the full height and asks for the pin and a `resize`.
        assert_eq!(pins.update(full), PinChange::Resized);
        assert_eq!(pins.last(), full);
    }

    #[test]
    fn a_steady_viewport_asks_for_no_writes_at_all() {
        let metrics = vv(390.0, 844.0, 0.0, 0.0, 1.0);
        let mut pins = PinTracker::new(viewport_pin(metrics));
        for _ in 0..8 {
            assert_eq!(pins.update(viewport_pin(metrics)), PinChange::Unchanged);
        }
        // Pinch-zoomed (no pin): also steady, however it pans.
        let mut zoomed = PinTracker::new(viewport_pin(vv(195.0, 422.0, 0.0, 0.0, 2.0)));
        assert_eq!(zoomed.last(), None);
        assert_eq!(
            zoomed.update(viewport_pin(vv(195.0, 422.0, 300.0, 90.0, 2.0))),
            PinChange::Unchanged
        );
        // Sub-percent scale jitter keeps the same pin.
        let mut jitter = PinTracker::new(viewport_pin(metrics));
        assert_eq!(
            jitter.update(viewport_pin(vv(390.0, 844.0, 0.0, 0.0, 1.004))),
            PinChange::Unchanged
        );
        // NaN metrics give no pin, and a second NaN sample is no change either.
        let mut broken = PinTracker::new(viewport_pin(metrics));
        let nan = viewport_pin(vv(f64::NAN, 844.0, 0.0, 0.0, 1.0));
        assert_eq!(broken.update(nan), PinChange::Resized);
        assert_eq!(broken.update(nan), PinChange::Unchanged);
    }

    #[test]
    fn an_offset_only_pan_moves_the_pin_without_a_resize_and_zoom_resizes() {
        let mut pins = PinTracker::new(viewport_pin(vv(390.0, 440.0, 0.0, 0.0, 1.0)));
        assert_eq!(
            pins.update(viewport_pin(vv(390.0, 440.0, 48.0, 0.0, 1.0))),
            PinChange::Moved
        );
        assert_eq!(
            pins.update(viewport_pin(vv(390.0, 440.0, 48.0, 0.0, 1.0))),
            PinChange::Unchanged
        );
        // Entering and leaving pinch-zoom: the pin goes and comes back, with a `resize`.
        assert_eq!(
            pins.update(viewport_pin(vv(195.0, 220.0, 0.0, 0.0, 2.0))),
            PinChange::Resized
        );
        assert_eq!(
            pins.update(viewport_pin(vv(390.0, 440.0, 0.0, 0.0, 1.0))),
            PinChange::Resized
        );
        // A tracker that starts without a pin (no visual viewport yet) takes the first.
        let mut fresh = PinTracker::default();
        assert_eq!(
            fresh.update(viewport_pin(vv(390.0, 844.0, 0.0, 0.0, 1.0))),
            PinChange::Resized
        );
    }

    #[test]
    fn cell_span_kind_classifies_ascii_wide_braille_and_pictographs() {
        assert_eq!(cell_span_kind(""), CellSpanKind::Normal);
        assert_eq!(cell_span_kind(" "), CellSpanKind::Normal);
        assert_eq!(cell_span_kind("a"), CellSpanKind::Normal);
        assert_eq!(cell_span_kind("│"), CellSpanKind::Normal);
        assert_eq!(cell_span_kind("▀"), CellSpanKind::Normal);
        assert_eq!(cell_span_kind("⠋"), CellSpanKind::Normal);
        assert_eq!(cell_span_kind("—"), CellSpanKind::Normal);
        assert_eq!(cell_span_kind("←"), CellSpanKind::Normal);

        assert_eq!(cell_span_kind("😀"), CellSpanKind::Wide);
        assert_eq!(cell_span_kind("📎"), CellSpanKind::Wide);
        assert_eq!(cell_span_kind("🙂"), CellSpanKind::Wide);
        assert_eq!(cell_span_kind("🔒"), CellSpanKind::Wide);
        assert_eq!(cell_span_kind("你"), CellSpanKind::Wide);
        assert_eq!(cell_span_kind("好"), CellSpanKind::Wide);
        assert_eq!(cell_span_kind("☰"), CellSpanKind::Wide);

        // U+1F5BC FRAMED PICTURE (without U+FE0F): unicode-width is 1, while Apple Color
        // Emoji renders it at full 2-cell emoji width.
        assert_eq!(cell_span_kind("🖼"), CellSpanKind::WideOverSpace);
    }

    #[test]
    fn wide_glyph_scale_fits_oversized_emoji_without_upscaling() {
        // Emoji already fits inside 2 cells -> 1.0 (no shrink or upscale).
        assert_eq!(wide_glyph_scale(9.0, 18.0, 18.0, 18.0), 1.0);
        assert_eq!(wide_glyph_scale(9.0, 18.0, 14.0, 15.0), 1.0);

        // Apple Color Emoji wider and taller than 2 cells (9.03x17.5 -> 20.5x21.0):
        // min(18.06 / 20.5 = 0.881, 17.5 / 21.0 = 0.8333) -> 0.8333.
        let ios = wide_glyph_scale(9.03, 17.5, 20.5, 21.0);
        assert!((ios - (17.5 / 21.0)).abs() < 1e-4, "ios scale={ios}");

        // Extreme outlier clamps at 0.5; invalid inputs return 1.0.
        assert_eq!(wide_glyph_scale(9.0, 18.0, 60.0, 60.0), 0.5);
        assert_eq!(wide_glyph_scale(0.0, 18.0, 20.0, 20.0), 1.0);
        assert_eq!(wide_glyph_scale(9.0, f32::NAN, 20.0, 20.0), 1.0);
    }

    /// A sample whose layout viewport is as high as the visual one, on a 402x874 phone.
    fn resized(width: f64, height: f64, text_focused: bool) -> KeyboardSample {
        KeyboardSample {
            layout_h: height,
            metrics: vv(width, height, 0.0, 0.0, 1.0),
            text_focused,
            screen: Some((402.0, 874.0)),
            scroll_y: 0.0,
            at_ms: 0.0,
        }
    }

    /// The same with the page moved up by `by`, which hides as much of the visual viewport.
    fn moved_up(width: f64, height: f64, by: f64) -> KeyboardSample {
        KeyboardSample {
            metrics: vv(width, height - by, by, 0.0, 1.0),
            scroll_y: by,
            ..resized(width, height, true)
        }
    }

    #[test]
    fn a_page_moved_up_after_it_made_room_is_scrolled_back() {
        // Measured in a tab of Safari on an iPhone: 714 px without the keyboard; with it a
        // layout viewport of 384, scrolled by 98, and a visual viewport of 286 at 98.
        // Scrolled back by hand, the visual viewport has 384 again.
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 714.0, false));
        assert!(!keyboard.pushed_up(resized(402.0, 714.0, false)));
        assert!(keyboard.update(moved_up(402.0, 384.0, 98.0)));
        assert!(keyboard.pushed_up(moved_up(402.0, 384.0, 98.0)));
        assert!(keyboard.update(resized(402.0, 384.0, true)));
        assert!(!keyboard.pushed_up(resized(402.0, 384.0, true)));
        // What the move hid does not count as the keyboard's: a lower keyboard still is one,
        // and its end is seen as ever.
        assert!(keyboard.update(resized(402.0, 428.0, true)));
        assert!(keyboard.update(moved_up(402.0, 428.0, 98.0)));
        assert!(keyboard.pushed_up(moved_up(402.0, 428.0, 98.0)));
        assert!(!keyboard.update(resized(402.0, 714.0, false)));
        // Moved while the phone is turned.
        assert!(keyboard.update(moved_up(402.0, 384.0, 98.0)));
        assert!(keyboard.update(moved_up(874.0, 150.0, 40.0)));
        assert!(keyboard.pushed_up(moved_up(874.0, 150.0, 40.0)));
        assert!(!keyboard.update(resized(874.0, 340.0, true)));
    }

    #[test]
    fn a_page_that_made_no_room_or_is_zoomed_keeps_its_scroll() {
        // The keyboard covers the page, and the scroll is what shows the field.
        let over = KeyboardSample {
            layout_h: 714.0,
            metrics: vv(402.0, 384.0, 330.0, 0.0, 1.0),
            scroll_y: 330.0,
            ..resized(402.0, 714.0, true)
        };
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 714.0, false));
        assert!(keyboard.update(over));
        assert!(!keyboard.pushed_up(over));

        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 714.0, false));
        assert!(keyboard.update(resized(402.0, 384.0, true)));
        for sample in [
            KeyboardSample {
                metrics: vv(201.0, 143.0, 98.0, 0.0, 2.0),
                ..moved_up(402.0, 384.0, 98.0)
            },
            KeyboardSample {
                scroll_y: f64::NAN,
                ..moved_up(402.0, 384.0, 98.0)
            },
            KeyboardSample {
                layout_h: f64::NAN,
                ..moved_up(402.0, 384.0, 98.0)
            },
            KeyboardSample {
                scroll_y: 0.4,
                ..resized(402.0, 384.0, true)
            },
        ] {
            assert!(!keyboard.pushed_up(sample), "{sample:?}");
        }
        // Turned while typing, there and back: only the screen's height is known then, and the
        // browser's bars, which the layout leaves out too, are not the keyboard.
        let turned = |width: f64, layout_h: f64, height: f64| KeyboardSample {
            layout_h,
            metrics: vv(width, height, layout_h - height, 0.0, 1.0),
            scroll_y: layout_h - height,
            ..resized(width, height, true)
        };
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 714.0, false));
        assert!(keyboard.update(turned(402.0, 714.0, 384.0)));
        assert!(keyboard.update(turned(874.0, 340.0, 150.0)));
        assert!(!keyboard.pushed_up(turned(874.0, 340.0, 150.0)));
        assert!(keyboard.update(turned(402.0, 714.0, 384.0)));
        assert!(!keyboard.pushed_up(turned(402.0, 714.0, 384.0)));
        assert!(!keyboard.update(resized(402.0, 714.0, true)));
        assert!(!keyboard.update(resized(402.0, 714.0, false)));
        // Without a keyboard nothing is scrolled, whatever moved the page.
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 714.0, false));
        keyboard.update(resized(402.0, 384.0, false));
        assert!(!keyboard.pushed_up(moved_up(402.0, 384.0, 98.0)));
    }

    #[test]
    fn a_browser_that_insists_on_its_scroll_is_left_alone_until_it_ends() {
        let mut back = PushBack::default();
        assert!(!back.take(false));
        for _ in 0..PUSH_BACK_TRIES {
            assert!(back.take(true));
        }
        assert!(!back.take(true));
        assert!(!back.take(true));
        assert!(!back.take(false));
        assert!(back.take(true));
    }

    #[test]
    fn a_keyboard_that_shrinks_the_layout_too_counts_as_open() {
        // Measured in a web app on the iOS home screen: 812 px without the keyboard, 416
        // with it, for the layout viewport and the visual one alike.
        let mut keyboard = KeyboardTracker::default();
        assert!(!keyboard.update(resized(402.0, 812.0, false)));
        assert!(!keyboard.update(resized(402.0, 812.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        // Its row of suggestions comes and goes.
        assert!(keyboard.update(resized(402.0, 372.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert!(!keyboard.update(resized(402.0, 812.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert!(!keyboard.update(resized(402.0, 812.0, false)));
    }

    #[test]
    fn the_keyboard_stays_open_while_the_focus_moves_from_one_field_to_the_next() {
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 812.0, false));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, false)));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, false)));
        assert!(!keyboard.update(resized(402.0, 812.0, false)));
    }

    #[test]
    fn turning_the_phone_while_typing_keeps_the_keyboard_open() {
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 812.0, false));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert!(keyboard.update(resized(874.0, 150.0, true)));
        assert!(!keyboard.update(resized(874.0, 402.0, true)));
        assert!(keyboard.update(resized(874.0, 150.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert!(!keyboard.update(resized(402.0, 812.0, false)));
        // Turned with a field focused and no keyboard on the screen (a real one is
        // connected), with the browser's bars taking their part.
        assert!(!keyboard.update(resized(874.0, 340.0, true)));
        assert!(!keyboard.update(resized(402.0, 714.0, true)));
    }

    #[test]
    fn a_lower_window_is_not_a_keyboard() {
        // Without a text field focused: a split screen, a window made lower.
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 812.0, false));
        assert!(!keyboard.update(resized(402.0, 500.0, false)));
        // A field takes the focus there: still none until the height shrinks again, and
        // none once it is back at the half of the screen.
        assert!(!keyboard.update(resized(402.0, 500.0, true)));
        assert!(keyboard.update(resized(402.0, 200.0, true)));
        assert!(!keyboard.update(resized(402.0, 500.0, true)));
        assert!(!keyboard.update(resized(402.0, 500.0, false)));
    }

    #[test]
    fn a_window_narrower_than_the_screen_keeps_the_keyboard_through_a_new_width() {
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(600.0, 700.0, false));
        assert!(keyboard.update(resized(600.0, 400.0, true)));
        assert!(keyboard.update(resized(500.0, 420.0, true)));
        assert!(!keyboard.update(resized(500.0, 700.0, true)));
        // Another width without a keyboard is no reason to see one.
        assert!(!keyboard.update(resized(700.0, 300.0, true)));
    }

    #[test]
    fn a_keyboard_that_goes_while_the_window_gets_another_width_is_gone() {
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(600.0, 700.0, false));
        assert!(keyboard.update(resized(600.0, 400.0, true)));
        assert!(!keyboard.update(resized(620.0, 700.0, false)));
        assert!(!keyboard.update(resized(620.0, 700.0, true)));
        assert!(keyboard.update(resized(620.0, 400.0, true)));
        // Also when the height does not come back in full.
        assert!(!keyboard.update(resized(640.0, 560.0, true)));
    }

    #[test]
    fn browser_bars_on_a_small_phone_held_sideways_are_no_keyboard() {
        let small = |width: f64, height: f64| KeyboardSample {
            screen: Some((360.0, 800.0)),
            ..resized(width, height, true)
        };
        let mut keyboard = KeyboardTracker::default();
        assert!(!keyboard.update(small(360.0, 700.0)));
        for _ in 0..3 {
            assert!(!keyboard.update(small(800.0, 260.0)));
        }
        // Nor after its keyboard was open, and is gone as it is turned.
        assert!(!keyboard.update(small(360.0, 700.0)));
        assert!(keyboard.update(small(360.0, 400.0)));
        assert!(!keyboard.update(small(360.0, 700.0)));
        assert!(!keyboard.update(small(800.0, 260.0)));
        // A large tablet held upright has a flat keyboard, seen when it is turned.
        let tablet = |width: f64, height: f64| KeyboardSample {
            screen: Some((1024.0, 1366.0)),
            ..resized(width, height, true)
        };
        let mut keyboard = KeyboardTracker::default();
        assert!(!keyboard.update(tablet(1366.0, 1000.0)));
        assert!(keyboard.update(tablet(1366.0, 560.0)));
        assert!(keyboard.update(tablet(1024.0, 1026.0)));
        assert!(!keyboard.update(tablet(1024.0, 1342.0)));
    }

    #[test]
    fn a_turn_that_the_browser_tells_of_in_steps_keeps_the_keyboard_open() {
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 812.0, false));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        // Sideways with the keyboard's height from upright, then with its own.
        assert!(keyboard.update(resized(874.0, 6.0, true)));
        assert!(keyboard.update(resized(874.0, 150.0, true)));
        // And upright again with the height from sideways first.
        assert!(keyboard.update(resized(402.0, 150.0, true)));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        assert_eq!(keyboard.state().openings, 1);
        assert!(!keyboard.update(resized(402.0, 714.0, true)));
    }

    #[test]
    fn a_keyboard_that_gets_much_lower_is_still_open() {
        // Its emoji with a search field, and its letters again.
        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 812.0, false));
        assert!(keyboard.update(resized(402.0, 290.0, true)));
        assert!(keyboard.update(resized(402.0, 430.0, true)));
        assert!(!keyboard.update(resized(402.0, 812.0, true)));
    }

    #[test]
    fn who_types_on_a_real_keyboard_alone_sees_no_other_one_open_by_turning_a_tablet() {
        // The browser's bars and the strip for a real keyboard together take a good quarter of
        // the height sideways.
        let tablet = |width: f64, height: f64| KeyboardSample {
            screen: Some((800.0, 1280.0)),
            ..resized(width, height, true)
        };
        let mut keyboard = KeyboardTracker::default();
        for _ in 0..2 {
            assert!(!keyboard.update(tablet(800.0, 1062.0)));
            assert!(!keyboard.update(tablet(1280.0, 582.0)));
        }
        assert_eq!(keyboard.state(), KeyboardState::default());
        // The one on the screen is seen as ever when it opens, and is no reason either once it
        // has gone.
        assert!(keyboard.update(tablet(1280.0, 330.0)));
        assert!(keyboard.update(tablet(800.0, 760.0)));
        assert!(!keyboard.update(tablet(800.0, 1062.0)));
        assert!(!keyboard.update(tablet(1280.0, 582.0)));
        assert_eq!(keyboard.state().openings, 1);
    }

    #[test]
    fn a_zoomed_page_leaves_what_is_known_of_the_keyboard_and_each_opening_counts() {
        let zoomed = KeyboardSample {
            metrics: vv(201.0, 208.0, 0.0, 0.0, 2.0),
            ..resized(402.0, 416.0, true)
        };
        let mut keyboard = KeyboardTracker::default();
        for openings in 1..=3 {
            keyboard.update(resized(402.0, 812.0, true));
            assert!(!keyboard.state().open);
            keyboard.update(resized(402.0, 416.0, true));
            keyboard.update(resized(402.0, 372.0, true));
            let open = KeyboardState {
                open: true,
                openings,
            };
            assert_eq!(keyboard.state(), open);
            // The page has its full size then, and its edge to itself.
            assert!(!keyboard.update(zoomed));
            assert_eq!(keyboard.state(), open);
            assert!(keyboard.update(resized(402.0, 416.0, true)));
            assert_eq!(keyboard.state(), open);
        }
    }

    #[test]
    fn a_keyboard_over_the_layout_is_seen_as_before_and_zoom_and_bad_values_change_nothing() {
        let mut keyboard = KeyboardTracker::default();
        let over = |height: f64, scale: f64| KeyboardSample {
            layout_h: 844.0,
            metrics: vv(390.0, height, 0.0, 0.0, scale),
            text_focused: false,
            screen: None,
            scroll_y: 0.0,
            at_ms: 0.0,
        };
        assert!(!keyboard.update(over(844.0, 1.0)));
        assert!(keyboard.update(over(440.0, 1.0)));
        assert!(!keyboard.update(over(844.0, 1.0)));

        let mut keyboard = KeyboardTracker::default();
        keyboard.update(resized(402.0, 812.0, false));
        assert!(keyboard.update(resized(402.0, 416.0, true)));
        let known = keyboard;
        assert!(!keyboard.update(over(220.0, 2.0)));
        assert!(!keyboard.update(over(f64::NAN, 1.0)));
        assert!(!keyboard.update(over(0.0, 1.0)));
        assert_eq!(keyboard, known);
        assert!(keyboard.update(resized(402.0, 416.0, true)));
    }

    #[test]
    fn soft_keyboard_open_checks_threshold_zoom_and_invalid_values() {
        assert!(!soft_keyboard_open(844.0, vv(390.0, 844.0, 0.0, 0.0, 1.0)));
        assert!(!soft_keyboard_open(844.0, vv(390.0, 725.0, 0.0, 0.0, 1.0)));
        assert!(soft_keyboard_open(844.0, vv(390.0, 724.0, 0.0, 0.0, 1.0)));
        assert!(soft_keyboard_open(844.0, vv(390.0, 500.0, 0.0, 0.0, 1.0)));
        // Pinch-zoomed viewports never count as an open soft keyboard.
        assert!(!soft_keyboard_open(844.0, vv(195.0, 422.0, 0.0, 0.0, 2.0)));
        assert!(!soft_keyboard_open(844.0, vv(500.0, 600.0, 0.0, 0.0, 0.8)));
        // Non-finite or non-positive inputs return false.
        assert!(!soft_keyboard_open(0.0, vv(390.0, 400.0, 0.0, 0.0, 1.0)));
        assert!(!soft_keyboard_open(-10.0, vv(390.0, 400.0, 0.0, 0.0, 1.0)));
        assert!(!soft_keyboard_open(
            f64::NAN,
            vv(390.0, 400.0, 0.0, 0.0, 1.0)
        ));
        assert!(!soft_keyboard_open(
            844.0,
            vv(390.0, f64::NAN, 0.0, 0.0, 1.0)
        ));
        assert!(!soft_keyboard_open(844.0, vv(390.0, 0.0, 0.0, 0.0, 1.0)));
        assert!(!soft_keyboard_open(
            844.0,
            vv(390.0, 500.0, 0.0, 0.0, f64::INFINITY)
        ));
    }
}
