//! Pure rules for the native HTML text field and Send button (docs/developers/WEB-PHASE-2.md §3,
//! "The Send button and the native text field" and "The composer as a native text field").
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
    EnterHint, InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, LineKind, SecretKind,
    ShellCommand, TextKind, floor_grapheme,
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

/// When and how the native HTML text field is shown (docs/developers/WEB-PHASE-2.md §3, Task 129).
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
        TextKind::Line(LineKind::Name) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "sentences",
            autocorrect: "off",
            spellcheck: "false",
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
/// (docs/developers/WEB-PHASE-2.md §3).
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
                        // (Submit does not say of a key that it is held: it is sent once.)
                        if ev.kind == KeyEventKind::Repeat {
                            FieldKeyAction::Ignore
                        } else {
                            FieldKeyAction::Submit
                        }
                    } else {
                        FieldKeyAction::Native
                    }
                } else if matches!(down.code, "Enter" | "NumpadEnter") {
                    FieldKeyAction::Engine(ev)
                } else {
                    FieldKeyAction::Native
                }
            }
            TextKind::Line(_) | TextKind::Secret { .. } => FieldKeyAction::Engine(KeyEvent {
                modifiers: KeyModifiers::NONE,
                ..ev
            }),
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
mod tests;
