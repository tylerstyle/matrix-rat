//! Text that an input method puts together (Chinese, Japanese, an accent from a dead key): the Enter
//! that ends a word there sends no message, and the field is read once more a moment later, unless
//! its text was sent meanwhile.

use matrix_rat_engine::engine::{InputEvent, KeyCode, KeyEvent, ShellCommand};

use crate::keys::KeyDown;

/// Window (milliseconds) after `compositionend` during which an `Enter` `keydown`
/// with `isComposing == false` is ignored so desktop Safari's candidate-confirming Return
/// neither sends a message nor inserts a stray line break.
pub const POST_COMPOSITION_ENTER_MS: f64 = 50.0;

/// Whether `user_agent` and `max_touch_points` identify desktop Safari (`safari && !ios`),
/// excluding Chromium/Firefox/Edge/Opera browsers, iOS/Android UAs, and iPadOS desktop-mode
/// Safari (`Macintosh` with `max_touch_points > 1`).
pub fn is_desktop_safari_ua(user_agent: &str, max_touch_points: i32) -> bool {
    if !user_agent.contains("Safari/") || !user_agent.contains("AppleWebKit/") {
        return false;
    }
    const EXCLUDED: &[&str] = &[
        "Chrome/",
        "Chromium/",
        "CriOS/",
        "FxiOS/",
        "Edg/",
        "EdgA/",
        "EdgiOS/",
        "OPR/",
        "Android",
        "iPhone",
        "iPad",
        "iPod",
    ];
    if EXCLUDED.iter().any(|token| user_agent.contains(token)) {
        return false;
    }
    !(user_agent.contains("Macintosh") && max_touch_points > 1)
}

/// Guards against desktop Safari sending `compositionend` immediately before the confirming
/// `Enter` `keydown` (with `isComposing == false`).
///
/// Only the first key after the composition can be that `Enter`, and only an input method has
/// candidates to confirm: after an accent from a dead key ("café") an `Enter` as fast is the
/// user's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositionGuard {
    enabled: bool,
    last_end_ms: Option<f64>,
    /// The last key was a dead key.
    dead_key: bool,
    /// The composition began with a dead key.
    accent: bool,
}

impl Default for CompositionGuard {
    fn default() -> Self {
        Self::new(true)
    }
}

impl CompositionGuard {
    /// Creates a guard; `enabled` is `true` only on desktop Safari (`!ios`).
    pub const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            last_end_ms: None,
            dead_key: false,
            accent: false,
        }
    }

    /// Takes note of a `keydown` in the field, after [`Self::ignores`] was asked about it.
    pub fn on_key(&mut self, down: &KeyDown<'_>) {
        if crate::typing::is_modifier(down.key) {
            return;
        }
        self.last_end_ms = None;
        let dead = down.key == "Dead";
        self.dead_key = dead && !down.composing;
        // Some versions of WebKit begin the composition before they send its first key.
        self.accent |= dead && down.composing;
    }

    /// Whether `down` is the `Enter` that has just confirmed a candidate.
    pub fn ignores(self, down: &KeyDown<'_>, now_ms: f64) -> bool {
        down.key == "Enter"
            && !(down.ctrl || down.alt || down.shift || down.meta || down.composing)
            && down.key_code != 229
            && self.ignores_enter(now_ms)
    }

    /// Clears any prior `compositionend` timestamp when a new composition begins.
    pub fn on_composition_start(&mut self) {
        self.last_end_ms = None;
        self.accent = std::mem::take(&mut self.dead_key);
    }

    /// Records the `compositionend` timestamp (`performance.now()` / `Date.now()`) when
    /// enabled.
    pub fn on_composition_end(&mut self, now_ms: f64) {
        if !self.enabled || std::mem::take(&mut self.accent) {
            self.last_end_ms = None;
            return;
        }
        self.last_end_ms = now_ms.is_finite().then_some(now_ms);
    }

    /// Whether an `Enter` keydown at `now_ms` falls within `[0, POST_COMPOSITION_ENTER_MS)`
    /// milliseconds after `compositionend`.
    pub fn ignores_enter(self, now_ms: f64) -> bool {
        if !self.enabled {
            return false;
        }
        let Some(end_ms) = self.last_end_ms else {
            return false;
        };
        if !now_ms.is_finite() || !end_ms.is_finite() {
            return false;
        }
        let elapsed = now_ms - end_ms;
        (0.0..POST_COMPOSITION_ENTER_MS).contains(&elapsed)
    }

    /// Resets the guard (on room change, send/submit, Esc, blur, or shell stop).
    pub fn clear(&mut self) {
        *self = Self::new(self.enabled);
    }
}

/// Generation-guarded one-tick post-`compositionend` DOM value re-read state.
///
/// Some mobile/CJK IMEs update `textarea.value` one microtask/tick after `compositionend`.
/// Any send/submit, Esc, room change, target/focus change, new `compositionstart`, or
/// shell stop cancels the pending re-read so sent or discarded text can never be
/// resurrected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingCompositionRead {
    generation: u64,
    armed: bool,
}

impl PendingCompositionRead {
    /// Arms a one-tick re-read and returns the generation token for the async wakeup.
    pub fn arm(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.armed = true;
        self.generation
    }

    /// Cancels any armed re-read and invalidates outstanding generation tokens.
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.armed = false;
    }

    /// Consumes the armed re-read only if still armed with the matching `generation`.
    pub fn take_if_armed(&mut self, generation: u64) -> bool {
        if self.armed && self.generation == generation {
            self.armed = false;
            true
        } else {
            false
        }
    }
}

/// Whether the shell gives up a composition's state ([`CompositionGuard`],
/// [`PendingCompositionRead`]) before the app gets `event`: what sends or submits, Enter
/// (also the key bar's `↵` alone, [`ShellCommand::Enter`], a line break or a send), Esc,
/// a paste and the window losing the focus. A late re-read then never brings back text
/// that was sent, or puts the field's old text over the app's.
pub fn cancels_composition(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::Shell(ShellCommand::Submit | ShellCommand::SendComposer | ShellCommand::Enter)
            | InputEvent::Key(KeyEvent {
                code: KeyCode::Esc | KeyCode::Enter,
                ..
            })
            | InputEvent::Paste(_)
            | InputEvent::FocusLost
    )
}

#[cfg(test)]
mod tests;
