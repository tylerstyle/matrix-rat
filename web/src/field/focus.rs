//! Whether the field gets the browser's focus, keeps it or loses it, which on a phone opens and closes
//! the keyboard. A phone opens it only inside a tap or a key press, and nobody wants it unasked.
//!
//! One rule for what a tap does, besides one on a text, which always opens it: the keyboard is
//! there while the user writes, and the app says so ([`FieldTarget::auto_focus`]). A tap that begins
//! something to write (`Edit`, `Reply`) opens it, one that leaves the user in the text (the cross
//! of a file, a reaction) leaves it as it is, and any other closes it. That the text has the keys
//! is not enough: in a room that was just opened it has them, too. A window over the text leaves it
//! as it was, once it is closed. A key that leads elsewhere, of the key bar or the keyboard's own
//! (`Go`), goes by the same.

use std::cell::RefCell;

use matrix_rat_engine::engine::{App, EnterHint, TextKind, Touch};

use super::FieldTarget;
use super::element::attrs_for;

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

impl GestureFocus {
    /// What `of` says of the app. Where that cannot be asked now, the keyboard stays as it is.
    pub fn asked_of(app: &RefCell<App>, of: impl FnOnce(&App) -> Self) -> Self {
        app.try_borrow().map_or(Self::Preserve, |app| of(&app))
    }

    /// What a tap at `cell`, which began as `touch`, does, before the app gets it. One that the app does
    /// nothing with leaves the keyboard as it is, too: it was for what is not there any more, or for what
    /// has just changed. And one on a room or a message is none on the field that may be at its place by
    /// now.
    pub fn of_tap(app: &App, cell: (u16, u16), touch: Option<&Touch>) -> Self {
        let (column, row) = cell;
        let is_followed = touch.is_some_and(|touch| touch.on.is_followed());
        if !app.is_tap_meant(cell, touch) || !is_followed && app.is_paste_text_hit(column, row) {
            return Self::Preserve;
        }
        Self::GridTap {
            tapped_text_hit: !is_followed && app.is_text_hit(column, row),
        }
    }

    /// What a click at `cell` does, which no finger made.
    pub fn of_click(app: &App, cell: (u16, u16)) -> Self {
        Self::of_tap(app, cell, None)
    }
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
/// `gesture` (for example, tapping a non-text row such as `"▸ Room settings"`, or opening
/// `Room info` or a room from the command palette, so Android Chrome closes / does not re-pop
/// the soft keyboard).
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
        } => !after.auto_focus,
        // (The message box: the key opened a room, closed a window or left a thread.)
        GestureFocus::KeyOrBar | GestureFocus::Preserve => {
            !after.auto_focus
                && before != Some(after)
                && (after.kind == TextKind::Composer
                    || matches!(after.label, "Filter" | "Filter rooms"))
        }
        GestureFocus::None
        | GestureFocus::GridTap {
            tapped_text_hit: true,
        } => false,
    }
}

/// A phone's text field has lost the focus: by the phone's own key that puts its keyboard away, or
/// because something else took it. Nobody writes in the message box any more.
pub fn field_left(app: &mut App) {
    app.on_field_focus(false);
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

impl FieldTarget {
    /// This target for [`field_focus_plan`] while a real keyboard is in use
    /// ([`super::HardwareKeyboard::in_use`]) and the field has the focus. Nothing covers the chat,
    /// so the message box keeps it: without it the browser makes no accent of a dead key, and no
    /// input method works.
    pub fn at_real_keyboard(mut self) -> Self {
        self.auto_focus |= self.kind == TextKind::Composer;
        self
    }
}

/// Tells the app after a sync whether the field has the focus. At a real keyboard that says
/// nothing of writing, as the box has it in a room that is only read, too.
pub fn field_synced(app: &mut App, has_focus: bool, real_keyboard: bool) {
    if !(has_focus && real_keyboard) {
        app.on_field_focus(has_focus);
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

#[cfg(test)]
mod taps;
#[cfg(test)]
mod tests;
