//! Pure rules for the native HTML text field and Send button (docs/WEB-PHASE-2.md §3,
//! "The composer as a native text field" and "The Send button").
//!
//! Built and tested natively in `cargo test --workspace`:
//! - Visibility setting (`mr.text_field` = `"auto"` | `"always"` | `"never"`).
//! - Caret conversions between DOM UTF-16 code units (`selectionStart`) and engine UTF-8
//!   byte offsets on grapheme boundaries.
//! - HTML control & attribute mapping (`<textarea>` vs `<input type=password|text>`).
//! - Key routing inside the field: what edits natively vs what goes to the engine.
//! - `beforeinput` interception for step 14's Ctrl/Alt latch and mobile soft-keyboard
//!   Enter / Send / Next / Go submissions.
//! - Synchronous gesture focus rules so mobile soft keyboards open reliably without
//!   popping up unasked when browsing rooms or reading messages.

use matrix_rat_engine::engine::{
    EnterHint, InputEvent, KeyCode, KeyEvent, KeyModifiers, LineKind, SecretKind, ShellCommand,
    TextKind, floor_grapheme,
};
use sha2::{Digest, Sha256};

use crate::keybar::{self, ModifierLatch};
use crate::keys::{self, KeyDown};
use crate::viewport::ZOOM_EPSILON;

/// Minimum vertical drop (in CSS pixels) below the tallest layout height at the current
/// width to count a `visualViewport` shrink as the soft keyboard opening.
pub const SOFT_KEYBOARD_SHRINK_PX: f64 = 120.0;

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

/// Hybrid-device pointer modality: combines `(pointer: coarse)` media state with the most
/// recent observed `PointerEvent.pointerType` (`"touch"` vs `"mouse"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PointerModality {
    pub coarse_media: bool,
    pub last_pointer_is_touch: Option<bool>,
}

impl PointerModality {
    /// Creates modality state from initial `matchMedia("(pointer: coarse)")`.
    pub const fn new(coarse_media: bool) -> Self {
        Self {
            coarse_media,
            last_pointer_is_touch: None,
        }
    }

    /// Effective touch modality (`last_pointer_is_touch`, falling back to `coarse_media`).
    pub const fn effective_touch(self) -> bool {
        match self.last_pointer_is_touch {
            Some(touch) => touch,
            None => self.coarse_media,
        }
    }

    /// Updates from `PointerEvent.pointerType`; returns `true` if `last_pointer_is_touch`
    /// changed. Leaves `"pen"` and unknown types untouched.
    pub fn observe_pointer_type(&mut self, pointer_type: &str) -> bool {
        let next = match pointer_type {
            "touch" => Some(true),
            "mouse" => Some(false),
            _ => return false,
        };
        let changed = self.last_pointer_is_touch != next;
        self.last_pointer_is_touch = next;
        changed
    }

    /// Updates `coarse_media` when `matchMedia("(pointer: coarse)")` changes, resetting
    /// `last_pointer_is_touch` until the next pointer event.
    pub fn on_coarse_media_change(&mut self, coarse_media: bool) {
        self.coarse_media = coarse_media;
        self.last_pointer_is_touch = None;
    }
}

/// Tracks whether a physical hardware keyboard has been observed typing on the native
/// text field during this page session (Task 142).
///
/// On coarse primary pointers (phones/tablets), Android soft keyboards such as Gboard
/// emit `keydown` `{ key: "Enter", code: "Enter", keyCode: 13, isComposing: false }` for
/// Return — identical to a hardware keyboard's Enter key on that event alone. Soft-keyboard
/// letters, however, arrive as `keydown` `{ key: "Unidentified", code: "", keyCode: 229 }`
/// before `beforeinput`/`input`. Therefore, on a coarse primary pointer, Enter in the
/// composer stays native (inserting a new line) until a printable hardware keydown (a
/// single non-control character `key` with `keyCode != 229`) has been seen on the field.
///
/// If a soft-keyboard `visualViewport` shrink later returns after the viewport expanded
/// (e.g. a Bluetooth keyboard was disconnected and the soft keyboard opened again), the
/// flag resets so Return inserts a new line again.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HardwareKeyboard {
    seen: bool,
    soft_open: bool,
    full_height: f64,
    last_width: f64,
}

impl HardwareKeyboard {
    /// Whether a physical hardware keyboard is currently active for composer Enter:
    /// a printable keydown was observed in the composer AND no soft keyboard is visibly
    /// open (shrinking `visualViewport`).
    pub const fn is_active(self) -> bool {
        self.seen && !self.soft_open
    }

    /// Whether a physical hardware keyboard has been observed typing in the composer
    /// since the last soft-keyboard shrink.
    pub const fn seen(self) -> bool {
        self.seen
    }

    /// Records a non-IME, non-Meta `keydown` from `route_field_key` in the composer.
    /// Marks a hardware keyboard as seen when the event is a printable single-character
    /// key (not modified by Ctrl/Alt except AltGraph). Callers (`route_field_key`) have
    /// already returned early on composing, `keyCode == 229`, and `meta`.
    pub fn observe_field_keydown(&mut self, down: &KeyDown<'_>) {
        if down.ctrl || (down.alt && !down.alt_graph) {
            return;
        }
        let mut chars = down.key.chars();
        if let (Some(ch), None) = (chars.next(), chars.next())
            && !ch.is_control()
        {
            self.seen = true;
        }
    }

    /// Updates soft-keyboard visibility from a `visualViewport` sample (CSS pixels).
    /// Resets [`Self::seen`] when the soft keyboard re-opens (a shrink transition from
    /// unshrunk to shrunk by at least [`SOFT_KEYBOARD_SHRINK_PX`] at normal scale).
    pub fn observe_viewport(&mut self, width: f64, height: f64, scale: f64) {
        if !width.is_finite()
            || !height.is_finite()
            || !scale.is_finite()
            || width <= 0.0
            || height <= 0.0
            || (scale - 1.0).abs() > ZOOM_EPSILON
        {
            return;
        }
        if self.last_width == 0.0 || (width - self.last_width).abs() > 1.0 {
            self.last_width = width;
            self.full_height = height;
            self.soft_open = false;
            return;
        }
        if height > self.full_height {
            self.full_height = height;
        }
        let shrunk = (self.full_height - height) >= SOFT_KEYBOARD_SHRINK_PX;
        if shrunk && !self.soft_open {
            self.seen = false;
        }
        self.soft_open = shrunk;
    }
}

/// `localStorage` key that overrides the native text field's presentation
/// (`"auto"`, `"always"`, or `"never"`).
pub const STORAGE_KEY: &str = "mr.text_field";

/// How `#field` is presented in the page (Task 129 / step 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldPresentation {
    /// Completely hidden (`hidden` attribute); input goes directly through `#term`.
    Hidden,
    /// Invisible overlay (`opacity: 1`, with transparent background/text/caret/::selection
    /// so iOS Safari renders native Copy/Cut/Paste callouts and selection handles at full
    /// opacity) placed over the focused text's grid cells (phone default: 0 px of flex
    /// layout height while keeping native soft keyboard, autocorrect, dictation, IME, and
    /// edit callouts).
    Overlay,
    /// On a computer: as invisible as [`Self::Overlay`], but no tap or click ever reaches it,
    /// and it has the focus whenever the app takes text. The app takes the keys; only what an
    /// input method or a dead key makes is typed into the field ([`crate::typing`]).
    Desktop,
    /// Step 15's visible 52 px row + Send button below `#term` (`mr.text_field=always`).
    Bar,
}

impl FieldPresentation {
    /// Whether the native `<textarea>` / `<input>` participates in input and focus.
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// Whether `#field` occupies a visible flex row below `#term`.
    pub const fn takes_layout_height(self) -> bool {
        matches!(self, Self::Bar)
    }
}

/// Overlay `<textarea>`/`<input>` font size and transform scale for `font_px`
/// (`10..=24` clamped `>= 10`) so computed `font-size` stays `>= 16px` against iOS Safari
/// focus zoom while visual advance matches `font_px`.
///
/// Returns `(field_font_px, scale, inv_scale)`.
pub fn overlay_field_scale(font_px: u8) -> (u8, f64, f64) {
    let px = font_px.max(10);
    if px < 16 {
        let f = f64::from(px);
        (16, f / 16.0, 16.0 / f)
    } else {
        (px, 1.0, 1.0)
    }
}

/// When and how the native HTML text field is shown (docs/WEB-PHASE-2.md §3, Task 129).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldMode {
    /// An invisible field over the focused text cells: the phones' on coarse pointers and
    /// after a touch, a computer's with a mouse.
    #[default]
    Auto,
    /// Always shows step 15's visible 52 px row and Send button (for desktop IME users /
    /// fallback).
    Always,
    /// Never enabled, even on coarse pointers.
    Never,
}

impl FieldMode {
    /// Parses a stored setting (`"auto"`, `"always"`, `"never"`). Unknown or missing
    /// values fall back to [`FieldMode::Auto`].
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(value) = raw else {
            return Self::Auto;
        };
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("always") {
            Self::Always
        } else if trimmed.eq_ignore_ascii_case("never") {
            Self::Never
        } else {
            Self::Auto
        }
    }

    /// Presentation of `#field` given `coarse_media` and the most recent pointer type
    /// (`Some(true)` for touch, `Some(false)` for mouse, `None` before pointer input or
    /// after a `(pointer: coarse)` media-query change).
    pub const fn presentation_for(
        self,
        coarse_media: bool,
        last_pointer_is_touch: Option<bool>,
    ) -> FieldPresentation {
        let effective_touch = match last_pointer_is_touch {
            Some(touch) => touch,
            None => coarse_media,
        };
        match self {
            Self::Auto => {
                if effective_touch {
                    FieldPresentation::Overlay
                } else if coarse_media {
                    // A mouse on a tablet: a field with the focus would open the on-screen
                    // keyboard.
                    FieldPresentation::Hidden
                } else {
                    FieldPresentation::Desktop
                }
            }
            Self::Always => FieldPresentation::Bar,
            Self::Never => FieldPresentation::Hidden,
        }
    }

    /// Presentation of `#field` given `coarse_pointer` and whether the engine-drawn key bar
    /// is visible.
    ///
    /// On a coarse pointer with the key bar disabled (`mr.keybar=never`), falls back to the
    /// visible [`FieldPresentation::Bar`] so the Send/Submit button stays reachable even
    /// though soft-keyboard Enter inserts a line break in the composer.
    pub const fn presentation(
        self,
        coarse_pointer: bool,
        keybar_visible: bool,
    ) -> FieldPresentation {
        apply_keybar_fallback(self.presentation_for(coarse_pointer, None), !keybar_visible)
    }

    /// Presentation of `#field` for hybrid devices, following `modality` while keeping the
    /// `mr.keybar=never` fallback to [`FieldPresentation::Bar`].
    pub const fn presentation_for_modality(
        self,
        modality: PointerModality,
        keybar_suppressed: bool,
    ) -> FieldPresentation {
        apply_keybar_fallback(
            self.presentation_for(modality.coarse_media, modality.last_pointer_is_touch),
            keybar_suppressed,
        )
    }
}

const fn apply_keybar_fallback(
    presentation: FieldPresentation,
    keybar_suppressed: bool,
) -> FieldPresentation {
    match presentation {
        FieldPresentation::Overlay if keybar_suppressed => FieldPresentation::Bar,
        FieldPresentation::Overlay => FieldPresentation::Overlay,
        FieldPresentation::Hidden => FieldPresentation::Hidden,
        FieldPresentation::Desktop => FieldPresentation::Desktop,
        FieldPresentation::Bar => FieldPresentation::Bar,
    }
}

/// Converts a DOM UTF-16 code-unit offset (`selectionStart`) into a UTF-8 byte offset in
/// `text`, floored to a grapheme cluster boundary.
pub fn utf16_to_byte(text: &str, utf16_offset: u32) -> usize {
    if utf16_offset == 0 || text.is_empty() {
        return 0;
    }
    let mut units: u32 = 0;
    let mut raw_byte = text.len();
    for (idx, ch) in text.char_indices() {
        let next = units.saturating_add(ch.len_utf16() as u32);
        if next > utf16_offset {
            // Offset fell in the middle of a surrogate pair: floor to this char's start.
            raw_byte = idx;
            break;
        }
        units = next;
        if units == utf16_offset {
            raw_byte = idx + ch.len_utf8();
            break;
        }
    }
    floor_grapheme(text, raw_byte)
}

/// Converts an engine UTF-8 byte offset in `text` into a DOM UTF-16 code-unit offset
/// suitable for `setSelectionRange`.
pub fn byte_to_utf16(text: &str, byte_offset: usize) -> u32 {
    let mut end = byte_offset.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut units: usize = 0;
    for ch in text[..end].chars() {
        units = units.saturating_add(ch.len_utf16());
    }
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// The caret a DOM selection `(start, end)` (UTF-16 code units) stands for, as a
/// grapheme-aligned UTF-8 byte offset, only while the selection is collapsed. A range
/// (Android's long press selects a word) gives `None`: the engine's caret stays where it
/// was, for the next insert at it, instead of jumping to the range's start.
pub fn collapsed_caret(text: &str, start: Option<u32>, end: Option<u32>) -> Option<usize> {
    let (start, end) = (start?, end?);
    (start == end).then(|| utf16_to_byte(text, start))
}

/// Selection state read from a native HTML text control (`selectionStart`/`selectionEnd`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldSelection {
    Caret(usize),
    Range(usize, usize),
}

/// Converts DOM UTF-16 `(start, end)` selection bounds on `value` into a
/// grapheme-aligned [`FieldSelection`].
pub fn field_selection_state(
    value: &str,
    start: Option<u32>,
    end: Option<u32>,
) -> Option<FieldSelection> {
    let (s, e) = (start?, end?);
    let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
    let a = utf16_to_byte(value, lo);
    let b = utf16_to_byte(value, hi);
    if a == b {
        Some(FieldSelection::Caret(a))
    } else {
        Some(FieldSelection::Range(a, b))
    }
}

/// What the shell does with the text selected in the field before the app gets an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedStep {
    /// Nothing: the event does not touch it, or the app does it.
    Keep,
    /// The caret goes to an end of it, and it is selected no more.
    Caret {
        to_end: bool,
        /// That was all the key does.
        done: bool,
    },
    /// It is deleted, and that was all the key does.
    Delete,
}

/// What `event`, on its way to the app, does with the text selected in the field, as in any
/// text field. The app has a caret of its own: it knows what is selected in the message box
/// (and deletes or replaces that itself), not in a one-line field. The arrows up and down
/// move the caret in the message box only, and not while a completion is open there.
pub fn selected_step(event: &InputEvent, kind: TextKind, completion_open: bool) -> SelectedStep {
    let InputEvent::Key(key) = event else {
        return SelectedStep::Keep;
    };
    let ctrl = key.modifiers == KeyModifiers::CONTROL;
    let alt = key.modifiers == KeyModifiers::ALT;
    let plain = key.modifiers.is_empty();
    let caret = |to_end| SelectedStep::Caret {
        to_end,
        done: false,
    };
    let in_message = kind == TextKind::Composer;
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "any other key, also one added later, leaves the text alone"
    )]
    match key.code {
        KeyCode::Left | KeyCode::Right if plain => SelectedStep::Caret {
            to_end: key.code == KeyCode::Right,
            done: true,
        },
        KeyCode::Left if ctrl => caret(false),
        KeyCode::Right if ctrl => caret(true),
        KeyCode::Home if plain || ctrl => caret(false),
        KeyCode::End if plain || ctrl => caret(true),
        KeyCode::Up if plain && in_message && !completion_open => caret(false),
        KeyCode::Down if plain && in_message && !completion_open => caret(true),
        KeyCode::Char('a') if ctrl => caret(false),
        KeyCode::Char('e') if ctrl => caret(true),
        KeyCode::Char('b') if alt => caret(false),
        KeyCode::Char('f') if alt => caret(true),
        KeyCode::Backspace | KeyCode::Delete if !in_message => SelectedStep::Delete,
        KeyCode::Char('w') if ctrl && !in_message => SelectedStep::Delete,
        _ => SelectedStep::Keep,
    }
}

/// The field's `text` without the selected `start..end`, the caret where that was.
pub fn without_selected(text: &str, start: usize, end: usize) -> InputEvent {
    let (before, after) = (
        text.get(..start).unwrap_or(text),
        text.get(end..).unwrap_or(""),
    );
    InputEvent::Edit {
        text: [before, after].concat(),
        cursor: before.len(),
    }
}

/// Which DOM element represents the active text target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldElement {
    /// `<textarea id="field-text">` for multi-line messages.
    TextArea,
    /// `<input id="field-line">` for single-line non-secret inputs.
    LineInput,
    /// `<input id="field-secret">` for passwords and passphrases, shown as dots.
    SecretInput,
    /// A second `<input id="field-secret">`, for a secret that is shown as typed (the
    /// recovery key). It is never `type="password"`: Chrome remembers for good that an
    /// element once was, and offers to save what is typed into it later as a password.
    ShownSecretInput,
}

impl FieldElement {
    /// Whether what it holds has to be wiped when it is left.
    pub const fn is_secret(self) -> bool {
        matches!(self, Self::SecretInput | Self::ShownSecretInput)
    }

    /// The control of a secret, `masked` when it is shown as dots.
    pub const fn for_secret(masked: bool) -> Self {
        if masked {
            Self::SecretInput
        } else {
            Self::ShownSecretInput
        }
    }

    /// The control of a secret on a computer, where the app shows it. A password field keeps
    /// input methods from showing and learning what is typed, but has the browser's password
    /// manager over the page: Firefox's opens a list there that takes Enter and the arrows from
    /// the app. Where a text field can keep the input methods away as well (`text_is_private`),
    /// it is that.
    pub const fn for_secret_on_a_computer(text_is_private: bool) -> Self {
        Self::for_secret(!text_is_private)
    }
}

/// Transition actions enforcing the single-mounted-control rule inside `#field`.
/// When swapping between two active controls, callers attach, configure, and (if planned)
/// focus `attach` first, then apply the detach/wipe actions in the same synchronous turn
/// so DOM focus transfers directly `old -> new` with no unfocused gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountTransition {
    pub detach_textarea: bool,
    pub detach_line: bool,
    /// The secret control to wipe, neutralize and detach.
    pub leave_secret: Option<FieldElement>,
    /// Control to insert before `#field-send` when switching from a different control;
    /// `None` when staying on the same control or unmounting everything.
    pub attach: Option<FieldElement>,
}

/// Pure transition plan keeping at most one input control attached to `#field` at a time.
/// Leaving a secret's control always wipes, neutralizes, and detaches it;
/// staying on the same control is a no-op so focus and IME composition stay intact.
pub const fn mount_transition(
    prev: Option<FieldElement>,
    next: Option<FieldElement>,
) -> MountTransition {
    let changed = !matches!(
        (prev, next),
        (None, None)
            | (Some(FieldElement::TextArea), Some(FieldElement::TextArea))
            | (Some(FieldElement::LineInput), Some(FieldElement::LineInput))
            | (
                Some(FieldElement::SecretInput),
                Some(FieldElement::SecretInput)
            )
            | (
                Some(FieldElement::ShownSecretInput),
                Some(FieldElement::ShownSecretInput)
            )
    );
    if !changed {
        return MountTransition {
            detach_textarea: false,
            detach_line: false,
            leave_secret: None,
            attach: None,
        };
    }
    let leaving_textarea = matches!(prev, Some(FieldElement::TextArea));
    let leaving_line = matches!(prev, Some(FieldElement::LineInput));
    MountTransition {
        detach_textarea: leaving_textarea,
        detach_line: leaving_line,
        leave_secret: match prev {
            Some(element) if element.is_secret() => prev,
            _ => None,
        },
        attach: next,
    }
}

/// Pure DOM attribute set derived from [`TextKind`] and [`EnterHint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldAttrs {
    pub element: FieldElement,
    /// `"search"`, `"text"`, or `"password"` for `<input>` controls; `""` for `TextArea`.
    /// (`LineKind::Url` uses `"text"` + `inputmode="url"` so the browser never trims spaces.)
    pub input_type: &'static str,
    /// `"text"`, `"url"`, or `"search"`; `""` when omitted (`SecretInput`).
    pub input_mode: &'static str,
    pub enter_key_hint: &'static str,
    /// `"off"`, `"username"`, or `"current-password"`.
    pub autocomplete: &'static str,
    pub autocapitalize: &'static str,
    pub autocorrect: &'static str,
    pub spellcheck: &'static str,
    /// Adds `data-1p-ignore`, `data-lpignore="true"`, and `data-bwignore="true"` for
    /// one-off secrets so password managers leave recovery keys and passphrases alone.
    pub suppress_password_managers: bool,
}

/// [`attrs_for_phone`] with a new line from the soft keyboard's Return.
pub const fn attrs_for(kind: TextKind, enter: EnterHint) -> FieldAttrs {
    attrs_for_phone(kind, enter, false)
}

/// Maps `kind` and `enter` to the native element and its attributes. With
/// `phone_enter_sends` (the setting "Enter on phones") the composer's Return key says
/// "send" instead of showing a line break.
pub const fn attrs_for_phone(
    kind: TextKind,
    enter: EnterHint,
    phone_enter_sends: bool,
) -> FieldAttrs {
    let enter_key_hint = match enter {
        EnterHint::Done => "done",
        EnterHint::Go => "go",
        EnterHint::Next => "next",
        EnterHint::Search => "search",
        EnterHint::Send => "send",
    };
    match kind {
        TextKind::Composer => FieldAttrs {
            element: FieldElement::TextArea,
            input_type: "",
            input_mode: "text",
            // Soft keyboard Enter inserts a line break in the composer unless the setting
            // "Enter on phones" says send; the Send block sends either way.
            enter_key_hint: if phone_enter_sends { "send" } else { "enter" },
            autocomplete: "off",
            autocapitalize: "sentences",
            autocorrect: "on",
            spellcheck: "true",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Url) => FieldAttrs {
            element: FieldElement::LineInput,
            // Use `type="text"` + `inputmode="url"` so mobile browsers show the URL
            // keyboard without HTML URL inputs trimming leading/trailing spaces out of
            // `.value` (which would leave `value != text` forever and break IME composition).
            input_type: "text",
            input_mode: "url",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Search) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "search",
            input_mode: "search",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Username) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "username",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Prose) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "sentences",
            autocorrect: "on",
            spellcheck: "true",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Identifier) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Secret { masked, kind } => {
            let (autocomplete, suppress_password_managers) = match kind {
                SecretKind::LoginPassword => ("current-password", false),
                SecretKind::OneOffSecret => ("off", true),
            };
            FieldAttrs {
                element: FieldElement::for_secret(masked),
                input_type: if masked { "password" } else { "text" },
                input_mode: "",
                enter_key_hint,
                autocomplete,
                autocapitalize: "off",
                autocorrect: "off",
                spellcheck: "false",
                suppress_password_managers,
            }
        }
    }
}

/// Whether a composer draft is a slash command (`/…`, excluding the `//` literal-slash
/// escape). While true, phone autocorrect, spellcheck, and autocapitalize are turned off
/// so mobile keyboards (such as Gboard) do not rewrite commands like `/goto ` into `/go-to`.
pub fn is_slash_command_draft(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('/') && !trimmed.starts_with("//")
}

/// [`attrs_for_phone`] adjusted for the field's current draft text: while the composer
/// holds a slash command (`/` but not `//`), autocorrect, spellcheck, and autocapitalize
/// stay off on phones and flip back on once the draft is cleared, sent, or plain text.
pub fn attrs_for_phone_text(
    kind: TextKind,
    enter: EnterHint,
    phone_enter_sends: bool,
    text: &str,
) -> FieldAttrs {
    let mut attrs = attrs_for_phone(kind, enter, phone_enter_sends);
    if kind == TextKind::Composer && is_slash_command_draft(text) {
        attrs.autocapitalize = "off";
        attrs.autocorrect = "off";
        attrs.spellcheck = "false";
    }
    attrs
}

/// How a `keydown` inside the native text field should be handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKeyAction {
    /// Let the browser's text field handle it natively (typing, IME composition,
    /// Backspace/Delete, Left/Right/Home/End, copy/cut/paste/select-all/undo/word-moves).
    Native,
    /// Suppress the key without forwarding it to the engine and without letting the
    /// browser insert a newline (Safari's confirming `Enter` right after `compositionend`).
    Ignore,
    /// Forward to the engine (caller still checks `keys::accepts(key, shell.binds(key))`).
    Engine(KeyEvent),
    /// The soft keyboard's Return sends the message (the setting "Enter on phones"):
    /// `ShellCommand::Submit`, with the keyboard left as it is.
    Submit,
}

/// Whether `event` is a platform-standard text-editing chord inside a native field
/// (copy, cut, paste, select all, undo/redo, word move, word delete).
fn is_native_field_editing_chord(event: KeyEvent) -> bool {
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    let alt = event.modifiers.contains(KeyModifiers::ALT);
    let shift = event.modifiers.contains(KeyModifiers::SHIFT);
    if event.code == KeyCode::Insert && shift && !ctrl && !alt {
        // Shift-Insert paste.
        return true;
    }
    if ctrl && !alt {
        return matches!(
            event.code,
            KeyCode::Char('c' | 'C' | 'x' | 'X' | 'v' | 'V' | 'a' | 'A' | 'z' | 'Z' | 'y' | 'Y')
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Backspace
                | KeyCode::Delete
        );
    }
    if alt && !ctrl {
        return matches!(event.code, KeyCode::Backspace | KeyCode::Delete);
    }
    false
}

/// Routes a `keydown` that occurred while the native text field has focus
/// (docs/WEB-PHASE-2.md §3).
///
/// - While composing (IME) or when `keyCode == 229` / `"Unidentified"`, leaves the event
///   native without consuming the key bar's latch so `beforeinput` can intercept soft
///   keyboard characters when latched.
/// - When the key bar's Ctrl/Alt latch is active, applies it and routes the resulting
///   chord to the engine (even for letters like `a` or `c` that would otherwise be
///   native editing chords).
/// - Enter (unless composing), Esc, Tab, Shift-Tab, Up, Down, PageUp, PageDown, F-keys,
///   and non-editing Ctrl/Alt chords route to the engine; plain typing and platform
///   editing chords stay native.
#[cfg(test)]
pub fn route_field_key(
    down: &KeyDown<'_>,
    latch: &mut ModifierLatch,
    kind: TextKind,
    composing: bool,
    coarse_pointer: bool,
    completion_open: bool,
    hardware_keyboard: &mut HardwareKeyboard,
) -> FieldKeyAction {
    route_field_key_for(
        down,
        latch,
        kind,
        composing,
        coarse_pointer,
        completion_open,
        hardware_keyboard,
        false,
    )
}

/// [`route_field_key`] with the setting "Enter on phones": on a phone's own keyboard
/// (coarse pointer, no hardware keyboard) a plain Return in the composer sends
/// ([`FieldKeyAction::Submit`]) instead of breaking the line. An open completion still
/// takes Return, and so does a Ctrl or Alt chord (Alt-Enter is the line break).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn route_field_key_for(
    down: &KeyDown<'_>,
    latch: &mut ModifierLatch,
    kind: TextKind,
    composing: bool,
    coarse_pointer: bool,
    completion_open: bool,
    hardware_keyboard: &mut HardwareKeyboard,
    phone_enter_sends: bool,
) -> FieldKeyAction {
    route_field_key_guarded(
        down,
        latch,
        kind,
        composing,
        coarse_pointer,
        completion_open,
        hardware_keyboard,
        phone_enter_sends,
        CompositionGuard::default(),
        0.0,
    )
}

/// [`route_field_key_for`] with Safari's post-`compositionend` Enter guard.
#[allow(clippy::too_many_arguments)]
pub fn route_field_key_guarded(
    down: &KeyDown<'_>,
    latch: &mut ModifierLatch,
    kind: TextKind,
    composing: bool,
    coarse_pointer: bool,
    completion_open: bool,
    hardware_keyboard: &mut HardwareKeyboard,
    phone_enter_sends: bool,
    composition_guard: CompositionGuard,
    now_ms: f64,
) -> FieldKeyAction {
    if composing
        || down.composing
        || down.meta
        || down.key_code == 229
        || matches!(down.key, "Process" | "Unidentified" | "")
    {
        return FieldKeyAction::Native;
    }

    if composition_guard.ignores(down, now_ms) {
        return FieldKeyAction::Ignore;
    }

    if latch.is_active() {
        return match keybar::apply_keydown(latch, *down) {
            Some(ev) => FieldKeyAction::Engine(ev),
            None => FieldKeyAction::Native,
        };
    }

    // Observe hardware keydowns only in the composer so raw Android digits in a one-line
    // field (e.g. homeserver port) or secret field never flip composer Enter to Send.
    if kind == TextKind::Composer {
        hardware_keyboard.observe_field_keydown(down);
    }

    let Some(ev) = keys::key_event(down) else {
        return FieldKeyAction::Native;
    };

    if is_native_field_editing_chord(ev) {
        return FieldKeyAction::Native;
    }

    match ev.code {
        KeyCode::Enter => match kind {
            // In the composer:
            // - While a completion popup (mention/emoji/command) is open, plain Enter
            //   routes to the engine to accept the completion even on coarse pointers.
            // - Otherwise on a coarse primary pointer (phone/tablet), soft keyboards like
            //   Android Gboard emit `code: "Enter"` for Return, so plain/Shift Enter stays
            //   native (inserts a line break) unless a hardware keyboard is active
            //   (`seen && !soft_open`).
            // - On a fine pointer (desktop) or active hardware keyboard, physical Enter
            //   (`"Enter"` / `"NumpadEnter"`) routes to the engine (Enter sends,
            //   Shift-Enter breaks line), while non-physical Enter stays native.
            TextKind::Composer => {
                if completion_open && ev.modifiers == KeyModifiers::NONE {
                    FieldKeyAction::Engine(ev)
                } else if coarse_pointer && !hardware_keyboard.is_active() {
                    if ev
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    {
                        FieldKeyAction::Engine(ev)
                    } else if phone_enter_sends && ev.modifiers == KeyModifiers::NONE {
                        FieldKeyAction::Submit
                    } else {
                        FieldKeyAction::Native
                    }
                } else if matches!(down.code, "Enter" | "NumpadEnter") {
                    FieldKeyAction::Engine(ev)
                } else {
                    FieldKeyAction::Native
                }
            }
            TextKind::Line(_) | TextKind::Secret { .. } => {
                FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            }
        },
        KeyCode::Esc
        | KeyCode::Tab
        | KeyCode::BackTab
        | KeyCode::Up
        | KeyCode::Down
        | KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::F(_) => FieldKeyAction::Engine(ev),
        KeyCode::Backspace
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::Delete
        | KeyCode::Insert
        | KeyCode::Char(_)
        | KeyCode::Null
        | KeyCode::CapsLock
        | KeyCode::ScrollLock
        | KeyCode::NumLock
        | KeyCode::PrintScreen
        | KeyCode::Pause
        | KeyCode::Menu
        | KeyCode::KeypadBegin
        | KeyCode::Media(_)
        | KeyCode::Modifier(_) => {
            if ev
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                FieldKeyAction::Engine(ev)
            } else {
                FieldKeyAction::Native
            }
        }
    }
}

/// How a `beforeinput` event on the native text field should be handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeInputAction {
    /// Allow the browser's edit to proceed (followed by `input` -> `InputEvent::Edit`).
    Allow,
    /// Prevent insertion and send a latched modified key to the engine.
    Key(KeyEvent),
    /// Prevent inserting a line break and submit via `Enter` (handles mobile soft
    /// keyboards whose Send/Go/Next key emits `insertLineBreak` instead of `keydown`
    /// `"Enter"`).
    Submit,
}

/// Decides how to handle `beforeinput` on the native text field:
/// 1. A line break (`insertLineBreak`, `insertParagraph`, or `insertText("\n")`) outside
///    an input-method composition, in the order: in the composer a latched Ctrl/Alt of the
///    key bar goes with it as Enter ([`BeforeInputAction::Key`]; Alt-Enter is the line
///    break), then an open completion takes it, then the setting "Enter on phones" sends
///    ([`BeforeInputAction::Submit`], on a phone's own keyboard only); otherwise the
///    break is inserted. One-line and secret fields submit.
/// 2. When step 14's Ctrl/Alt latch is armed and a single character is inserted
///    (`insertText` or `insertCompositionText`), consumes the latch via
///    [`ModifierLatch::apply_text`] and returns [`BeforeInputAction::Key`].
/// 3. Everything else (including `insertFromPaste`, autocorrect, dictation, deletions)
///    is allowed natively.
#[cfg(test)]
pub fn beforeinput_action(
    input_type: &str,
    data: Option<&str>,
    latch: &mut ModifierLatch,
    kind: TextKind,
    composing: bool,
    completion_open: bool,
) -> BeforeInputAction {
    beforeinput_action_for(
        input_type,
        data,
        latch,
        kind,
        composing,
        completion_open,
        PhoneKeyboard::default(),
    )
}

/// What `beforeinput_action_for` needs to know about the phone's keyboard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhoneKeyboard {
    /// The pointer is coarse (a phone or tablet).
    pub coarse_pointer: bool,
    /// A physical keyboard was seen typing in the composer ([`HardwareKeyboard::is_active`]).
    pub hardware_active: bool,
    /// The setting "Enter on phones" says send.
    pub enter_sends: bool,
}

impl PhoneKeyboard {
    /// Whether a soft keyboard's Return sends: the setting is on, on a phone's own
    /// keyboard.
    const fn sends(self) -> bool {
        self.enter_sends && self.coarse_pointer && !self.hardware_active
    }
}

/// [`beforeinput_action`] with the phone's keyboard and the setting "Enter on phones".
pub fn beforeinput_action_for(
    input_type: &str,
    data: Option<&str>,
    latch: &mut ModifierLatch,
    kind: TextKind,
    composing: bool,
    completion_open: bool,
    phone: PhoneKeyboard,
) -> BeforeInputAction {
    let is_line_break = matches!(input_type, "insertLineBreak" | "insertParagraph")
        || (input_type == "insertText" && data == Some("\n"));
    if is_line_break {
        if composing {
            return BeforeInputAction::Allow;
        }
        return match kind {
            TextKind::Composer => {
                if latch.is_active() {
                    // The latched modifier goes with the Return: Alt-Enter is the line
                    // break the phone has no key for.
                    let modifiers = latch.modifiers();
                    latch.clear_latched();
                    BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, modifiers))
                } else if completion_open {
                    BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                } else if phone.sends() {
                    BeforeInputAction::Submit
                } else {
                    BeforeInputAction::Allow
                }
            }
            TextKind::Line(_) | TextKind::Secret { .. } => BeforeInputAction::Submit,
        };
    }
    if latch.is_active()
        && matches!(input_type, "insertText" | "insertCompositionText")
        && let Some(text) = data
        && let Some(key) = keybar::apply_text(latch, text)
    {
        return BeforeInputAction::Key(key);
    }
    BeforeInputAction::Allow
}

/// Lightweight identity of the engine's current text focus (carries no text or secrets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldTarget {
    pub kind: TextKind,
    pub label: &'static str,
    pub focused: bool,
    pub auto_focus: bool,
}

/// How the current shell work relates to a user gesture for focusing the native field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GestureFocus {
    /// Background work (tick, matrix event, frame, focus-loss): never open a closed
    /// keyboard, while keeping an open keyboard open across `<textarea>` <-> `<input>`
    /// swaps.
    #[default]
    None,
    /// Preserve existing keyboard state (`#field-send` button, soft-keyboard submit):
    /// keep an open keyboard open across `<textarea>` <-> `<input>` swaps, and never
    /// open a closed keyboard.
    Preserve,
    /// Hardware/software keydown, latched `beforeinput` chord, or key-bar button (`☰`,
    /// `Tab`, `Enter`, arrows).
    KeyOrBar,
    /// Mouse click or touch tap on `#term`; `tapped_text_hit` is true when the tap
    /// landed directly on a text input, its label, or the composer.
    GridTap { tapped_text_hit: bool },
}

/// Whether the shell should synchronously call `.focus()` on the active native text field
/// inside the current user gesture so mobile soft keyboards open (and stay open across
/// `<textarea>` <-> `<input type=password>` swaps) without popping up unasked when
/// opening passive/non-auto-focus popups, tapping rooms, returning to the room list,
/// closing a viewer, or tapping Send with the keyboard closed.
pub fn should_focus_after_gesture(
    before: Option<FieldTarget>,
    after: Option<FieldTarget>,
    gesture: GestureFocus,
    was_dom_focused: bool,
) -> bool {
    let Some(after) = after else {
        return false;
    };
    if !after.focused {
        return false;
    }
    let after_el = attrs_for(after.kind, EnterHint::Done).element;
    let element_swapped =
        before.is_none_or(|b| attrs_for(b.kind, EnterHint::Done).element != after_el);
    match gesture {
        GestureFocus::None | GestureFocus::Preserve => was_dom_focused && element_swapped,
        GestureFocus::GridTap {
            tapped_text_hit: true,
        } => true,
        GestureFocus::GridTap {
            tapped_text_hit: false,
        } => {
            if was_dom_focused {
                element_swapped && !should_blur_after_gesture(before, Some(after), gesture, true)
            } else {
                after.auto_focus && before != Some(after)
            }
        }
        GestureFocus::KeyOrBar => {
            if was_dom_focused {
                element_swapped
            } else {
                after.auto_focus && before != Some(after)
            }
        }
    }
}

/// Whether the shell should explicitly blur an already-focused native text field after
/// `gesture` (for example, tapping a non-text row such as `"▸ Room settings"` or opening
/// `Room info` from the command palette, so Android Chrome closes / does not re-pop the
/// soft keyboard).
pub fn should_blur_after_gesture(
    before: Option<FieldTarget>,
    after: Option<FieldTarget>,
    gesture: GestureFocus,
    was_dom_focused: bool,
) -> bool {
    if !was_dom_focused {
        return false;
    }
    let Some(after) = after else {
        return false;
    };
    match gesture {
        GestureFocus::GridTap {
            tapped_text_hit: false,
        } => {
            !after.auto_focus
                && !(after.kind == TextKind::Composer
                    && before.is_some_and(|b| b.label == "Find a command"))
        }
        GestureFocus::KeyOrBar | GestureFocus::Preserve => {
            !after.auto_focus
                && before != Some(after)
                && matches!(after.label, "Filter" | "Filter rooms")
        }
        GestureFocus::None
        | GestureFocus::GridTap {
            tapped_text_hit: true,
        } => false,
    }
}

/// What one sync of the native field does with the DOM focus, decided from the targets,
/// the gesture and the focus before any value is written, so that the value sync knows
/// whether it may move a control's caret ([`FieldFocusPlan::may_set_caret`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldFocusPlan {
    /// The target's control gets the focus inside this gesture (`.focus()`), then its caret.
    Focus,
    /// The control that has the focus keeps it.
    Keep,
    /// No control has the focus and none gets it: the keyboard stays closed.
    StayClosed,
    /// A control that has the focus loses it: the app's target is not focused, or the
    /// gesture closes the keyboard ([`should_blur_after_gesture`]).
    Release,
}

/// The [`FieldFocusPlan`] for one sync from `before` to `after` after `gesture`, with
/// `was_dom_focused` telling whether `#field-text` or `#field-secret` had the DOM focus
/// when the sync began.
pub fn field_focus_plan(
    before: Option<FieldTarget>,
    after: Option<FieldTarget>,
    gesture: GestureFocus,
    was_dom_focused: bool,
) -> FieldFocusPlan {
    if !after.is_some_and(|target| target.focused)
        || should_blur_after_gesture(before, after, gesture, was_dom_focused)
        || secret_field_went(before, after, gesture)
    {
        FieldFocusPlan::Release
    } else if should_focus_after_gesture(before, after, gesture, was_dom_focused) {
        FieldFocusPlan::Focus
    } else if was_dom_focused {
        FieldFocusPlan::Keep
    } else {
        FieldFocusPlan::StayClosed
    }
}

/// Whether the app took a field for a secret away by itself, and shows another field now, one
/// for another secret included. The focus does not go on to that one: what the keyboard still
/// sends was typed for the first. (Going from one field of a form to the next is a gesture of
/// the user's.)
fn secret_field_went(
    before: Option<FieldTarget>,
    after: Option<FieldTarget>,
    gesture: GestureFocus,
) -> bool {
    let field = |target: FieldTarget| (target.kind, target.label);
    matches!(gesture, GestureFocus::None)
        && before.is_some_and(|before| {
            matches!(before.kind, TextKind::Secret { .. })
                && after.map(field) != Some(field(before))
        })
}

impl FieldFocusPlan {
    /// Whether the value sync may set the caret (`setSelectionRange`) of a control, given
    /// whether that control has the DOM focus. Only of one that has it and keeps it: iOS
    /// WebKit gives the focus to a control whose selection is set inside a tap, and that
    /// wakes the keyboard's accessory bar (^ v ✓) with no keyboard under it when the
    /// control was not meant to be focused, or is blurred right after. A control this sync
    /// focuses gets its caret after `.focus()`.
    pub fn may_set_caret(self, control_focused: bool) -> bool {
        control_focused && matches!(self, Self::Focus | Self::Keep)
    }

    /// Whether a field control may have the DOM focus when the sync ends. When not, the
    /// sync blurs the control that has it then, read again after the value was written
    /// rather than taken from the start of the sync.
    pub fn ends_focused(self) -> bool {
        matches!(self, Self::Focus | Self::Keep)
    }
}

/// The caret (UTF-16) the value sync puts into a control with `setSelectionRange`, or
/// `None` to leave its selection alone. `current` is the control's value before the sync
/// and `selection` its selection then (`(None, None)` when not read); `text` and
/// `cursor` are the app's. The app's caret goes after a new value, and over a collapsed
/// caret elsewhere in the same text (a click into the drawn composer), never over a
/// range the user selected, and never unless `may_set_caret`
/// ([`FieldFocusPlan::may_set_caret`]).
pub fn caret_for_value_sync(
    may_set_caret: bool,
    current: &str,
    selection: (Option<u32>, Option<u32>),
    text: &str,
    cursor: usize,
) -> Option<u32> {
    if !may_set_caret {
        return None;
    }
    if current != text {
        return Some(byte_to_utf16(text, cursor));
    }
    match selection {
        (Some(start), Some(end)) if start == end && utf16_to_byte(current, start) != cursor => {
            Some(byte_to_utf16(text, cursor))
        }
        _ => None,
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

/// Non-secret snapshot of the last synchronized native text field state, used to skip
/// redundant DOM writes on idle ticks and unchanged events without retaining message text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SyncedFieldSnapshot {
    pub target: FieldTarget,
    pub cursor: usize,
    pub text_digest: [u8; 32],
    pub submit_label: &'static str,
    pub submit_enabled: bool,
    pub enter_hint: EnterHint,
    pub phone_enter_sends: bool,
    pub control_focused: Option<FieldElement>,
    pub composing: bool,
}

impl std::fmt::Debug for SyncedFieldSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncedFieldSnapshot")
            .field("target", &self.target)
            .field("cursor", &self.cursor)
            .field("text_digest", &"<text digest>")
            .field("submit_label", &self.submit_label)
            .field("submit_enabled", &self.submit_enabled)
            .field("enter_hint", &self.enter_hint)
            .field("phone_enter_sends", &self.phone_enter_sends)
            .field("control_focused", &self.control_focused)
            .field("composing", &self.composing)
            .finish()
    }
}

impl SyncedFieldSnapshot {
    /// Builds a snapshot for a non-secret text focus (`None` for secrets so password or
    /// recovery-key inputs never bypass synchronization or cache digests).
    #[allow(clippy::too_many_arguments)]
    pub fn from_non_secret(
        target: FieldTarget,
        text: &str,
        cursor: usize,
        submit_label: &'static str,
        submit_enabled: bool,
        enter_hint: EnterHint,
        phone_enter_sends: bool,
        control_focused: Option<FieldElement>,
        composing: bool,
    ) -> Option<Self> {
        if matches!(target.kind, TextKind::Secret { .. }) {
            return None;
        }
        let digest = Sha256::digest(text.as_bytes());
        let mut text_digest = [0u8; 32];
        text_digest.copy_from_slice(&digest);
        Some(Self {
            target,
            cursor,
            text_digest,
            submit_label,
            submit_enabled,
            enter_hint,
            phone_enter_sends,
            control_focused,
            composing,
        })
    }
}

/// Whether `TextField::sync` may skip all DOM writes because the non-secret target, text,
/// caret, submit button, composition flag, and DOM focus state are unchanged and no gesture
/// or forced resync was requested.
pub fn can_skip_field_sync(
    last: Option<SyncedFieldSnapshot>,
    next: Option<SyncedFieldSnapshot>,
    gesture: GestureFocus,
    force_sync: bool,
) -> bool {
    !force_sync && matches!(gesture, GestureFocus::None) && last.is_some() && last == next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybar::{BarKey, LatchState};

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    fn down<'a>(key: &'a str, code: &'a str) -> KeyDown<'a> {
        KeyDown {
            key,
            code,
            ..KeyDown::default()
        }
    }

    #[test]
    fn field_mode_parses_setting_and_respects_coarse_pointer() {
        assert_eq!(FieldMode::parse(None), FieldMode::Auto);
        assert_eq!(FieldMode::parse(Some("")), FieldMode::Auto);
        assert_eq!(FieldMode::parse(Some("auto")), FieldMode::Auto);
        assert_eq!(FieldMode::parse(Some(" ALWAYS ")), FieldMode::Always);
        assert_eq!(FieldMode::parse(Some("never")), FieldMode::Never);
        assert_eq!(FieldMode::parse(Some("bogus")), FieldMode::Auto);

        assert_eq!(
            FieldMode::Auto.presentation(false, false),
            FieldPresentation::Desktop
        );
        assert_eq!(
            FieldMode::Auto.presentation(false, true),
            FieldPresentation::Desktop
        );
        assert_eq!(
            FieldMode::Auto.presentation(true, true),
            FieldPresentation::Overlay
        );
        assert_eq!(
            FieldMode::Auto.presentation(true, false),
            FieldPresentation::Bar
        );
        assert_eq!(
            FieldMode::Always.presentation(false, false),
            FieldPresentation::Bar
        );
        assert_eq!(
            FieldMode::Always.presentation(true, true),
            FieldPresentation::Bar
        );
        assert_eq!(
            FieldMode::Never.presentation(false, false),
            FieldPresentation::Hidden
        );
        assert_eq!(
            FieldMode::Never.presentation(true, false),
            FieldPresentation::Hidden
        );
        assert_eq!(
            FieldMode::Never.presentation(true, true),
            FieldPresentation::Hidden
        );
        assert!(!FieldPresentation::Hidden.is_active());
        assert!(FieldPresentation::Overlay.is_active());
        assert!(FieldPresentation::Bar.is_active());
        assert!(FieldPresentation::Desktop.is_active());
        assert!(!FieldPresentation::Desktop.takes_layout_height());
        assert!(!FieldPresentation::Overlay.takes_layout_height());
        assert!(FieldPresentation::Bar.takes_layout_height());
    }

    #[test]
    fn only_a_collapsed_selection_is_a_caret() {
        // Collapsed: at the start, in the middle, at the end.
        assert_eq!(collapsed_caret("aa\nbb", Some(0), Some(0)), Some(0));
        assert_eq!(collapsed_caret("aa\nbb", Some(2), Some(2)), Some(2));
        assert_eq!(collapsed_caret("aa\nbb", Some(5), Some(5)), Some(5));
        // A range (Android's long press selects a word) moves nothing.
        assert_eq!(collapsed_caret("aa\nbb", Some(0), Some(2)), None);
        assert_eq!(collapsed_caret("aa\nbb", Some(3), Some(5)), None);
        // UTF-16 units to bytes: the surrogate pair is two units and four bytes.
        assert_eq!(collapsed_caret("a🐀b", Some(3), Some(3)), Some(5));
        // Unknown bounds (a control without selection) are no caret.
        assert_eq!(collapsed_caret("aa", None, Some(1)), None);
        assert_eq!(collapsed_caret("aa", Some(1), None), None);
        assert_eq!(collapsed_caret("aa", None, None), None);
    }

    #[test]
    fn a_key_of_the_app_gives_up_or_deletes_what_is_selected() {
        const COMPOSER: TextKind = TextKind::Composer;
        const LINE: TextKind = TextKind::Line(LineKind::Identifier);
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        let step = |code, mods, kind, completion| {
            selected_step(
                &InputEvent::Key(KeyEvent::new(code, mods)),
                kind,
                completion,
            )
        };
        let to_start = SelectedStep::Caret {
            to_end: false,
            done: false,
        };
        let to_end = SelectedStep::Caret {
            to_end: true,
            done: false,
        };
        for kind in [COMPOSER, LINE] {
            for completion in [false, true] {
                // An arrow only gives the range up.
                for (code, end) in [(KeyCode::Left, false), (KeyCode::Right, true)] {
                    assert_eq!(
                        step(code, NONE, kind, completion),
                        SelectedStep::Caret {
                            to_end: end,
                            done: true
                        }
                    );
                }
                // What moves farther starts from that end.
                for (code, mods) in [
                    (KeyCode::Left, CTRL),
                    (KeyCode::Home, NONE),
                    (KeyCode::Char('a'), CTRL),
                    (KeyCode::Char('b'), ALT),
                ] {
                    assert_eq!(step(code, mods, kind, completion), to_start, "{code:?}");
                }
                for (code, mods) in [
                    (KeyCode::Right, CTRL),
                    (KeyCode::End, NONE),
                    (KeyCode::Char('e'), CTRL),
                    (KeyCode::Char('f'), ALT),
                ] {
                    assert_eq!(step(code, mods, kind, completion), to_end, "{code:?}");
                }
                // Other shortcuts leave it alone.
                for (code, mods) in [
                    (KeyCode::Char('p'), CTRL),
                    (KeyCode::Char('f'), CTRL),
                    (KeyCode::Char('1'), ALT),
                    (KeyCode::Up, ALT),
                    (KeyCode::Left, ALT),
                    (KeyCode::Enter, ALT),
                    (KeyCode::Esc, NONE),
                    (KeyCode::Tab, NONE),
                ] {
                    assert_eq!(
                        step(code, mods, kind, completion),
                        SelectedStep::Keep,
                        "{code:?}"
                    );
                }
                assert_eq!(
                    selected_step(&InputEvent::Shell(ShellCommand::Palette), kind, completion),
                    SelectedStep::Keep
                );
            }
        }
        // Up and down are the caret's in the message box alone; elsewhere they choose from a
        // list.
        assert_eq!(step(KeyCode::Up, NONE, COMPOSER, false), to_start);
        assert_eq!(step(KeyCode::Down, NONE, COMPOSER, false), to_end);
        for code in [KeyCode::Up, KeyCode::Down] {
            assert_eq!(step(code, NONE, COMPOSER, true), SelectedStep::Keep);
            assert_eq!(step(code, NONE, LINE, false), SelectedStep::Keep);
        }
        // The app deletes what is selected in the message box; it does not know the range of
        // another field.
        for (code, mods) in [
            (KeyCode::Backspace, CTRL),
            (KeyCode::Backspace, ALT),
            (KeyCode::Delete, CTRL),
            (KeyCode::Char('w'), CTRL),
        ] {
            assert_eq!(step(code, mods, LINE, false), SelectedStep::Delete);
            assert_eq!(step(code, mods, COMPOSER, false), SelectedStep::Keep);
        }
    }

    #[test]
    fn without_what_is_selected_the_caret_is_where_it_was() {
        let cut = |text: &str, start, end| match without_selected(text, start, end) {
            InputEvent::Edit { text, cursor } => (text, cursor),
            other => panic!("not an edit: {other:?}"),
        };
        assert_eq!(cut("old draft kept", 4, 9), ("old  kept".to_owned(), 4));
        assert_eq!(cut("old", 0, 3), (String::new(), 0));
        assert_eq!(cut("a😀b", 1, 5), ("ab".to_owned(), 1));
        // Never outside the text.
        assert_eq!(cut("old", 3, 9), ("old".to_owned(), 3));
    }

    #[test]
    fn field_selection_state_handles_ascii_emoji_collapsed_and_none() {
        assert_eq!(
            field_selection_state("hello world here", Some(6), Some(11)),
            Some(FieldSelection::Range(6, 11))
        );
        // Swapped bounds normalize cleanly.
        assert_eq!(
            field_selection_state("hello world here", Some(11), Some(6)),
            Some(FieldSelection::Range(6, 11))
        );
        // Multi-byte astral emoji: 😀 is 2 UTF-16 code units and 4 UTF-8 bytes.
        assert_eq!(
            field_selection_state("a😀b", Some(1), Some(3)),
            Some(FieldSelection::Range(1, 5))
        );
        assert_eq!(
            field_selection_state("a😀b", Some(3), Some(4)),
            Some(FieldSelection::Range(5, 6))
        );
        // Mid-surrogate bounds floor to the same grapheme -> collapsed caret.
        assert_eq!(
            field_selection_state("a😀b", Some(1), Some(2)),
            Some(FieldSelection::Caret(1))
        );
        // Collapsed carets and empty string.
        assert_eq!(
            field_selection_state("a😀b", Some(3), Some(3)),
            Some(FieldSelection::Caret(5))
        );
        assert_eq!(
            field_selection_state("", Some(0), Some(0)),
            Some(FieldSelection::Caret(0))
        );
        // Missing bounds return None.
        assert_eq!(field_selection_state("aa", None, Some(1)), None);
        assert_eq!(field_selection_state("aa", Some(1), None), None);
        assert_eq!(field_selection_state("aa", None, None), None);
    }

    #[test]
    fn utf16_and_byte_caret_round_trip_on_grapheme_boundaries() {
        // ASCII
        assert_eq!(utf16_to_byte("hello", 0), 0);
        assert_eq!(utf16_to_byte("hello", 3), 3);
        assert_eq!(utf16_to_byte("hello", 99), 5);
        assert_eq!(byte_to_utf16("hello", 3), 3);
        assert_eq!(byte_to_utf16("hello", 99), 5);

        // Multi-byte BMP (ü = 2 UTF-8 bytes, 1 UTF-16 unit; 中 = 3 UTF-8 bytes, 1 UTF-16 unit)
        let bmp = "aü中b";
        assert_eq!(utf16_to_byte(bmp, 1), 1);
        assert_eq!(utf16_to_byte(bmp, 2), 3);
        assert_eq!(utf16_to_byte(bmp, 3), 6);
        assert_eq!(utf16_to_byte(bmp, 4), 7);
        assert_eq!(byte_to_utf16(bmp, 3), 2);
        assert_eq!(byte_to_utf16(bmp, 6), 3);
        // Mid-char byte offset floors cleanly instead of panicking.
        assert_eq!(byte_to_utf16(bmp, 2), 1);

        // Astral emoji: 😀 is 4 UTF-8 bytes and 2 UTF-16 code units (surrogate pair).
        let emoji = "a😀b";
        assert_eq!(utf16_to_byte(emoji, 1), 1);
        // Mid-surrogate offset (2) floors to start of 😀 (byte 1).
        assert_eq!(utf16_to_byte(emoji, 2), 1);
        assert_eq!(utf16_to_byte(emoji, 3), 5);
        assert_eq!(utf16_to_byte(emoji, 4), 6);
        assert_eq!(byte_to_utf16(emoji, 5), 3);

        // Combining mark: "e\u{0301}" is one grapheme (2 UTF-16 units, 3 UTF-8 bytes).
        let combined = "e\u{0301}x";
        assert_eq!(utf16_to_byte(combined, 1), 0); // floors inside grapheme
        assert_eq!(utf16_to_byte(combined, 2), 3);
        assert_eq!(byte_to_utf16(combined, 3), 2);

        // ZWJ family emoji: single grapheme cluster across multiple code points.
        let family = "x👨\u{200d}👩\u{200d}👧y";
        let family_end = family.len() - 1;
        // Mid-ZWJ UTF-16 offset floors to start of the grapheme (byte 1).
        assert_eq!(utf16_to_byte(family, 3), 1);
        assert_eq!(
            utf16_to_byte(family, byte_to_utf16(family, family_end)),
            family_end
        );
    }

    #[test]
    fn attrs_map_composer_line_and_secrets_without_autofill_leaks() {
        let composer = attrs_for(TextKind::Composer, EnterHint::Send);
        assert_eq!(composer.element, FieldElement::TextArea);
        assert_eq!(composer.input_type, "");
        assert_eq!(composer.input_mode, "text");
        assert_eq!(composer.enter_key_hint, "enter");
        assert_eq!(composer.autocomplete, "off");
        assert_eq!(composer.autocapitalize, "sentences");
        assert_eq!(composer.autocorrect, "on");
        assert_eq!(composer.spellcheck, "true");
        assert!(!composer.suppress_password_managers);

        let url = attrs_for(TextKind::Line(LineKind::Url), EnterHint::Next);
        assert_eq!(url.element, FieldElement::LineInput);
        assert_eq!(url.input_type, "text");
        assert_eq!(url.input_mode, "url");
        assert_eq!(url.enter_key_hint, "next");
        assert_eq!(url.autocomplete, "off");
        assert_eq!(url.autocapitalize, "off");
        assert_eq!(url.autocorrect, "off");
        assert_eq!(url.spellcheck, "false");
        assert!(!url.suppress_password_managers);

        let search = attrs_for(TextKind::Line(LineKind::Search), EnterHint::Search);
        assert_eq!(search.element, FieldElement::LineInput);
        assert_eq!(search.input_type, "search");
        assert_eq!(search.input_mode, "search");
        assert_eq!(search.enter_key_hint, "search");
        assert_eq!(search.autocomplete, "off");
        assert_eq!(search.autocapitalize, "off");
        assert_eq!(search.autocorrect, "off");
        assert_eq!(search.spellcheck, "false");
        assert!(!search.suppress_password_managers);

        let username = attrs_for(TextKind::Line(LineKind::Username), EnterHint::Next);
        assert_eq!(username.element, FieldElement::LineInput);
        assert_eq!(username.input_type, "text");
        assert_eq!(username.input_mode, "text");
        assert_eq!(username.enter_key_hint, "next");
        assert_eq!(username.autocomplete, "username");
        assert_eq!(username.autocapitalize, "off");
        assert_eq!(username.autocorrect, "off");
        assert_eq!(username.spellcheck, "false");
        assert!(!username.suppress_password_managers);

        let prose = attrs_for(TextKind::Line(LineKind::Prose), EnterHint::Done);
        assert_eq!(prose.element, FieldElement::LineInput);
        assert_eq!(prose.input_type, "text");
        assert_eq!(prose.input_mode, "text");
        assert_eq!(prose.enter_key_hint, "done");
        assert_eq!(prose.autocomplete, "off");
        assert_eq!(prose.autocapitalize, "sentences");
        assert_eq!(prose.autocorrect, "on");
        assert_eq!(prose.spellcheck, "true");
        assert!(!prose.suppress_password_managers);

        let ident = attrs_for(TextKind::Line(LineKind::Identifier), EnterHint::Go);
        assert_eq!(ident.element, FieldElement::LineInput);
        assert_eq!(ident.input_type, "text");
        assert_eq!(ident.input_mode, "text");
        assert_eq!(ident.enter_key_hint, "go");
        assert_eq!(ident.autocomplete, "off");
        assert_eq!(ident.autocapitalize, "off");
        assert_eq!(ident.autocorrect, "off");
        assert_eq!(ident.spellcheck, "false");
        assert!(!ident.suppress_password_managers);

        let login_password = attrs_for(
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            EnterHint::Go,
        );
        assert_eq!(login_password.element, FieldElement::SecretInput);
        assert_eq!(login_password.input_type, "password");
        assert_eq!(login_password.input_mode, "");
        assert_eq!(login_password.enter_key_hint, "go");
        assert_eq!(login_password.autocomplete, "current-password");
        assert_eq!(login_password.autocapitalize, "off");
        assert_eq!(login_password.autocorrect, "off");
        assert_eq!(login_password.spellcheck, "false");
        assert!(!login_password.suppress_password_managers);

        let oneoff_masked = attrs_for(
            TextKind::Secret {
                masked: true,
                kind: SecretKind::OneOffSecret,
            },
            EnterHint::Go,
        );
        assert_eq!(oneoff_masked.element, FieldElement::SecretInput);
        assert_eq!(oneoff_masked.input_type, "password");
        assert_eq!(oneoff_masked.input_mode, "");
        assert_eq!(oneoff_masked.autocomplete, "off");
        assert!(oneoff_masked.suppress_password_managers);

        let recovery = attrs_for(
            TextKind::Secret {
                masked: false,
                kind: SecretKind::OneOffSecret,
            },
            EnterHint::Go,
        );
        assert_eq!(recovery.element, FieldElement::ShownSecretInput);
        assert_eq!(recovery.input_type, "text");
        assert_eq!(recovery.input_mode, "");
        assert_eq!(recovery.autocomplete, "off");
        assert_eq!(recovery.autocorrect, "off");
        assert_eq!(recovery.spellcheck, "false");
        assert!(recovery.suppress_password_managers);
    }

    #[test]
    fn a_secret_on_a_computer_is_a_password_field_unless_a_text_field_is_as_private() {
        let control = FieldElement::for_secret_on_a_computer;
        assert_eq!(control(false), FieldElement::SecretInput);
        assert_eq!(control(true), FieldElement::ShownSecretInput);
    }

    #[test]
    fn mount_transition_enforces_single_mounted_control_and_secret_wipe() {
        let all = [
            None,
            Some(FieldElement::TextArea),
            Some(FieldElement::LineInput),
            Some(FieldElement::SecretInput),
            Some(FieldElement::ShownSecretInput),
        ];
        for prev in all {
            for next in all {
                let plan = mount_transition(prev, next);
                if prev == next {
                    assert_eq!(plan.attach, None);
                    assert!(!plan.detach_textarea);
                    assert!(!plan.detach_line);
                    assert_eq!(plan.leave_secret, None);
                    continue;
                }
                assert_eq!(plan.attach, next);
                assert_eq!(plan.detach_textarea, prev == Some(FieldElement::TextArea));
                assert_eq!(plan.detach_line, prev == Some(FieldElement::LineInput));
                assert_eq!(plan.leave_secret, prev.filter(|p| p.is_secret()));
            }
        }
    }

    /// A browser offers to save what is typed into an element that was a password field
    /// once, so a control either always is one or never.
    #[test]
    fn a_control_is_always_or_never_a_password_field() {
        for kind in [SecretKind::LoginPassword, SecretKind::OneOffSecret] {
            for masked in [true, false] {
                let attrs = attrs_for(TextKind::Secret { masked, kind }, EnterHint::Go);
                assert!(attrs.element.is_secret());
                assert_eq!(
                    attrs.element == FieldElement::SecretInput,
                    attrs.input_type == "password",
                    "{kind:?}, masked {masked}"
                );
            }
        }
        for kind in [
            LineKind::Url,
            LineKind::Search,
            LineKind::Username,
            LineKind::Prose,
            LineKind::Identifier,
        ] {
            let attrs = attrs_for(TextKind::Line(kind), EnterHint::Go);
            assert!(!attrs.element.is_secret());
            assert_ne!(attrs.input_type, "password", "{kind:?}");
        }
    }

    #[test]
    fn slash_command_draft_disables_autocorrect_and_restores_after() {
        for plain in ["", "hello", "hello /goto", "//literal slash", "  //escaped"] {
            assert!(!is_slash_command_draft(plain), "plain={plain:?}");
            let attrs = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, false, plain);
            assert_eq!(attrs.autocorrect, "on", "plain={plain:?}");
            assert_eq!(attrs.spellcheck, "true", "plain={plain:?}");
            assert_eq!(attrs.autocapitalize, "sentences", "plain={plain:?}");
            assert_eq!(attrs.enter_key_hint, "enter");
        }
        for cmd in ["/", "/goto", "/goto 2026-11-30", "  /topic new"] {
            assert!(is_slash_command_draft(cmd), "cmd={cmd:?}");
            let attrs = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, false, cmd);
            assert_eq!(attrs.autocorrect, "off", "cmd={cmd:?}");
            assert_eq!(attrs.spellcheck, "false", "cmd={cmd:?}");
            assert_eq!(attrs.autocapitalize, "off", "cmd={cmd:?}");
            assert_eq!(attrs.enter_key_hint, "enter");

            let attrs_send = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, true, cmd);
            assert_eq!(attrs_send.autocorrect, "off");
            assert_eq!(attrs_send.spellcheck, "false");
            assert_eq!(attrs_send.autocapitalize, "off");
            assert_eq!(attrs_send.enter_key_hint, "send");
        }
        // Prose line fields stay on even if text starts with "/".
        let prose = attrs_for_phone_text(
            TextKind::Line(LineKind::Prose),
            EnterHint::Done,
            false,
            "/topic",
        );
        assert_eq!(prose.autocorrect, "on");
        assert_eq!(prose.spellcheck, "true");
        assert_eq!(prose.autocapitalize, "sentences");
        // Identifier, search, URL, username, and secret fields stay off regardless of text.
        for kind in [
            TextKind::Line(LineKind::Url),
            TextKind::Line(LineKind::Search),
            TextKind::Line(LineKind::Username),
            TextKind::Line(LineKind::Identifier),
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            TextKind::Secret {
                masked: false,
                kind: SecretKind::OneOffSecret,
            },
        ] {
            let attrs = attrs_for_phone_text(kind, EnterHint::Go, false, "plain");
            assert_eq!(attrs.autocorrect, "off");
            assert_eq!(attrs.spellcheck, "false");
            assert_eq!(attrs.autocapitalize, "off");
        }
    }

    #[test]
    fn route_field_key_splits_native_editing_from_engine_actions() {
        let mut latch = ModifierLatch::default();
        let mut hw = HardwareKeyboard::default();
        let composer = TextKind::Composer;
        let line = TextKind::Line(LineKind::Search);

        // Plain typing, navigation, and deletions stay native in the field (fine pointer).
        for ev in [
            down("a", "KeyA"),
            down(" ", "Space"),
            down("Backspace", "Backspace"),
            down("Delete", "Delete"),
            down("ArrowLeft", "ArrowLeft"),
            down("ArrowRight", "ArrowRight"),
            down("Home", "Home"),
            down("End", "End"),
        ] {
            assert_eq!(
                route_field_key(&ev, &mut latch, composer, false, false, false, &mut hw),
                FieldKeyAction::Native,
                "{}",
                ev.key
            );
        }

        // Platform editing chords stay native.
        for ev in [
            KeyDown {
                ctrl: true,
                ..down("c", "KeyC")
            },
            KeyDown {
                ctrl: true,
                ..down("x", "KeyX")
            },
            KeyDown {
                ctrl: true,
                ..down("v", "KeyV")
            },
            KeyDown {
                ctrl: true,
                ..down("a", "KeyA")
            },
            KeyDown {
                ctrl: true,
                ..down("z", "KeyZ")
            },
            KeyDown {
                ctrl: true,
                ..down("ArrowLeft", "ArrowLeft")
            },
            KeyDown {
                ctrl: true,
                ..down("Backspace", "Backspace")
            },
            KeyDown {
                alt: true,
                ..down("Backspace", "Backspace")
            },
            KeyDown {
                shift: true,
                ..down("Insert", "Insert")
            },
            KeyDown {
                meta: true,
                ..down("v", "KeyV")
            },
        ] {
            assert_eq!(
                route_field_key(&ev, &mut latch, composer, false, false, false, &mut hw),
                FieldKeyAction::Native,
                "{}",
                ev.key
            );
        }

        // Fine pointer: Enter while composing stays native; hardware Enter
        // (code="Enter"/"NumpadEnter") routes to the engine even without prior typing;
        // soft-keyboard Enter (empty code) stays native in Composer while submitting
        // in Line/Secret fields.
        let mut fresh_hw = HardwareKeyboard::default();
        assert_eq!(
            route_field_key(
                &down("Enter", "Enter"),
                &mut latch,
                composer,
                true,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Native
        );
        assert_eq!(
            route_field_key(
                &down("Enter", "Enter"),
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            route_field_key(
                &down("Enter", "NumpadEnter"),
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            route_field_key(
                &down("Enter", ""),
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Native
        );
        assert_eq!(
            route_field_key(
                &down("Enter", ""),
                &mut latch,
                line,
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            route_field_key(
                &down("Enter", ""),
                &mut latch,
                TextKind::Secret {
                    masked: true,
                    kind: SecretKind::LoginPassword,
                },
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        // Shift-Enter keeps SHIFT in Composer (newline), collapses to plain Enter in Line.
        let shift_enter = KeyDown {
            shift: true,
            ..down("Enter", "Enter")
        };
        assert_eq!(
            route_field_key(
                &shift_enter,
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, SHIFT))
        );
        assert_eq!(
            route_field_key(
                &shift_enter,
                &mut latch,
                line,
                false,
                false,
                false,
                &mut fresh_hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );

        // Esc, Tab, Shift-Tab, Up, Down, PageUp, PageDown, F-keys, and app Ctrl/Alt chords
        // route to the engine.
        assert_eq!(
            route_field_key(
                &down("Escape", "Escape"),
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Esc, NONE))
        );
        assert_eq!(
            route_field_key(
                &down("Tab", "Tab"),
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Tab, NONE))
        );
        assert_eq!(
            route_field_key(
                &KeyDown {
                    shift: true,
                    ..down("Tab", "Tab")
                },
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::BackTab, SHIFT))
        );
        assert_eq!(
            route_field_key(
                &down("ArrowUp", "ArrowUp"),
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Up, NONE))
        );
        assert_eq!(
            route_field_key(
                &KeyDown {
                    ctrl: true,
                    ..down("p", "KeyP")
                },
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(
            route_field_key(
                &KeyDown {
                    alt: true,
                    ..down("ArrowLeft", "ArrowLeft")
                },
                &mut latch,
                composer,
                false,
                false,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Left, ALT))
        );

        // Key-bar latch: Android Unidentified / keyCode 229 leaves latch intact for beforeinput,
        // while a real keydown 'p' consumes the latch and goes to the engine.
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            route_field_key(
                &KeyDown {
                    key_code: 229,
                    ..down("Unidentified", "")
                },
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );
        assert_eq!(latch.ctrl, LatchState::Latched);
        assert_eq!(
            route_field_key(
                &down("p", "KeyP"),
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
    }

    #[test]
    fn coarse_pointer_gboard_enter_inserts_newline_until_hardware_keyboard_seen() {
        let mut latch = ModifierLatch::default();
        let mut hw = HardwareKeyboard::default();
        let composer = TextKind::Composer;
        let line = TextKind::Line(LineKind::Search);
        let secret = TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        };

        let gboard_letter = KeyDown {
            key_code: 229,
            ..down("Unidentified", "")
        };
        let gboard_enter = KeyDown {
            key_code: 13,
            ..down("Enter", "Enter")
        };

        // Soft-keyboard letters (Unidentified / 229) and non-printable keys do not mark
        // a hardware keyboard as seen, so Gboard's Enter (code="Enter", keyCode=13)
        // stays Native in Composer (inserting a new line instead of sending).
        assert_eq!(
            route_field_key(
                &gboard_letter,
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );
        assert_eq!(
            route_field_key(
                &down("Backspace", "Backspace"),
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );
        assert!(!hw.seen());
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );
        assert!(!hw.seen());

        // Single-line and secret fields still submit on Enter on a coarse pointer, and
        // typing a raw Android digit in a one-line field (e.g. Homeserver port `:443`)
        // never flips composer Enter to Send.
        let raw_digit = KeyDown {
            key_code: 52,
            ..down("4", "Digit4")
        };
        assert_eq!(
            route_field_key(&raw_digit, &mut latch, line, false, true, false, &mut hw),
            FieldKeyAction::Native
        );
        assert_eq!(
            route_field_key(&raw_digit, &mut latch, secret, false, true, false, &mut hw),
            FieldKeyAction::Native
        );
        assert!(!hw.seen(), "line/secret digits must not mark hardware seen");
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );
        assert_eq!(
            route_field_key(&gboard_enter, &mut latch, line, false, true, false, &mut hw),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                secret,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );

        // While a completion popup is open in the composer, plain Enter goes to the
        // engine to accept the completion even on a coarse pointer with soft keyboard open.
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                composer,
                false,
                true,
                true,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert!(!hw.seen());

        // Ctrl-modified or Alt-modified printable keys do NOT mark a hardware keyboard
        // (except AltGraph printable characters), and neither does a latched key-bar press.
        assert_eq!(
            route_field_key(
                &KeyDown {
                    ctrl: true,
                    ..down("p", "KeyP")
                },
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert!(!hw.seen());
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            route_field_key(
                &down("p", "KeyP"),
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        assert!(
            !hw.seen(),
            "latched key-bar press must not mark hardware seen"
        );

        // Item 3: when the soft keyboard is visibly open (`visualViewport` shrunk),
        // even a raw digit sent via Android `sendKeyChar` in the composer keeps
        // `hardware = seen && !soft_open == false`, so Enter STILL inserts a new line.
        hw.observe_viewport(390.0, 844.0, 1.0);
        hw.observe_viewport(390.0, 446.0, 1.0);
        assert_eq!(
            route_field_key(
                &raw_digit, &mut latch, composer, false, true, false, &mut hw
            ),
            FieldKeyAction::Native
        );
        assert!(!hw.is_active(), "soft keyboard open overrides seen");
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );

        // Once the soft keyboard closes (viewport returns to full height), a real
        // printable letter in the composer activates hardware Enter -> sends.
        hw.observe_viewport(390.0, 844.0, 1.0);
        let hw_letter = KeyDown {
            key_code: 65,
            ..down("a", "KeyA")
        };
        assert_eq!(
            route_field_key(
                &hw_letter, &mut latch, composer, false, true, false, &mut hw
            ),
            FieldKeyAction::Native
        );
        assert!(hw.is_active());
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );

        // Soft keyboard re-opening (visualViewport shrinks by >= 120 px after being
        // full height) resets the hardware-keyboard flag so Return inserts a newline again.
        hw.observe_viewport(390.0, 446.0, 1.0);
        assert!(!hw.seen(), "soft-keyboard shrink resets hardware keyboard");
        assert!(!hw.is_active());
        assert_eq!(
            route_field_key(
                &gboard_enter,
                &mut latch,
                composer,
                false,
                true,
                false,
                &mut hw
            ),
            FieldKeyAction::Native
        );

        // Pinch-zoom (scale != 1.0) and orientation change (width changes) do not
        // spuriously reset a freshly observed hardware keyboard.
        hw.observe_viewport(390.0, 844.0, 1.0);
        hw.observe_field_keydown(&hw_letter);
        assert!(hw.is_active());
        hw.observe_viewport(390.0, 300.0, 1.5);
        assert!(hw.is_active(), "pinch-zoom must not reset active");
        hw.observe_viewport(844.0, 390.0, 1.0);
        assert!(hw.is_active(), "orientation change must not reset active");
        // Staying shrunk at the new orientation does not re-trigger, only a new shrink.
        hw.observe_viewport(844.0, 220.0, 1.0);
        assert!(
            !hw.is_active(),
            "new soft-keyboard shrink in landscape resets hardware keyboard"
        );
    }

    #[test]
    fn beforeinput_joins_latch_and_mobile_soft_enter() {
        let mut latch = ModifierLatch::default();
        let composer = TextKind::Composer;
        let line = TextKind::Line(LineKind::Search);
        let secret = TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        };

        // Normal text insertion passes through.
        assert_eq!(
            beforeinput_action("insertText", Some("h"), &mut latch, composer, false, false),
            BeforeInputAction::Allow
        );

        // Armed Ctrl latch intercepts soft-keyboard "P" (including auto-capitalized),
        // returns Ctrl-P, and clears the one-shot latch.
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            beforeinput_action("insertText", Some("P"), &mut latch, composer, false, false),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);

        // Also works for Android Gboard `insertCompositionText` with latched Alt.
        latch.press_bar(BarKey::Alt);
        assert_eq!(
            beforeinput_action(
                "insertCompositionText",
                Some("e"),
                &mut latch,
                composer,
                true,
                false
            ),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Char('e'), ALT))
        );
        assert_eq!(latch.alt, LatchState::Off);

        // In the Composer without completion open, soft-keyboard Enter (`insertLineBreak` /
        // `insertParagraph` / `"\n"`) stays native so users can type multi-line messages;
        // when a completion popup IS open, it routes Enter to accept the completion.
        assert_eq!(
            beforeinput_action("insertLineBreak", None, &mut latch, composer, false, false),
            BeforeInputAction::Allow
        );
        assert_eq!(
            beforeinput_action("insertParagraph", None, &mut latch, composer, false, false),
            BeforeInputAction::Allow
        );
        assert_eq!(
            beforeinput_action("insertText", Some("\n"), &mut latch, composer, false, false),
            BeforeInputAction::Allow
        );
        assert_eq!(
            beforeinput_action("insertLineBreak", None, &mut latch, composer, false, true),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            beforeinput_action("insertParagraph", None, &mut latch, composer, false, true),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            beforeinput_action("insertText", Some("\n"), &mut latch, composer, false, true),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
        );

        // In Line and Secret fields (login, filter, palette, search), soft-keyboard Enter
        // still submits when not composing, and stays native while composing.
        assert_eq!(
            beforeinput_action("insertLineBreak", None, &mut latch, line, false, false),
            BeforeInputAction::Submit
        );
        assert_eq!(
            beforeinput_action("insertParagraph", None, &mut latch, line, false, false),
            BeforeInputAction::Submit
        );
        assert_eq!(
            beforeinput_action("insertText", Some("\n"), &mut latch, secret, false, false),
            BeforeInputAction::Submit
        );
        assert_eq!(
            beforeinput_action("insertLineBreak", None, &mut latch, line, true, false),
            BeforeInputAction::Allow
        );
        // Multiline paste is never intercepted as Submit.
        assert_eq!(
            beforeinput_action(
                "insertFromPaste",
                Some("a\nb"),
                &mut latch,
                line,
                false,
                false
            ),
            BeforeInputAction::Allow
        );
    }

    #[test]
    fn overlay_field_scale_keeps_minimum_16px_and_exact_scale() {
        for (px, exp_font, exp_scale, exp_inv) in [
            (10u8, 16u8, 10.0 / 16.0, 16.0 / 10.0),
            (15, 16, 0.9375, 16.0 / 15.0),
            (16, 16, 1.0, 1.0),
            (23, 23, 1.0, 1.0),
            (24, 24, 1.0, 1.0),
        ] {
            let (font, scale, inv) = overlay_field_scale(px);
            assert_eq!(font, exp_font, "px={px}");
            assert!((scale - exp_scale).abs() < 1e-12, "px={px} scale={scale}");
            assert!((inv - exp_inv).abs() < 1e-12, "px={px} inv={inv}");
            assert!((scale * inv - 1.0).abs() < 1e-12, "px={px}");
        }
        assert_eq!(overlay_field_scale(6), overlay_field_scale(10));
    }

    #[test]
    fn gesture_focus_opens_keyboard_on_text_taps_and_auto_focus_popups_and_blurs_passive_rows() {
        let target = |kind, label, focused, auto_focus| FieldTarget {
            kind,
            label,
            focused,
            auto_focus,
        };
        let composer_on = target(TextKind::Composer, "Message", true, false);
        let composer_off = target(TextKind::Composer, "Message", false, false);
        let filter = target(
            TextKind::Line(LineKind::Search),
            "Filter rooms",
            true,
            false,
        );
        let palette = target(
            TextKind::Line(LineKind::Search),
            "Find a command",
            true,
            true,
        );
        let info_filter = target(TextKind::Line(LineKind::Search), "Filter", true, false);
        let info_edit = target(TextKind::Line(LineKind::Prose), "Room name", true, true);
        let room_addr = target(TextKind::Line(LineKind::Identifier), "Address", true, false);
        let room_encrypt = target(
            TextKind::Line(LineKind::Identifier),
            "Type ENCRYPT",
            true,
            false,
        );
        let login_user = target(TextKind::Line(LineKind::Username), "Username", true, false);
        let login_pass = target(
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            "Password",
            true,
            false,
        );

        let tap_text = GestureFocus::GridTap {
            tapped_text_hit: true,
        };
        let tap_other = GestureFocus::GridTap {
            tapped_text_hit: false,
        };

        // Background work never opens a closed keyboard and never blurs on its own.
        assert!(!should_focus_after_gesture(
            None,
            Some(login_user),
            GestureFocus::None,
            false
        ));
        assert!(!should_blur_after_gesture(
            Some(info_filter),
            Some(info_filter),
            GestureFocus::None,
            true
        ));
        // Background swap while a control already holds DOM focus transfers focus to
        // keep the keyboard open; staying on the same control keeps it; closed stays closed.
        assert_eq!(
            field_focus_plan(
                Some(info_filter),
                Some(composer_on),
                GestureFocus::None,
                true
            ),
            FieldFocusPlan::Focus
        );
        assert_eq!(
            field_focus_plan(
                Some(info_filter),
                Some(info_filter),
                GestureFocus::None,
                true
            ),
            FieldFocusPlan::Keep
        );
        assert_eq!(
            field_focus_plan(
                Some(info_filter),
                Some(composer_on),
                GestureFocus::None,
                false
            ),
            FieldFocusPlan::StayClosed
        );

        // Tapping an already-focused text hit (Login field, RoomFilter, Members filter,
        // or Composer after closing keyboard) always focuses and never blurs.
        for ft in [login_user, composer_on, filter, info_filter] {
            assert!(should_focus_after_gesture(
                Some(ft),
                Some(ft),
                tap_text,
                false
            ));
            assert!(!should_blur_after_gesture(
                Some(ft),
                Some(ft),
                tap_text,
                true
            ));
        }

        // Tapping a room in the sidebar, returning to "Filter rooms", or closing Help/viewer
        // does NOT pop up the keyboard.
        assert!(!should_focus_after_gesture(
            Some(filter),
            Some(composer_on),
            tap_other,
            false
        ));
        assert!(!should_focus_after_gesture(
            Some(composer_on),
            Some(filter),
            tap_other,
            false
        ));
        assert!(!should_focus_after_gesture(
            None,
            Some(composer_on),
            tap_other,
            false
        ));

        // Opening RoomInfo (from closed keyboard or Palette) must NOT auto-focus; opening
        // RoomInfo from Palette via Enter/key or tap BLURS the Palette keyboard!
        assert!(!should_focus_after_gesture(
            Some(composer_off),
            Some(info_filter),
            GestureFocus::KeyOrBar,
            false
        ));
        assert!(!should_focus_after_gesture(
            Some(composer_off),
            Some(info_filter),
            tap_other,
            false
        ));
        assert!(should_blur_after_gesture(
            Some(palette),
            Some(info_filter),
            GestureFocus::KeyOrBar,
            true
        ));
        assert!(should_blur_after_gesture(
            Some(palette),
            Some(info_filter),
            tap_other,
            true
        ));

        // Tapping "▸ Room settings" (both with closed keyboard AND stale was_dom_focused=true),
        // or opening Room settings subviews (Addresses / EncryptConfirm), never focuses and
        // blurs any stale DOM focus.
        for after in [info_filter, room_addr, room_encrypt] {
            assert!(!should_focus_after_gesture(
                Some(info_filter),
                Some(after),
                tap_other,
                false
            ));
            assert!(should_blur_after_gesture(
                Some(info_filter),
                Some(after),
                tap_other,
                true
            ));
        }

        // Inline edit row (e.g. InfoEdit) auto-focuses without needing a second tap.
        assert!(should_focus_after_gesture(
            Some(info_filter),
            Some(info_edit),
            tap_other,
            false
        ));
        assert!(!should_blur_after_gesture(
            Some(info_filter),
            Some(info_edit),
            tap_other,
            true
        ));

        // Send / soft-keyboard Submit (`Preserve`): Login Username -> Password keeps focus
        // open across textarea -> input[password], and stays closed when keyboard was closed.
        assert!(!should_focus_after_gesture(
            Some(composer_on),
            Some(composer_on),
            GestureFocus::Preserve,
            false
        ));
        assert!(!should_focus_after_gesture(
            Some(login_user),
            Some(login_pass),
            GestureFocus::Preserve,
            false
        ));
        assert!(!should_focus_after_gesture(
            Some(composer_on),
            Some(composer_on),
            GestureFocus::Preserve,
            true
        ));
        assert!(should_focus_after_gesture(
            Some(login_user),
            Some(login_pass),
            GestureFocus::Preserve,
            true
        ));
        assert!(!should_blur_after_gesture(
            Some(login_user),
            Some(login_pass),
            GestureFocus::Preserve,
            true
        ));

        // Advancing Username -> Password via key/bar while focused refocuses without blurring.
        assert!(should_focus_after_gesture(
            Some(login_user),
            Some(login_pass),
            GestureFocus::KeyOrBar,
            true
        ));
        assert!(!should_blur_after_gesture(
            Some(login_user),
            Some(login_pass),
            GestureFocus::KeyOrBar,
            true
        ));

        // Opening Palette (☰) opens the keyboard (`auto_focus: true`).
        assert!(should_focus_after_gesture(
            Some(composer_on),
            Some(palette),
            GestureFocus::KeyOrBar,
            false
        ));
        // Tapping "Line break" in Palette returns to Composer across #field-line -> #field-text:
        // must not blur and must synchronously focus #field-text to keep the keyboard open.
        assert!(!should_blur_after_gesture(
            Some(palette),
            Some(composer_on),
            tap_other,
            true
        ));
        assert!(should_focus_after_gesture(
            Some(palette),
            Some(composer_on),
            tap_other,
            true
        ));
        assert_eq!(
            field_focus_plan(Some(palette), Some(composer_on), tap_other, true),
            FieldFocusPlan::Focus
        );

        // Returning to "Filter rooms" from Palette via Enter/key blurs Palette keyboard.
        assert!(should_blur_after_gesture(
            Some(palette),
            Some(filter),
            GestureFocus::KeyOrBar,
            true
        ));

        // Moving to Timeline (`focused: false`) or a popup without text (`None`) never focuses.
        assert!(!should_focus_after_gesture(
            Some(composer_on),
            Some(composer_off),
            tap_other,
            true
        ));
        assert!(!should_focus_after_gesture(
            Some(login_pass),
            None,
            tap_text,
            true
        ));
    }

    #[test]
    fn active_room_filter_keeps_focus_while_passive_still_blurs() {
        let target = |kind, label, focused, auto_focus| FieldTarget {
            kind,
            label,
            focused,
            auto_focus,
        };
        let composer = target(TextKind::Composer, "Message", true, false);
        let palette = target(
            TextKind::Line(LineKind::Search),
            "Find a command",
            true,
            true,
        );
        let search = target(TextKind::Line(LineKind::Search), "Find in room", true, true);
        let filter_active = target(TextKind::Line(LineKind::Search), "Filter rooms", true, true);
        let filter_passive = target(
            TextKind::Line(LineKind::Search),
            "Filter rooms",
            true,
            false,
        );
        let info_filter = target(TextKind::Line(LineKind::Search), "Filter", true, false);
        let tap_other = GestureFocus::GridTap {
            tapped_text_hit: false,
        };

        // Palette -> active RoomFilter under Preserve (Gboard Go), KeyOrBar (↵ / Esc),
        // and GridTap (tapping the palette row) keeps #field-line focused without blurring.
        for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar, tap_other] {
            assert!(!should_blur_after_gesture(
                Some(palette),
                Some(filter_active),
                gesture,
                true
            ));
            assert_eq!(
                field_focus_plan(Some(palette), Some(filter_active), gesture, true),
                FieldFocusPlan::Keep,
                "gesture={gesture:?}"
            );
        }

        // Search -> active RoomFilter under KeyOrBar (Esc) keeps #field-line focused.
        assert!(!should_blur_after_gesture(
            Some(search),
            Some(filter_active),
            GestureFocus::KeyOrBar,
            true
        ));
        assert_eq!(
            field_focus_plan(
                Some(search),
                Some(filter_active),
                GestureFocus::KeyOrBar,
                true
            ),
            FieldFocusPlan::Keep
        );

        // Composer or passive RoomFilter -> active RoomFilter under KeyOrBar (Ctrl-K)
        // focuses #field-line even when DOM focus started closed.
        for before in [composer, filter_passive] {
            assert_eq!(
                field_focus_plan(
                    Some(before),
                    Some(filter_active),
                    GestureFocus::KeyOrBar,
                    false
                ),
                FieldFocusPlan::Focus,
                "before={before:?}"
            );
        }

        // Passive RoomFilter ("Close chat" / after blur) and Room info "Filter" from
        // Palette STILL blur.
        for passive in [filter_passive, info_filter] {
            for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar, tap_other] {
                assert!(
                    should_blur_after_gesture(Some(palette), Some(passive), gesture, true),
                    "passive={passive:?}, gesture={gesture:?}"
                );
                assert_eq!(
                    field_focus_plan(Some(palette), Some(passive), gesture, true),
                    FieldFocusPlan::Release,
                    "passive={passive:?}, gesture={gesture:?}"
                );
            }
        }
    }

    // --- Phase 3, D5: "Enter on phones" ------------------------------------------------

    #[test]
    fn the_composers_return_key_says_send_only_with_the_setting() {
        let off = attrs_for_phone(TextKind::Composer, EnterHint::Send, false);
        let on = attrs_for_phone(TextKind::Composer, EnterHint::Send, true);
        assert_eq!(off.enter_key_hint, "enter");
        assert_eq!(on.enter_key_hint, "send");
        assert_eq!(attrs_for(TextKind::Composer, EnterHint::Send), off);
        // One-line and secret fields keep the engine's hint, whatever the setting.
        for kind in [
            TextKind::Line(LineKind::Search),
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
        ] {
            assert_eq!(
                attrs_for_phone(kind, EnterHint::Search, true),
                attrs_for_phone(kind, EnterHint::Search, false)
            );
        }
    }

    fn route(
        ev: &KeyDown<'_>,
        kind: TextKind,
        latch: &mut ModifierLatch,
        coarse: bool,
        completion: bool,
        hw: &mut HardwareKeyboard,
        sends: bool,
    ) -> FieldKeyAction {
        route_field_key_for(ev, latch, kind, false, coarse, completion, hw, sends)
    }

    #[test]
    fn phone_enter_on_phones_matrix_for_keydown() {
        let enter = KeyDown {
            key_code: 13,
            ..down("Enter", "Enter")
        };
        let shift_enter = KeyDown {
            shift: true,
            ..enter
        };
        let composer = TextKind::Composer;
        let mut latch = ModifierLatch::default();
        let mut hw = HardwareKeyboard::default();
        let submit = FieldKeyAction::Submit;
        let native = FieldKeyAction::Native;
        // The default: Return is a line break on a phone's keyboard.
        assert_eq!(
            route(&enter, composer, &mut latch, true, false, &mut hw, false),
            native
        );
        // The setting: Return sends, with no line break inserted (even in an empty box:
        // the engine's Submit does nothing then).
        assert_eq!(
            route(&enter, composer, &mut latch, true, false, &mut hw, true),
            submit
        );
        // Shift-Return stays a line break in both.
        assert_eq!(
            route(
                &shift_enter,
                composer,
                &mut latch,
                true,
                false,
                &mut hw,
                true
            ),
            native
        );
        // An open completion takes Return for itself.
        assert_eq!(
            route(&enter, composer, &mut latch, true, true, &mut hw, true),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        // Alt-Return (a hardware chord, or the key bar's Alt) goes to the engine: the line
        // break action.
        let alt_enter = KeyDown { alt: true, ..enter };
        assert_eq!(
            route(&alt_enter, composer, &mut latch, true, false, &mut hw, true),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, ALT))
        );
        // A fine pointer (desktop): physical Return sends as before, the setting or not.
        for sends in [false, true] {
            assert_eq!(
                route(&enter, composer, &mut latch, false, false, &mut hw, sends),
                FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
            );
        }
        // One-line and secret fields: Return goes to the engine, the setting or not.
        for kind in [
            TextKind::Line(LineKind::Search),
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
        ] {
            for sends in [false, true] {
                assert_eq!(
                    route(&enter, kind, &mut latch, true, false, &mut hw, sends),
                    FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
                );
            }
        }
        // An active hardware keyboard (a letter seen with no soft keyboard open): Return
        // is the desktop's, unchanged by the setting.
        let letter = KeyDown {
            key_code: 65,
            ..down("a", "KeyA")
        };
        let mut seen = HardwareKeyboard::default();
        let _ = route(&letter, composer, &mut latch, true, false, &mut seen, true);
        assert!(seen.is_active());
        assert_eq!(
            route(&enter, composer, &mut latch, true, false, &mut seen, true),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        // Composing: left to the input method.
        assert_eq!(
            route_field_key_for(
                &enter, &mut latch, composer, true, true, false, &mut hw, true
            ),
            native
        );
        // A latched Alt: the chord goes to the engine as Alt-Return.
        latch.alt = LatchState::Latched;
        assert_eq!(
            route(&enter, composer, &mut latch, true, false, &mut hw, true),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, ALT))
        );
        assert_eq!(latch.alt, LatchState::Off, "one-shot latch consumed");
    }

    fn before(
        input_type: &str,
        data: Option<&str>,
        latch: &mut ModifierLatch,
        kind: TextKind,
        composing: bool,
        completion: bool,
        phone: PhoneKeyboard,
    ) -> BeforeInputAction {
        beforeinput_action_for(input_type, data, latch, kind, composing, completion, phone)
    }

    #[test]
    fn phone_enter_on_phones_matrix_for_beforeinput() {
        let composer = TextKind::Composer;
        let sends = PhoneKeyboard {
            coarse_pointer: true,
            hardware_active: false,
            enter_sends: true,
        };
        let breaks = PhoneKeyboard {
            enter_sends: false,
            ..sends
        };
        let breaks_in = [
            ("insertLineBreak", None),
            ("insertParagraph", None),
            ("insertText", Some("\n")),
        ];
        for (kind, data) in breaks_in {
            let mut latch = ModifierLatch::default();
            // The default: the line break is inserted. With the setting: it sends.
            assert_eq!(
                before(kind, data, &mut latch, composer, false, false, breaks),
                BeforeInputAction::Allow
            );
            assert_eq!(
                before(kind, data, &mut latch, composer, false, false, sends),
                BeforeInputAction::Submit
            );
            // An open completion takes it first, before the setting.
            assert_eq!(
                before(kind, data, &mut latch, composer, false, true, sends),
                BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
            );
            // Composing: untouched.
            assert_eq!(
                before(kind, data, &mut latch, composer, true, false, sends),
                BeforeInputAction::Allow
            );
            // A hardware keyboard or a fine pointer: the setting does not apply.
            for phone in [
                PhoneKeyboard {
                    hardware_active: true,
                    ..sends
                },
                PhoneKeyboard {
                    coarse_pointer: false,
                    ..sends
                },
            ] {
                assert_eq!(
                    before(kind, data, &mut latch, composer, false, false, phone),
                    BeforeInputAction::Allow
                );
            }
            // A latched Alt goes with the line break: Alt-Return, whatever the setting,
            // and the one-shot latch is spent.
            for phone in [breaks, sends] {
                let mut latch = ModifierLatch {
                    alt: LatchState::Latched,
                    ..ModifierLatch::default()
                };
                assert_eq!(
                    before(kind, data, &mut latch, composer, false, false, phone),
                    BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, ALT))
                );
                assert_eq!(latch.alt, LatchState::Off);
            }
            // One-line and secret fields still submit.
            for line in [
                TextKind::Line(LineKind::Search),
                TextKind::Secret {
                    masked: true,
                    kind: SecretKind::LoginPassword,
                },
            ] {
                let mut latch = ModifierLatch::default();
                for phone in [breaks, sends] {
                    assert_eq!(
                        before(kind, data, &mut latch, line, false, false, phone),
                        BeforeInputAction::Submit
                    );
                }
            }
        }
        // Typed letters with a latched Ctrl still become chords, the setting aside.
        let mut latch = ModifierLatch {
            ctrl: LatchState::Latched,
            ..ModifierLatch::default()
        };
        assert_eq!(
            before(
                "insertText",
                Some("P"),
                &mut latch,
                composer,
                false,
                false,
                sends
            ),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        // Everything else is allowed.
        let mut latch = ModifierLatch::default();
        assert_eq!(
            before(
                "insertFromPaste",
                Some("x"),
                &mut latch,
                composer,
                false,
                false,
                sends
            ),
            BeforeInputAction::Allow
        );
    }

    #[test]
    fn composition_guard_ignores_enter_within_50ms_of_compositionend() {
        let mut guard = CompositionGuard::default();
        assert!(!guard.ignores_enter(100.0));

        guard.on_composition_end(1000.0);
        // 0 ms and 10 ms after compositionend are ignored; 50 ms and 60 ms are not.
        assert!(guard.ignores_enter(1000.0));
        assert!(guard.ignores_enter(1010.0));
        assert!(guard.ignores_enter(1049.9));
        assert!(!guard.ignores_enter(1050.0));
        assert!(!guard.ignores_enter(1060.0));
        // Backwards clocks and NaN never match.
        assert!(!guard.ignores_enter(999.0));
        assert!(!guard.ignores_enter(f64::NAN));

        // route_field_key_guarded returns FieldKeyAction::Ignore at +10ms (without
        // touching the latch or submitting) and routes Enter normally at +60ms.
        let mut latch = ModifierLatch {
            ctrl: LatchState::Latched,
            ..ModifierLatch::default()
        };
        let mut hw = HardwareKeyboard::default();
        let enter = down("Enter", "Enter");
        assert_eq!(
            route_field_key_guarded(
                &enter,
                &mut latch,
                TextKind::Composer,
                false,
                false,
                false,
                &mut hw,
                false,
                guard,
                1010.0,
            ),
            FieldKeyAction::Ignore
        );
        assert_eq!(latch.ctrl, LatchState::Latched);
        latch.clear_latched();
        assert_eq!(
            route_field_key_guarded(
                &enter,
                &mut latch,
                TextKind::Composer,
                false,
                false,
                false,
                &mut hw,
                false,
                guard,
                1060.0,
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );

        // New compositionstart or clear resets the guard.
        guard.on_composition_start();
        assert!(!guard.ignores_enter(1010.0));
        guard.on_composition_end(2000.0);
        assert!(guard.ignores_enter(2010.0));
        guard.clear();
        assert!(!guard.ignores_enter(2010.0));
    }

    #[test]
    fn the_enter_right_after_an_accent_or_after_another_key_is_the_users() {
        let enter = KeyDown {
            key_code: 13,
            ..down("Enter", "Enter")
        };
        let ime = |key| KeyDown {
            composing: true,
            key_code: 229,
            ..down(key, "")
        };
        let dead = down("Dead", "Equal");
        let guard = |before: &[KeyDown<'_>], after: &[KeyDown<'_>]| {
            let mut guard = CompositionGuard::new(true);
            for key in before {
                guard.on_key(key);
            }
            guard.on_composition_start();
            guard.on_key(&ime("e"));
            guard.on_composition_end(1000.0);
            for key in after {
                assert!(!guard.ignores(key, 1005.0), "{}", key.key);
                guard.on_key(key);
            }
            guard.ignores(&enter, 1010.0)
        };
        // An input method's candidate: its Enter comes as a key of its own.
        assert!(guard(&[ime("n")], &[]));
        assert!(guard(&[ime("n")], &[down("Shift", "ShiftLeft")]));
        // Safari's usual order: it comes as the input method's, and the next Enter sends.
        assert!(!guard(
            &[ime("n")],
            &[KeyDown {
                key_code: 229,
                ..enter
            }]
        ));
        assert!(!guard(&[ime("n")], &[down("a", "KeyA")]));
        // "é" from a dead key: whoever is quick sends it.
        assert!(!guard(&[dead], &[]));
        assert!(!guard(&[dead, down("Shift", "ShiftLeft")], &[]));
        // A dead key that was given up says nothing about the next word.
        assert!(guard(&[dead, down("a", "KeyA"), ime("n")], &[]));

        // The composition of a dead key that begins before the key is sent.
        let mut early = CompositionGuard::new(true);
        early.on_composition_start();
        early.on_key(&KeyDown {
            composing: true,
            ..dead
        });
        early.on_composition_end(1000.0);
        assert!(!early.ignores(&enter, 1010.0));
        // And not for the one after it.
        early.on_composition_start();
        early.on_composition_end(2000.0);
        assert!(early.ignores(&enter, 2010.0));
    }

    #[test]
    fn hybrid_pointer_modality_drives_auto_field_presentation() {
        // Auto follows last_pointer_is_touch over coarse_media:
        // - iPad + mouse: coarse_media=true, last_pointer_is_touch=Some(false) -> Hidden
        // - touch laptop: coarse_media=false, last_pointer_is_touch=Some(true) -> Overlay
        assert_eq!(
            FieldMode::Auto.presentation_for(true, None),
            FieldPresentation::Overlay
        );
        assert_eq!(
            FieldMode::Auto.presentation_for(true, Some(false)),
            FieldPresentation::Hidden
        );
        assert_eq!(
            FieldMode::Auto.presentation_for(false, None),
            FieldPresentation::Desktop
        );
        assert_eq!(
            FieldMode::Auto.presentation_for(false, Some(false)),
            FieldPresentation::Desktop
        );
        assert_eq!(
            FieldMode::Auto.presentation_for(false, Some(true)),
            FieldPresentation::Overlay
        );
        // Always and Never override both media and last pointer type.
        for (coarse, touch) in [
            (false, None),
            (false, Some(true)),
            (true, None),
            (true, Some(false)),
        ] {
            assert_eq!(
                FieldMode::Always.presentation_for(coarse, touch),
                FieldPresentation::Bar
            );
            assert_eq!(
                FieldMode::Never.presentation_for(coarse, touch),
                FieldPresentation::Hidden
            );
        }

        // PointerModality state transitions: unknown/pen ignored, media change resets override.
        let mut modality = PointerModality::new(false);
        assert!(!modality.effective_touch());
        assert!(!modality.observe_pointer_type("pen"));
        assert!(!modality.effective_touch());
        assert!(modality.observe_pointer_type("touch"));
        assert!(modality.effective_touch());
        assert!(!modality.observe_pointer_type("touch"));
        assert_eq!(
            FieldMode::Auto.presentation_for_modality(modality, false),
            FieldPresentation::Overlay
        );
        assert!(modality.observe_pointer_type("mouse"));
        assert!(!modality.effective_touch());
        for keybar_suppressed in [false, true] {
            assert_eq!(
                FieldMode::Auto.presentation_for_modality(modality, keybar_suppressed),
                FieldPresentation::Desktop
            );
        }
        modality.on_coarse_media_change(true);
        assert!(modality.effective_touch());
        assert_eq!(modality.last_pointer_is_touch, None);
        // mr.keybar=never fallback still yields Bar when effective_touch is true.
        assert_eq!(
            FieldMode::Auto.presentation_for_modality(modality, true),
            FieldPresentation::Bar
        );
    }

    #[test]
    fn pending_composition_read_handles_arm_take_and_cancel() {
        let mut pending = PendingCompositionRead::default();
        assert!(!pending.take_if_armed(0));
        assert!(!pending.take_if_armed(1));

        let g1 = pending.arm();
        // Matching generation consumes once; second take fails.
        assert!(!pending.take_if_armed(g1 + 1));
        assert!(pending.take_if_armed(g1));
        assert!(!pending.take_if_armed(g1));

        // Cancel (e.g. Send, Esc, room change) prevents a late tick from consuming.
        let g2 = pending.arm();
        pending.cancel();
        assert!(!pending.take_if_armed(g2));

        // Re-arming yields a fresh generation distinct from prior ones.
        let g3 = pending.arm();
        assert_ne!(g3, g2);
        assert!(!pending.take_if_armed(g2));
        assert!(pending.take_if_armed(g3));
    }

    #[test]
    fn desktop_safari_ua_detection_excludes_ios_and_non_safari() {
        assert!(is_desktop_safari_ua(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Safari/605.1.15",
            0,
        ));
        // iPadOS desktop-mode Safari reports Macintosh + maxTouchPoints > 1.
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Safari/605.1.15",
            5,
        ));
        // iPhone / iPad / iPod Safari.
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
            5,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
            5,
        ));
        // Android Chrome, desktop Chrome, Chromium, Firefox, Edge, Opera, iOS CriOS/FxiOS/EdgiOS.
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36",
            5,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
            0,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chromium/126.0.0.0 Safari/537.36",
            0,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:128.0) Gecko/20100101 Firefox/128.0",
            0,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0",
            0,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/126.0.0.0 Mobile/15E148 Safari/604.1",
            5,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/128.0 Mobile/15E148 Safari/605.1.15",
            5,
        ));
        assert!(!is_desktop_safari_ua(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 OPR/112.0.0.0",
            0,
        ));
    }

    #[test]
    fn disabled_composition_guard_never_ignores_immediate_post_compositionend_enter() {
        let mut guard = CompositionGuard::new(false);
        guard.on_composition_start();
        guard.on_composition_end(1000.0);
        assert!(!guard.ignores_enter(1000.0));
        assert!(!guard.ignores_enter(1005.0));

        // Chrome / Android Gboard order: immediate keydown("Enter", isComposing=false) within 5 ms
        // routes normally instead of being dropped.
        let mut latch = ModifierLatch::default();
        let mut hw = HardwareKeyboard::default();
        let enter = KeyDown {
            key_code: 13,
            ..down("Enter", "Enter")
        };
        assert_eq!(
            route_field_key_guarded(
                &enter,
                &mut latch,
                TextKind::Composer,
                false,
                false,
                false,
                &mut hw,
                false,
                guard,
                1005.0,
            ),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
        assert_eq!(
            route_field_key_guarded(
                &enter,
                &mut latch,
                TextKind::Composer,
                false,
                true,
                false,
                &mut hw,
                true,
                guard,
                1005.0,
            ),
            FieldKeyAction::Submit
        );
    }

    /// The key bar's `↵` alone in the message box: a composition is given up first, as
    /// for Enter, and the keyboard stays as it was whether `↵` broke the line or sent
    /// (open stays open, closed stays closed).
    #[test]
    fn the_bar_enter_cancels_a_composition_and_leaves_the_keyboard_as_it_is() {
        for event in [
            InputEvent::Shell(ShellCommand::Enter),
            InputEvent::Shell(ShellCommand::Submit),
            InputEvent::Shell(ShellCommand::SendComposer),
            InputEvent::Key(KeyEvent::new(KeyCode::Enter, NONE)),
            InputEvent::Key(KeyEvent::new(KeyCode::Enter, ALT)),
            InputEvent::Key(KeyEvent::new(KeyCode::Esc, NONE)),
            InputEvent::Paste("x".to_owned()),
            InputEvent::FocusLost,
        ] {
            assert!(cancels_composition(&event), "{event:?}");
        }
        for event in [
            InputEvent::Shell(ShellCommand::Palette),
            InputEvent::Shell(ShellCommand::Paste),
            InputEvent::Shell(ShellCommand::FocusText),
            InputEvent::Key(KeyEvent::new(KeyCode::Left, NONE)),
            InputEvent::Key(KeyEvent::new(KeyCode::Char('a'), NONE)),
            InputEvent::Edit {
                text: "a".to_owned(),
                cursor: 1,
            },
            InputEvent::FocusGained,
        ] {
            assert!(!cancels_composition(&event), "{event:?}");
        }

        // The bar's keys are `KeyOrBar` gestures; the composer stays the target.
        let composer = FieldTarget {
            kind: TextKind::Composer,
            label: "Message",
            focused: true,
            auto_focus: false,
        };
        let bar = GestureFocus::KeyOrBar;
        // Open: it stays focused (nothing to focus again) and is never blurred.
        assert!(!should_focus_after_gesture(
            Some(composer),
            Some(composer),
            bar,
            true
        ));
        assert!(!should_blur_after_gesture(
            Some(composer),
            Some(composer),
            bar,
            true
        ));
        // Closed: it is not opened.
        assert!(!should_focus_after_gesture(
            Some(composer),
            Some(composer),
            bar,
            false
        ));
    }

    #[test]
    fn paste_text_preserve_keeps_secret_focus_and_does_not_pop_unfocused_keyboard() {
        let password = FieldTarget {
            kind: TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            label: "Password",
            focused: true,
            auto_focus: false,
        };
        let recovery = FieldTarget {
            kind: TextKind::Secret {
                masked: false,
                kind: SecretKind::OneOffSecret,
            },
            label: "Recovery key",
            focused: true,
            auto_focus: false,
        };
        for target in [password, recovery] {
            assert!(!should_blur_after_gesture(
                Some(target),
                Some(target),
                GestureFocus::Preserve,
                true,
            ));
            assert!(!should_focus_after_gesture(
                Some(target),
                Some(target),
                GestureFocus::Preserve,
                false,
            ));
        }
    }

    const COMPOSER: FieldTarget = FieldTarget {
        kind: TextKind::Composer,
        label: "Message",
        focused: true,
        auto_focus: false,
    };
    const ROOM_FILTER: FieldTarget = FieldTarget {
        kind: TextKind::Line(LineKind::Search),
        label: "Filter rooms",
        focused: true,
        auto_focus: false,
    };
    const TAP_TEXT: GestureFocus = GestureFocus::GridTap {
        tapped_text_hit: true,
    };
    const TAP_OTHER: GestureFocus = GestureFocus::GridTap {
        tapped_text_hit: false,
    };

    #[test]
    fn a_field_without_the_focus_gets_the_new_value_but_never_a_caret() {
        // The keyboard is closed and stays closed: a tap on a room (the composer gets
        // the other room's draft), a tap on "‹ Rooms" (the room filter), a key on the grid,
        // the Send block, a tick or a Matrix event. Until 1.6.1 the value sync set the
        // caret all the same, and on iOS that focused the control inside the tap and woke
        // the keyboard's accessory bar with no keyboard under it.
        for (before, after) in [(COMPOSER, COMPOSER), (COMPOSER, ROOM_FILTER)] {
            for gesture in [
                GestureFocus::None,
                TAP_OTHER,
                GestureFocus::KeyOrBar,
                GestureFocus::Preserve,
            ] {
                let plan = field_focus_plan(Some(before), Some(after), gesture, false);
                assert_eq!(plan, FieldFocusPlan::StayClosed, "{gesture:?}");
                assert!(!plan.may_set_caret(false), "{gesture:?}");
                assert!(!plan.ends_focused(), "{gesture:?}");
                // A new value: the caret is left alone.
                assert_eq!(
                    caret_for_value_sync(
                        plan.may_set_caret(false),
                        "draft in #rust",
                        (None, None),
                        "",
                        0
                    ),
                    None,
                    "{gesture:?}"
                );
                // The same text with the caret elsewhere: also left alone.
                assert_eq!(
                    caret_for_value_sync(
                        plan.may_set_caret(false),
                        "hello",
                        (Some(5), Some(5)),
                        "hello",
                        0
                    ),
                    None,
                    "{gesture:?}"
                );
            }
        }
        // With the focus, the same new value would have its caret set.
        assert_eq!(
            caret_for_value_sync(true, "draft in #rust", (None, None), "", 0),
            Some(0)
        );
    }

    #[test]
    fn a_field_about_to_be_blurred_gets_no_caret_first() {
        let palette = FieldTarget {
            kind: TextKind::Line(LineKind::Search),
            label: "Find a command",
            focused: true,
            auto_focus: true,
        };
        let info_filter = FieldTarget {
            kind: TextKind::Line(LineKind::Search),
            label: "Filter",
            focused: true,
            auto_focus: false,
        };
        let composer_off = FieldTarget {
            focused: false,
            ..COMPOSER
        };
        for (before, after, gesture) in [
            // Room info from the palette: the palette's keyboard is closed.
            (Some(palette), Some(info_filter), GestureFocus::KeyOrBar),
            (Some(palette), Some(info_filter), TAP_OTHER),
            // A tap on the timeline: the composer is not focused any more.
            (Some(COMPOSER), Some(composer_off), TAP_OTHER),
            (Some(COMPOSER), Some(composer_off), GestureFocus::None),
        ] {
            let plan = field_focus_plan(before, after, gesture, true);
            assert_eq!(plan, FieldFocusPlan::Release, "{gesture:?}");
            assert!(!plan.may_set_caret(true), "{gesture:?}");
            assert!(!plan.ends_focused(), "{gesture:?}");
            assert_eq!(
                caret_for_value_sync(plan.may_set_caret(true), "room", (None, None), "", 0),
                None,
                "{gesture:?}"
            );
        }
        // No target at all: released too.
        assert_eq!(
            field_focus_plan(Some(COMPOSER), None, TAP_OTHER, true),
            FieldFocusPlan::Release
        );
    }

    /// What the keyboard still sends was typed for the secret, not for the field that is there
    /// now.
    #[test]
    fn the_focus_does_not_go_on_by_itself_from_a_secret_to_another_field() {
        let secret = |kind, label| FieldTarget {
            kind,
            label,
            focused: true,
            auto_focus: true,
        };
        let name = FieldTarget {
            kind: TextKind::Line(LineKind::Username),
            label: "Username",
            focused: true,
            auto_focus: true,
        };
        let secrets = [
            secret(TextKind::RECOVERY_KEY, "Recovery key"),
            secret(TextKind::ACCOUNT_PASSWORD, "Password"),
            secret(TextKind::PASSPHRASE, "Passphrase"),
            secret(TextKind::PASSPHRASE, "Again"),
        ];
        for before in secrets {
            for after in [COMPOSER, name].into_iter().chain(secrets) {
                let same = before == after;
                assert_eq!(
                    field_focus_plan(Some(before), Some(after), GestureFocus::None, true),
                    if same {
                        FieldFocusPlan::Keep
                    } else {
                        FieldFocusPlan::Release
                    },
                    "{} to {}",
                    before.label,
                    after.label
                );
                // The user's own way there keeps the keyboard open.
                for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar] {
                    assert!(
                        field_focus_plan(Some(before), Some(after), gesture, true).ends_focused(),
                        "{} to {}",
                        before.label,
                        after.label
                    );
                }
            }
        }
    }

    /// `#field` is written in one place, and what it holds is asked about there: an open
    /// composition keeps its text only as long as that is for the same place.
    #[test]
    fn whatever_writes_the_field_asks_whether_what_it_holds_is_stale() {
        let shell = include_str!("shell.rs");
        let (before, rest) = shell
            .split_once("    fn sync_field(")
            .expect("the function");
        let (body, after) = rest.split_once("\n    }\n").expect("its end");
        assert!(body.contains(".take_field_stale()") && body.contains("force_sync || stale"));
        for elsewhere in [before, after] {
            let code: String = elsewhere.split_whitespace().collect();
            for other in [".take_field_stale()", "self.field.sync(", "field().sync("] {
                assert!(!code.contains(other), "{other}");
            }
        }
    }

    #[test]
    fn a_field_the_gesture_focuses_gets_its_caret_only_after_the_focus() {
        // A tap on the drawn composer with the keyboard closed: `.focus()` comes first,
        // then the caret; the value sync before it sets none.
        let plan = field_focus_plan(Some(COMPOSER), Some(COMPOSER), TAP_TEXT, false);
        assert_eq!(plan, FieldFocusPlan::Focus);
        assert!(plan.ends_focused());
        assert!(!plan.may_set_caret(false));
        assert_eq!(
            caret_for_value_sync(plan.may_set_caret(false), "", (None, None), "draft", 5),
            None
        );
        // Login: Username -> Password with the keyboard open moves the focus to the
        // password input; the input gets no caret before it has the focus.
        let user = FieldTarget {
            kind: TextKind::Line(LineKind::Username),
            label: "Username",
            focused: true,
            auto_focus: false,
        };
        let pass = FieldTarget {
            kind: TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            label: "Password",
            focused: true,
            auto_focus: false,
        };
        let swap = field_focus_plan(Some(user), Some(pass), GestureFocus::Preserve, true);
        assert_eq!(swap, FieldFocusPlan::Focus);
        assert!(!swap.may_set_caret(false));
        // A tap on the composer while its control has the focus already: as before.
        let again = field_focus_plan(Some(COMPOSER), Some(COMPOSER), TAP_TEXT, true);
        assert_eq!(again, FieldFocusPlan::Focus);
        assert!(again.may_set_caret(true));
        assert_eq!(
            caret_for_value_sync(again.may_set_caret(true), "", (None, None), "draft", 5),
            Some(5)
        );
    }

    #[test]
    fn a_focused_field_that_keeps_the_focus_follows_the_apps_caret_as_before() {
        let plan = field_focus_plan(Some(COMPOSER), Some(COMPOSER), GestureFocus::None, true);
        assert_eq!(plan, FieldFocusPlan::Keep);
        assert!(plan.ends_focused());
        assert!(plan.may_set_caret(true));
        // The other control (the hidden password input) has no focus: no caret.
        assert!(!plan.may_set_caret(false));

        // A new value: the app's caret, in UTF-16 units.
        assert_eq!(
            caret_for_value_sync(true, "hel", (Some(3), Some(3)), "hello", 5),
            Some(5)
        );
        assert_eq!(
            caret_for_value_sync(true, "", (None, None), "a😀b", 5),
            Some(3)
        );
        // The same text, a collapsed caret elsewhere (a click into the drawn composer).
        assert_eq!(
            caret_for_value_sync(true, "hello", (Some(0), Some(0)), "hello", 5),
            Some(5)
        );
        // The same text and caret, a range the user selected, or no selection read.
        assert_eq!(
            caret_for_value_sync(true, "hello", (Some(5), Some(5)), "hello", 5),
            None
        );
        assert_eq!(
            caret_for_value_sync(true, "hello", (Some(0), Some(5)), "hello", 2),
            None
        );
        assert_eq!(
            caret_for_value_sync(true, "hello", (None, None), "hello", 2),
            None
        );
    }

    #[test]
    fn field_sync_skips_only_identical_non_secret_idle_snapshots() {
        let snap = |text: &str, cursor: usize, focused: Option<FieldElement>| {
            SyncedFieldSnapshot::from_non_secret(
                COMPOSER,
                text,
                cursor,
                "Send",
                !text.is_empty(),
                EnterHint::Send,
                true,
                focused,
                false,
            )
        };
        let a = snap("hello", 5, Some(FieldElement::TextArea));
        assert!(can_skip_field_sync(a, a, GestureFocus::None, false));
        // Forced resync or user gesture always runs DOM sync.
        assert!(!can_skip_field_sync(a, a, GestureFocus::None, true));
        assert!(!can_skip_field_sync(a, a, TAP_TEXT, false));
        // Any change in text, cursor, or DOM focus invalidates the skip.
        assert!(!can_skip_field_sync(
            a,
            snap("hello!", 6, Some(FieldElement::TextArea)),
            GestureFocus::None,
            false
        ));
        assert!(!can_skip_field_sync(
            a,
            snap("hello", 2, Some(FieldElement::TextArea)),
            GestureFocus::None,
            false
        ));
        assert!(!can_skip_field_sync(
            a,
            snap("hello", 5, None),
            GestureFocus::None,
            false
        ));
        // Secrets never produce a cacheable snapshot.
        let secret = FieldTarget {
            kind: TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            label: "Password",
            focused: true,
            auto_focus: false,
        };
        let s = SyncedFieldSnapshot::from_non_secret(
            secret,
            "pass",
            4,
            "Log in",
            true,
            EnterHint::Go,
            true,
            Some(FieldElement::SecretInput),
            false,
        );
        assert!(s.is_none());
        assert!(!can_skip_field_sync(s, s, GestureFocus::None, false));
    }

    #[test]
    fn swap_while_dom_focused_never_returns_keep_across_gestures() {
        let user = FieldTarget {
            kind: TextKind::Line(LineKind::Username),
            label: "Username",
            focused: true,
            auto_focus: false,
        };
        let pass = FieldTarget {
            kind: TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            label: "Password",
            focused: true,
            auto_focus: false,
        };
        let info_filter = FieldTarget {
            kind: TextKind::Line(LineKind::Search),
            label: "Filter",
            focused: true,
            auto_focus: false,
        };
        for (before, after) in [
            (info_filter, COMPOSER),
            (COMPOSER, info_filter),
            (user, pass),
        ] {
            for gesture in [
                GestureFocus::None,
                GestureFocus::Preserve,
                GestureFocus::KeyOrBar,
                TAP_TEXT,
                TAP_OTHER,
            ] {
                let plan = field_focus_plan(Some(before), Some(after), gesture, true);
                assert_ne!(
                    plan,
                    FieldFocusPlan::Keep,
                    "{before:?}->{after:?} {gesture:?}"
                );
                assert!(
                    matches!(plan, FieldFocusPlan::Focus | FieldFocusPlan::Release),
                    "{before:?}->{after:?} {gesture:?} => {plan:?}"
                );
                let closed = field_focus_plan(Some(before), Some(after), gesture, false);
                if matches!(gesture, GestureFocus::None | GestureFocus::Preserve) {
                    assert_eq!(closed, FieldFocusPlan::StayClosed, "{gesture:?}");
                }
            }
        }
    }

    #[test]
    fn synced_field_snapshot_debug_redacts_text_digest() {
        let snap = SyncedFieldSnapshot::from_non_secret(
            COMPOSER,
            "yes",
            3,
            "Send",
            true,
            EnterHint::Send,
            true,
            Some(FieldElement::TextArea),
            false,
        )
        .expect("composer produces a non-secret snapshot");
        let rendered = format!("{snap:?}");
        let hex: String = snap
            .text_digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let bytes_repr = format!("{:?}", snap.text_digest);
        assert!(rendered.contains("<text digest>"), "{rendered}");
        assert!(!rendered.contains("yes"), "{rendered}");
        assert!(!rendered.contains(&hex), "{rendered}");
        assert!(!rendered.contains(&hex[..8]), "{rendered}");
        assert!(!rendered.contains(&bytes_repr), "{rendered}");
    }
}
