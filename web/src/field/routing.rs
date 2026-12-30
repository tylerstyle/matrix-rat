//! Whose a key is while the field has the focus: the browser's, which edits the text, or the app's.
//! What Return does on a phone, a new line or sending, by the setting; and whether a real keyboard is
//! connected to it, for then Enter is the app's, as on a computer.

use matrix_rat_engine::engine::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, TextKind};

use super::composition::CompositionGuard;
use crate::keybar::{self, ModifierLatch};
use crate::keys::{self, KeyDown};
use crate::viewport::ZOOM_EPSILON;

/// Minimum vertical drop (in CSS pixels) below the tallest layout height at the current
/// width to count a `visualViewport` shrink as the soft keyboard opening.
pub const SOFT_KEYBOARD_SHRINK_PX: f64 = 120.0;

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

/// [`route_field_key_guarded`], without a composition before it and without "Enter on phones".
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

/// [`route_field_key_guarded`], without a composition before it.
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
/// - With `phone_enter_sends` (the setting "Enter on phones") a plain Return in the composer sends
///   ([`FieldKeyAction::Submit`]) on a phone's own keyboard (coarse pointer, no hardware keyboard)
///   instead of breaking the line. An open completion still takes Return, and so does a Ctrl or
///   Alt chord (Alt-Enter is the line break).
/// - `composition_guard` ignores the Enter that Safari sends right after `compositionend`.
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

/// [`beforeinput_action_for`], with a keyboard that is no phone's.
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

#[cfg(test)]
mod tests;
