//! Fingers on the picture viewer ([`ViewerZoom`]). Two of them zoom the picture around the place
//! between them, up to five times the size at which it fits; Safari on iOS can tell of such a
//! gesture by itself, as a scale. One finger moves a picture that is zoomed, no further than to its
//! edges ([`ViewerBox`]); on one that is not, a swipe to the side goes to another picture
//! ([`classify_viewer_swipe`]). The first finger decides whose they all are: if it came down on the
//! key bar below the picture, none of them moves the picture.

mod reset;

use super::{MIN_PINCH_SPAN_PX, MOVE_TOLERANCE_PX, PinchStart};
pub use reset::{sync_viewer_zoom, sync_viewer_zoom_generation, sync_viewer_zoom_id};

/// Minimum zoom scale inside the picture viewer (`1.0x`).
pub const VIEWER_ZOOM_MIN: f64 = 1.0;
/// Maximum zoom scale inside the picture viewer (`5.0x`).
pub const VIEWER_ZOOM_MAX: f64 = 5.0;
/// Zoom scale at or below which the viewer snaps cleanly back to `1.0x` centered.
pub const VIEWER_ZOOM_SNAP: f64 = 1.01;
/// Minimum horizontal travel (CSS px) for a 1-finger swipe in the picture viewer at `1.0x`.
pub const VIEWER_SWIPE_MIN_PX: f64 = 48.0;
/// Minimum `|dx| / |dy|` dominance ratio for a 1-finger viewer swipe at `1.0x` zoom so
/// vertical or diagonal drags never trigger a picture step.
pub const VIEWER_SWIPE_RATIO: f64 = 1.5;

/// Horizontal swipe direction classified inside the picture viewer at `1.0x` zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerSwipe {
    /// Finger swiped right (`dx > 0`, pulling the older picture into view) -> step older (`←`).
    Older,
    /// Finger swiped left (`dx < 0`, pushing toward the newer picture) -> step newer (`→`).
    Newer,
}

/// Pure classifier for a completed 1-finger touch drag `(dx, dy)` at `1.0x` zoom inside
/// the picture viewer.
pub fn classify_viewer_swipe(dx: f64, dy: f64) -> Option<ViewerSwipe> {
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    if dx.abs() < VIEWER_SWIPE_MIN_PX || dx.abs() < dy.abs() * VIEWER_SWIPE_RATIO {
        return None;
    }
    if dx > 0.0 {
        Some(ViewerSwipe::Older)
    } else {
        Some(ViewerSwipe::Newer)
    }
}

/// Result of lifting a touch pointer inside the picture viewer ([`ViewerZoom::up`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewerUp {
    /// True when that pointer was performing a zoomed 1-finger pan or a 1x drag past tap
    /// tolerance, so lifting it must never emit a stray tap.
    pub suppress_tap: bool,
    /// Horizontal step to perform when a clean 1-finger swipe completed at `1.0x` zoom.
    pub swipe: Option<ViewerSwipe>,
}

#[derive(Debug, Clone, Copy)]
struct ViewerSwipeTouch {
    pointer: i32,
    start_x: f64,
    start_y: f64,
    last_x: f64,
    last_y: f64,
    moved: bool,
}

#[derive(Debug, Clone, Copy)]
struct ViewerPinchAnchor {
    start_dist: f64,
    start_scale: f64,
    start_pan_x: f64,
    start_pan_y: f64,
    start_mid_x: f64,
    start_mid_y: f64,
}

#[derive(Debug, Clone, Copy)]
struct ViewerSafariAnchor {
    start_scale: f64,
    start_pan_x: f64,
    start_pan_y: f64,
    start_x: f64,
    start_y: f64,
}

#[derive(Debug, Clone, Copy)]
struct ViewerPanTouch {
    pointer: i32,
    start_x: f64,
    start_y: f64,
    last_x: f64,
    last_y: f64,
    panning: bool,
}

/// Viewer box geometry in CSS pixels plus the `1.0x` aspect-fitted picture dimensions
/// inside it so pan clamping stops at the picture's actual edges instead of letting
/// letterboxed images pan off-screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerBox {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub fit_width: f64,
    pub fit_height: f64,
}

impl ViewerBox {
    /// Creates a viewer box whose fitted image spans the full box (fallback before the
    /// bitmap's dimensions are known).
    pub fn from_rect(left: f64, top: f64, width: f64, height: f64) -> Self {
        let width = width.max(1.0);
        let height = height.max(1.0);
        Self {
            left,
            top,
            width,
            height,
            fit_width: width,
            fit_height: height,
        }
    }

    /// Computes the `1.0x` aspect-fitted image size inside `(self.width, self.height)` from
    /// source pixel dimensions `(src_w, src_h)`.
    pub fn with_image_size(mut self, src_w: u32, src_h: u32) -> Self {
        if src_w > 0 && src_h > 0 {
            let sw = f64::from(src_w);
            let sh = f64::from(src_h);
            let fit = (self.width / sw).min(self.height / sh);
            if fit.is_finite() && fit > 0.0 {
                self.fit_width = sw * fit;
                self.fit_height = sh * fit;
            }
        }
        self
    }
}

/// Result of feeding a touch `pointermove` into [`ViewerZoom`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewerMove {
    /// Whether `(scale, pan_x, pan_y)` changed and the viewer canvas should repaint.
    pub changed: bool,
    /// True on the exact move that transitioned a zoomed 1-finger touch into panning
    /// (caller clears any pending tap in [`TouchGesture`](super::TouchGesture)).
    pub started_pan: bool,
    /// True on the exact move that transitioned an unzoomed (`1.0x`) 1-finger touch past
    /// tap tolerance into a viewer swipe/drag (caller clears any pending tap/long-press).
    pub started_swipe: bool,
}

/// Pure two-pointer / Safari-gesture pinch-and-pan state machine for zooming the picture
/// inside the full-screen viewer (`1.0x..=5.0x`) without ever zooming the whole browser page,
/// plus 1-finger horizontal swipe classification strictly at `1.0x` zoom.
#[derive(Debug, Clone)]
pub struct ViewerZoom {
    scale: f64,
    pan_x: f64,
    pan_y: f64,
    touches: Vec<(i32, f64, f64)>,
    pinch_anchor: Option<ViewerPinchAnchor>,
    safari_anchor: Option<ViewerSafariAnchor>,
    safari_active: bool,
    cooldown: bool,
    pan_touch: Option<ViewerPanTouch>,
    swipe_touch: Option<ViewerSwipeTouch>,
}

impl Default for ViewerZoom {
    fn default() -> Self {
        Self {
            scale: VIEWER_ZOOM_MIN,
            pan_x: 0.0,
            pan_y: 0.0,
            touches: Vec::new(),
            pinch_anchor: None,
            safari_anchor: None,
            safari_active: false,
            cooldown: false,
            pan_touch: None,
            swipe_touch: None,
        }
    }
}

impl ViewerZoom {
    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn pan_css(&self) -> (f64, f64) {
        (self.pan_x, self.pan_y)
    }

    pub fn is_zoomed(&self) -> bool {
        self.scale > VIEWER_ZOOM_SNAP
    }

    pub fn transform(&self) -> crate::pictures::ViewerTransform {
        crate::pictures::ViewerTransform {
            scale: self.scale,
            pan_x_css: self.pan_x,
            pan_y_css: self.pan_y,
        }
    }

    pub fn touch_count(&self) -> usize {
        self.touches.len()
    }

    pub fn is_panning(&self) -> bool {
        self.pan_touch.is_some_and(|p| p.panning)
    }

    pub fn is_swiping(&self) -> bool {
        self.swipe_touch.is_some_and(|s| s.moved)
    }

    pub fn is_pinching(&self) -> bool {
        (self.touches.len() >= 2 && self.pinch_anchor.is_some()) || self.safari_active
    }

    /// Whether single-touch tap/long-press must remain suppressed (active 2-finger pinch,
    /// post-pinch cooldown while another finger is still down, active zoomed 1-finger pan,
    /// or active 1x viewer drag/swipe).
    pub fn blocks_single_touch(&self) -> bool {
        self.is_pinching() || self.cooldown || self.is_panning() || self.is_swiping()
    }

    /// Resets zoom to `1.0x` centered and clears all active gesture state (on viewer close
    /// or image switch).
    pub fn reset(&mut self) {
        self.scale = VIEWER_ZOOM_MIN;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.clear_gesture();
    }

    /// Clears active touch/pinch/pan/swipe gesture tracking while preserving current zoom/pan.
    pub fn clear_gesture(&mut self) {
        self.touches.clear();
        self.pinch_anchor = None;
        self.safari_anchor = None;
        self.safari_active = false;
        self.cooldown = false;
        self.pan_touch = None;
        self.swipe_touch = None;
    }

    /// Clears any orphaned touch/cooldown state when a new primary touch contact starts.
    pub fn reset_for_primary(&mut self, pointer: i32) {
        self.touches.retain(|t| t.0 == pointer);
        self.pinch_anchor = None;
        self.safari_anchor = None;
        self.safari_active = false;
        self.cooldown = false;
        if self.pan_touch.is_some_and(|p| p.pointer != pointer) {
            self.pan_touch = None;
        }
        if self.swipe_touch.is_some_and(|s| s.pointer != pointer) {
            self.swipe_touch = None;
        }
    }

    /// Reconciles active touches when native `TouchEvent.touches.length == 0`.
    pub fn sync_no_active_touches(&mut self) {
        self.clear_gesture();
    }

    /// A finger comes down while the picture viewer is open: the `first` one on the screen or a
    /// further one, `on_a_key` of the key bar, which stays below the picture, or beside it. The
    /// first one decides whose they all are. On a key it is for that key until it lifts, wherever
    /// it goes: the picture does not move with it, and no other one comes. A further one then only
    /// ends what the first one did there ([`PinchStart::Started`]), and is nobody's.
    pub fn finger_down(
        &mut self,
        pointer: i32,
        (x, y): (f64, f64),
        first: bool,
        on_a_key: bool,
        box_rect: ViewerBox,
    ) -> PinchStart {
        if first && on_a_key {
            self.clear_gesture();
            PinchStart::None
        } else if first || !self.touches.is_empty() {
            self.down(pointer, x, y, box_rect)
        } else {
            PinchStart::Started
        }
    }

    /// Records a touch `pointerdown` while the picture viewer is open.
    fn down(&mut self, pointer: i32, x: f64, y: f64, _box_rect: ViewerBox) -> PinchStart {
        if !x.is_finite() || !y.is_finite() {
            return PinchStart::None;
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            self.touches.push((pointer, x, y));
        }
        if self.touches.len() == 1 {
            if !self.cooldown && !self.safari_active {
                if self.is_zoomed() {
                    self.swipe_touch = None;
                    self.pan_touch = Some(ViewerPanTouch {
                        pointer,
                        start_x: x,
                        start_y: y,
                        last_x: x,
                        last_y: y,
                        panning: false,
                    });
                } else {
                    self.pan_touch = None;
                    self.swipe_touch = Some(ViewerSwipeTouch {
                        pointer,
                        start_x: x,
                        start_y: y,
                        last_x: x,
                        last_y: y,
                        moved: false,
                    });
                }
            }
            return PinchStart::None;
        }
        self.pan_touch = None;
        self.swipe_touch = None;
        let was_blocked = self.cooldown || self.pinch_anchor.is_some();
        self.cooldown = true;
        if self.touches.len() == 2 {
            self.pinch_anchor = self.current_pair().and_then(|(dist, mid_x, mid_y)| {
                (dist >= MIN_PINCH_SPAN_PX).then_some(ViewerPinchAnchor {
                    start_dist: dist,
                    start_scale: self.scale,
                    start_pan_x: self.pan_x,
                    start_pan_y: self.pan_y,
                    start_mid_x: mid_x,
                    start_mid_y: mid_y,
                })
            });
        } else {
            self.pinch_anchor = None;
        }
        if !was_blocked {
            PinchStart::Started
        } else {
            PinchStart::None
        }
    }

    /// Updates a touch pointer during `pointermove` while the picture viewer is open.
    pub fn move_to(&mut self, pointer: i32, x: f64, y: f64, box_rect: ViewerBox) -> ViewerMove {
        if !x.is_finite() || !y.is_finite() {
            return ViewerMove::default();
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            return ViewerMove::default();
        }
        if self.safari_active {
            return ViewerMove::default();
        }
        if self.touches.len() == 2 {
            let Some((dist, mid_x, mid_y)) = self.current_pair() else {
                return ViewerMove::default();
            };
            if dist < MIN_PINCH_SPAN_PX {
                return ViewerMove::default();
            }
            let Some(anchor) = self.pinch_anchor else {
                self.pinch_anchor = Some(ViewerPinchAnchor {
                    start_dist: dist,
                    start_scale: self.scale,
                    start_pan_x: self.pan_x,
                    start_pan_y: self.pan_y,
                    start_mid_x: mid_x,
                    start_mid_y: mid_y,
                });
                return ViewerMove::default();
            };
            let ratio = dist / anchor.start_dist;
            let changed = self.apply_anchored_zoom(
                anchor.start_scale,
                anchor.start_pan_x,
                anchor.start_pan_y,
                anchor.start_mid_x,
                anchor.start_mid_y,
                ratio,
                mid_x,
                mid_y,
                box_rect,
            );
            return ViewerMove {
                changed,
                started_pan: false,
                started_swipe: false,
            };
        }
        if self.touches.len() == 1
            && !self.cooldown
            && let Some(mut pan) = self.pan_touch
            && pan.pointer == pointer
            && self.is_zoomed()
        {
            if !pan.panning {
                if (x - pan.start_x).hypot(y - pan.start_y) < MOVE_TOLERANCE_PX {
                    pan.last_x = x;
                    pan.last_y = y;
                    self.pan_touch = Some(pan);
                    return ViewerMove::default();
                }
                pan.panning = true;
                let dx = x - pan.start_x;
                let dy = y - pan.start_y;
                pan.last_x = x;
                pan.last_y = y;
                self.pan_touch = Some(pan);
                let changed = self.apply_pan_delta(dx, dy, box_rect);
                return ViewerMove {
                    changed,
                    started_pan: true,
                    started_swipe: false,
                };
            }
            let dx = x - pan.last_x;
            let dy = y - pan.last_y;
            pan.last_x = x;
            pan.last_y = y;
            self.pan_touch = Some(pan);
            let changed = self.apply_pan_delta(dx, dy, box_rect);
            return ViewerMove {
                changed,
                started_pan: false,
                started_swipe: false,
            };
        }
        if self.touches.len() == 1
            && !self.cooldown
            && let Some(mut swipe) = self.swipe_touch
            && swipe.pointer == pointer
            && !self.is_zoomed()
        {
            swipe.last_x = x;
            swipe.last_y = y;
            if !swipe.moved && (x - swipe.start_x).hypot(y - swipe.start_y) >= MOVE_TOLERANCE_PX {
                swipe.moved = true;
                self.swipe_touch = Some(swipe);
                return ViewerMove {
                    changed: false,
                    started_pan: false,
                    started_swipe: true,
                };
            }
            self.swipe_touch = Some(swipe);
            return ViewerMove::default();
        }
        ViewerMove::default()
    }

    /// Ends a touch pointer (`pointerup`). Suppresses tap when that pointer was panning
    /// or dragging past tap tolerance, and emits [`ViewerSwipe`] when a clear horizontal
    /// 1-finger swipe completed at `1.0x` zoom.
    pub fn up(&mut self, pointer: i32, x: f64, y: f64) -> ViewerUp {
        let was_panning = self
            .pan_touch
            .is_some_and(|p| p.pointer == pointer && p.panning);
        if self.pan_touch.is_some_and(|p| p.pointer == pointer) {
            self.pan_touch = None;
        }
        let finished_swipe = self
            .swipe_touch
            .filter(|s| s.pointer == pointer)
            .map(|mut s| {
                self.swipe_touch = None;
                if x.is_finite() && y.is_finite() {
                    s.last_x = x;
                    s.last_y = y;
                    if (x - s.start_x).hypot(y - s.start_y) >= MOVE_TOLERANCE_PX {
                        s.moved = true;
                    }
                }
                s
            });
        let was_swiping = finished_swipe.is_some_and(|s| s.moved);
        let swipe = finished_swipe.and_then(|s| {
            if self.is_zoomed() || self.cooldown || self.safari_active || self.touches.len() != 1 {
                return None;
            }
            classify_viewer_swipe(s.last_x - s.start_x, s.last_y - s.start_y)
        });
        self.touches.retain(|t| t.0 != pointer);
        if self.touches.len() < 2 {
            self.pinch_anchor = None;
        }
        if self.touches.is_empty() {
            self.cooldown = false;
        }
        ViewerUp {
            suppress_tap: was_panning || was_swiping,
            swipe,
        }
    }

    /// Cancels a touch pointer (`pointercancel`, `lostpointercapture`, or window fallback)
    /// without ever emitting a viewer swipe.
    pub fn cancel(&mut self, pointer: i32) {
        if self.pan_touch.is_some_and(|p| p.pointer == pointer) {
            self.pan_touch = None;
        }
        if self.swipe_touch.is_some_and(|s| s.pointer == pointer) {
            self.swipe_touch = None;
        }
        self.touches.retain(|t| t.0 != pointer);
        if self.touches.len() < 2 {
            self.pinch_anchor = None;
        }
        if self.touches.is_empty() {
            self.cooldown = false;
        }
    }

    /// Starts an iOS Safari `gesturestart` pinch inside the picture viewer.
    pub fn start_scale(&mut self) {
        self.pan_touch = None;
        self.swipe_touch = None;
        self.pinch_anchor = None;
        self.safari_anchor = None;
        self.safari_active = true;
        self.cooldown = true;
    }

    /// Feeds `event.scale` and gesture center `(client_x, client_y)` from iOS Safari
    /// `gesturechange` inside the viewer; returns `true` when zoom/pan changed.
    pub fn feed_scale(
        &mut self,
        scale: f64,
        client_x: f64,
        client_y: f64,
        box_rect: ViewerBox,
    ) -> bool {
        if !scale.is_finite() || scale <= 0.0 {
            return false;
        }
        let cx = if client_x.is_finite() {
            client_x
        } else {
            box_rect.left + box_rect.width * 0.5
        };
        let cy = if client_y.is_finite() {
            client_y
        } else {
            box_rect.top + box_rect.height * 0.5
        };
        let anchor = *self.safari_anchor.get_or_insert(ViewerSafariAnchor {
            start_scale: self.scale,
            start_pan_x: self.pan_x,
            start_pan_y: self.pan_y,
            start_x: cx,
            start_y: cy,
        });
        self.apply_anchored_zoom(
            anchor.start_scale,
            anchor.start_pan_x,
            anchor.start_pan_y,
            anchor.start_x,
            anchor.start_y,
            scale,
            cx,
            cy,
            box_rect,
        )
    }

    /// Ends an iOS Safari `gestureend` pinch inside the picture viewer.
    pub fn end_scale(&mut self) {
        self.clear_gesture();
    }

    fn current_pair(&self) -> Option<(f64, f64, f64)> {
        if self.touches.len() != 2 {
            return None;
        }
        let (x0, y0) = (self.touches[0].1, self.touches[0].2);
        let (x1, y1) = (self.touches[1].1, self.touches[1].2);
        let dist = (x1 - x0).hypot(y1 - y0);
        dist.is_finite()
            .then_some((dist, (x0 + x1) * 0.5, (y0 + y1) * 0.5))
    }

    #[expect(clippy::too_many_arguments)]
    fn apply_anchored_zoom(
        &mut self,
        start_scale: f64,
        start_pan_x: f64,
        start_pan_y: f64,
        start_mid_x: f64,
        start_mid_y: f64,
        ratio: f64,
        cur_mid_x: f64,
        cur_mid_y: f64,
        box_rect: ViewerBox,
    ) -> bool {
        if !ratio.is_finite() || ratio <= 0.0 {
            return false;
        }
        let raw_scale = (start_scale * ratio).clamp(VIEWER_ZOOM_MIN, VIEWER_ZOOM_MAX);
        if raw_scale <= VIEWER_ZOOM_SNAP {
            let changed = (self.scale - VIEWER_ZOOM_MIN).abs() > 1e-9
                || self.pan_x != 0.0
                || self.pan_y != 0.0;
            self.scale = VIEWER_ZOOM_MIN;
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            return changed;
        }
        let box_cx = box_rect.left + box_rect.width.max(0.0) * 0.5;
        let box_cy = box_rect.top + box_rect.height.max(0.0) * 0.5;
        let zoom_factor = raw_scale / start_scale.max(VIEWER_ZOOM_MIN);
        let next_pan_x = cur_mid_x - box_cx - (start_mid_x - box_cx - start_pan_x) * zoom_factor;
        let next_pan_y = cur_mid_y - box_cy - (start_mid_y - box_cy - start_pan_y) * zoom_factor;
        let (clamped_x, clamped_y) = clamp_viewer_pan(next_pan_x, next_pan_y, raw_scale, box_rect);
        let changed = (self.scale - raw_scale).abs() > 1e-9
            || (self.pan_x - clamped_x).abs() > 1e-6
            || (self.pan_y - clamped_y).abs() > 1e-6;
        self.scale = raw_scale;
        self.pan_x = clamped_x;
        self.pan_y = clamped_y;
        changed
    }

    fn apply_pan_delta(&mut self, dx: f64, dy: f64, box_rect: ViewerBox) -> bool {
        let (nx, ny) = clamp_viewer_pan(self.pan_x + dx, self.pan_y + dy, self.scale, box_rect);
        let changed = (nx - self.pan_x).abs() > 1e-6 || (ny - self.pan_y).abs() > 1e-6;
        self.pan_x = nx;
        self.pan_y = ny;
        changed
    }
}

fn clamp_viewer_pan(pan_x: f64, pan_y: f64, scale: f64, box_rect: ViewerBox) -> (f64, f64) {
    let max_x = ((box_rect.fit_width.max(0.0) * scale - box_rect.width.max(0.0)) * 0.5).max(0.0);
    let max_y = ((box_rect.fit_height.max(0.0) * scale - box_rect.height.max(0.0)) * 0.5).max(0.0);
    (pan_x.clamp(-max_x, max_x), pan_y.clamp(-max_y, max_y))
}

#[cfg(test)]
mod tests;
