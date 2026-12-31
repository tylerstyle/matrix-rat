//! Two fingers on the grid ([`PinchZoom`]): each time the distance between them has changed enough
//! since the last step, the text becomes a step larger or smaller. Safari on iOS tells of the same
//! gesture in a way of its own, as a scale; while it does, the fingers are not counted a second
//! time. After such a gesture a finger that is still down does nothing until all have left the
//! screen. In the picture viewer two fingers zoom the picture instead (`viewer.rs`).

/// Minimum span (`px`) between two touch pointers before a pinch-to-resize locks on.
pub const MIN_PINCH_SPAN_PX: f64 = 20.0;
/// Hysteresis ratio (`1.12` / `1 / 1.12`) for stepping browser text size during a pinch.
pub const PINCH_STEP_RATIO: f64 = 1.12;

/// Outcome of feeding a touch `pointerdown` into [`PinchZoom`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinchStart {
    /// Single touch or viewer open: no two-finger pinch started.
    None,
    /// Second touch arrived while `!viewer_open`: cancel any single-touch gesture or glide.
    Started,
}

/// Pure two-pointer / Safari-gesture pinch state machine for resizing browser text size
/// with hysteresis and cooldown until all touch pointers lift.
#[derive(Debug, Default)]
pub struct PinchZoom {
    touches: Vec<(i32, f64, f64)>,
    anchor_distance: Option<f64>,
    cooldown: bool,
    anchor_scale: Option<f64>,
    safari_active: bool,
}

impl PinchZoom {
    /// Number of currently down touch pointers tracked.
    pub fn touch_count(&self) -> usize {
        self.touches.len()
    }

    /// Whether a two-finger pinch is actively resizing.
    pub fn is_pinching(&self) -> bool {
        (self.touches.len() == 2 && self.anchor_distance.is_some()) || self.safari_active
    }

    /// Whether single-touch gestures (tap, long press, swipe, glide) must stay suppressed
    /// because a pinch is active or one finger lifted while another finger is still down.
    pub fn blocks_single_touch(&self) -> bool {
        self.is_pinching() || self.cooldown
    }

    /// Records a touch `pointerdown`. When the second touch arrives with `!viewer_open`,
    /// enters pinch cooldown and returns [`PinchStart::Started`] so the caller cancels
    /// any pending tap, long press, swipe, or active [`ScrollGlide`](super::ScrollGlide).
    pub fn down(&mut self, pointer: i32, x: f64, y: f64, viewer_open: bool) -> PinchStart {
        if !x.is_finite() || !y.is_finite() {
            return PinchStart::None;
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            self.touches.push((pointer, x, y));
        }
        if viewer_open {
            return PinchStart::None;
        }
        if self.touches.len() >= 2 {
            let was_blocked = self.cooldown || self.anchor_distance.is_some();
            self.cooldown = true;
            if self.touches.len() == 2 {
                let span = self.current_span();
                self.anchor_distance = span.filter(|&d| d >= MIN_PINCH_SPAN_PX);
            } else {
                self.anchor_distance = None;
            }
            if !was_blocked {
                return PinchStart::Started;
            }
        }
        PinchStart::None
    }

    /// Updates a touch pointer during `pointermove`, returning `-1`, `0`, or `+1` px
    /// text-size steps with [`PINCH_STEP_RATIO`] hysteresis.
    pub fn move_to(&mut self, pointer: i32, x: f64, y: f64, viewer_open: bool) -> i8 {
        if !x.is_finite() || !y.is_finite() {
            return 0;
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            return 0;
        }
        if viewer_open || self.safari_active || self.touches.len() != 2 {
            return 0;
        }
        let Some(current) = self.current_span() else {
            return 0;
        };
        if current < MIN_PINCH_SPAN_PX {
            return 0;
        }
        let Some(anchor) = self.anchor_distance else {
            self.anchor_distance = Some(current);
            return 0;
        };
        let ratio = current / anchor;
        if ratio >= PINCH_STEP_RATIO {
            self.anchor_distance = Some(current);
            1
        } else if ratio <= 1.0 / PINCH_STEP_RATIO {
            self.anchor_distance = Some(current);
            -1
        } else {
            0
        }
    }

    /// Ends or cancels a touch pointer. Keeps single-touch gestures suppressed until the
    /// active touch count returns to zero.
    pub fn up(&mut self, pointer: i32) {
        self.touches.retain(|t| t.0 != pointer);
        if self.touches.len() < 2 {
            self.anchor_distance = None;
        }
        if self.touches.is_empty() {
            self.cooldown = false;
        }
    }

    /// Resets any stale pinch state when a new primary touch contact starts (`isPrimary: true`),
    /// keeping only an entry for `pointer` if one exists.
    pub fn reset_for_primary(&mut self, pointer: i32) {
        self.touches.retain(|t| t.0 == pointer);
        self.anchor_distance = None;
        self.anchor_scale = None;
        self.safari_active = false;
        self.cooldown = false;
    }

    /// Reconciles pinch state when native `TouchEvent.touches.length == 0`.
    pub fn sync_no_active_touches(&mut self) {
        self.clear();
    }

    /// Starts an iOS Safari `gesturestart` pinch sequence (unless `viewer_open`).
    pub fn start_scale(&mut self, viewer_open: bool) {
        if viewer_open {
            return;
        }
        self.anchor_distance = None;
        self.anchor_scale = Some(1.0);
        self.safari_active = true;
        self.cooldown = true;
    }

    /// Feeds `event.scale` from iOS Safari `gesturechange`, returning `-1`, `0`, or `+1`
    /// with the same [`PINCH_STEP_RATIO`] hysteresis.
    pub fn feed_scale(&mut self, scale: f64, viewer_open: bool) -> i8 {
        if viewer_open || !scale.is_finite() || scale <= 0.0 {
            return 0;
        }
        let anchor = self.anchor_scale.get_or_insert(1.0);
        let ratio = scale / *anchor;
        if ratio >= PINCH_STEP_RATIO {
            *anchor = scale;
            1
        } else if ratio <= 1.0 / PINCH_STEP_RATIO {
            *anchor = scale;
            -1
        } else {
            0
        }
    }

    /// Ends an iOS Safari `gestureend` pinch sequence.
    ///
    /// Clears all touch entries and cooldown unconditionally so a dropped `pointerup` /
    /// `pointercancel` on iOS WebKit (e.g. when `reset_grid()` replaces `<span>` targets)
    /// never locks single-touch input until reload. Safe because `TouchGesture::active`
    /// was already cleared on `gesturestart`.
    pub fn end_scale(&mut self) {
        self.touches.clear();
        self.anchor_distance = None;
        self.anchor_scale = None;
        self.safari_active = false;
        self.cooldown = false;
    }

    /// Clears all touch and Safari gesture tracking (e.g. blur / hidden tab).
    pub fn clear(&mut self) {
        self.touches.clear();
        self.anchor_distance = None;
        self.cooldown = false;
        self.anchor_scale = None;
        self.safari_active = false;
    }

    fn current_span(&self) -> Option<f64> {
        if self.touches.len() != 2 {
            return None;
        }
        let dx = self.touches[1].1 - self.touches[0].1;
        let dy = self.touches[1].2 - self.touches[0].2;
        let span = dx.hypot(dy);
        span.is_finite().then_some(span)
    }
}

#[cfg(test)]
mod tests;
