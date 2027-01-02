//! What was swiped quickly goes on by itself and becomes slower until it stops ([`ScrollGlide`]), or
//! until the user does the next thing: a finger comes down, a key, or text that comes without one. Each
//! of those ends it as it comes in (`Shell::cancel_glide`), before the app hears of it: what that brings
//! into sight would go with the glide again.
//! How quick the finger was as it left the screen is worked out in `touch.rs`.

use super::{FLOAT_EPS, MAX_SCROLL_STEPS};

/// Maximum launch velocity (`px/ms`) for swipe inertia glide.
pub const MAX_GLIDE_VELOCITY: f64 = 7.5;
/// Exponential decay time constant (`ms`) for swipe inertia glide.
pub const GLIDE_TAU_MS: f64 = 400.0;
/// Velocity (`px/ms`) below which swipe inertia glide stops.
pub const GLIDE_STOP_VELOCITY: f64 = 0.05;
/// Maximum per-tick frame delta (`ms`) integrated by [`ScrollGlide::step`].
const GLIDE_MAX_DT_MS: f64 = 64.0;

/// Pure exponential-decay inertia state machine for touch swipe scrolling.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ScrollGlide {
    active: bool,
    velocity: f64,
    remainder: f64,
    cell: (u16, u16),
    last_ms: f64,
}

impl ScrollGlide {
    /// Whether an inertia glide is currently running.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Launches a glide from `velocity_px_per_ms` at `cell` starting at `now_ms`.
    pub fn start(&mut self, velocity_px_per_ms: f64, cell: (u16, u16), now_ms: f64) {
        if !velocity_px_per_ms.is_finite()
            || !now_ms.is_finite()
            || velocity_px_per_ms.abs() < GLIDE_STOP_VELOCITY
        {
            self.cancel();
            return;
        }
        self.active = true;
        self.velocity = velocity_px_per_ms.clamp(-MAX_GLIDE_VELOCITY, MAX_GLIDE_VELOCITY);
        self.remainder = 0.0;
        self.cell = cell;
        self.last_ms = now_ms;
    }

    /// Stops any active glide immediately.
    pub fn cancel(&mut self) {
        self.active = false;
        self.velocity = 0.0;
        self.remainder = 0.0;
    }

    /// Advances the glide to `now_ms` and returns any signed whole-line scroll delta
    /// (`+` down, `-` up) for `cell_height`, stopping once velocity decays below
    /// [`GLIDE_STOP_VELOCITY`].
    pub fn step(&mut self, now_ms: f64, cell_height: f64) -> Option<(i16, (u16, u16))> {
        if !self.active {
            return None;
        }
        if !now_ms.is_finite() || !cell_height.is_finite() || cell_height <= 0.0 {
            self.cancel();
            return None;
        }
        let dt = (now_ms - self.last_ms).clamp(0.0, GLIDE_MAX_DT_MS);
        self.last_ms = now_ms;
        if dt == 0.0 {
            return None;
        }
        let dy = self.velocity * dt;
        self.velocity *= (-dt / GLIDE_TAU_MS).exp();
        if !self.velocity.is_finite() || self.velocity.abs() < GLIDE_STOP_VELOCITY {
            self.active = false;
            self.velocity = 0.0;
        }
        if !dy.is_finite() || dy == 0.0 {
            return None;
        }
        if self.remainder != 0.0 && (self.remainder > 0.0) != (dy > 0.0) {
            self.remainder = 0.0;
        }
        self.remainder += dy;
        let whole = (self.remainder.abs() / cell_height + FLOAT_EPS).floor();
        if whole < 1.0 {
            return None;
        }
        let sign = self.remainder.signum();
        self.remainder -= sign * whole * cell_height;
        if self.remainder.abs() < FLOAT_EPS * cell_height {
            self.remainder = 0.0;
        }
        let mag = (whole as i16).clamp(1, MAX_SCROLL_STEPS);
        let lines = if sign > 0.0 { -mag } else { mag };
        Some((lines, self.cell))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_glide_integrates_decays_stops_and_cancels() {
        let mut glide = ScrollGlide::default();
        assert!(!glide.is_active());
        assert_eq!(glide.step(100.0, 18.0), None);

        // Downward flick (+1.5 px/ms) -> negative lines (natural scrolling up).
        glide.start(1.5, (12, 8), 1000.0);
        assert!(glide.is_active());
        let mut total_up = 0usize;
        let mut t = 1000.0;
        for _ in 0..150 {
            t += 16.0;
            if let Some((lines, cell)) = glide.step(t, 18.0) {
                assert!(lines < 0, "expected negative (up) lines, got {lines}");
                assert_eq!(cell, (12, 8));
                total_up += usize::from(lines.unsigned_abs());
            }
            if !glide.is_active() {
                break;
            }
        }
        assert!(!glide.is_active(), "glide must stop after decaying");
        assert!(
            total_up >= 25,
            "expected substantial inertia steps, got {total_up}"
        );

        // Upward flick (-1.5 px/ms) -> positive lines (down).
        glide.start(-1.5, (5, 4), 2000.0);
        let first = glide.step(2016.0, 18.0);
        assert_eq!(first, Some((1, (5, 4))));

        // Cancel stops immediately and clears remainder.
        glide.cancel();
        assert!(!glide.is_active());
        assert_eq!(glide.step(2032.0, 18.0), None);
    }
}
