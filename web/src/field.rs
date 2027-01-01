//! The rules of the page's own text field and its Send button, `#field`: what a browser gives the
//! app that no grid of cells can, a phone's keyboard, input methods and password managers. Only
//! rules, no page: they are built and tested natively as well (`cargo test --workspace`). What
//! follows them in the page is `field_dom.rs`. Why it is as it is:
//! docs/developers/WEB-PHASE-2.md §3, "The Send button and the native text field" and "The composer
//! as a native text field".
//!
//! | File | Holds |
//! |---|---|
//! | `presentation.rs` | how the field is shown, if at all: the setting `mr.text_field`, touch or mouse |
//! | `element.rs` | which HTML element takes the text, and its attributes |
//! | `caret.rs` | the caret: the browser's UTF-16 units and the app's bytes |
//! | `composition.rs` | text that an input method puts together, and the Enter that ends it |
//! | `routing.rs` | whose a key is, the browser's or the app's; what Return does on a phone |
//! | `focus.rs` | when the field gets the focus, and so when a phone's keyboard opens and closes |
//!
//! In here is what they share of the app's text focus, and when a change needs nothing written into
//! the page.

mod caret;
mod composition;
mod element;
mod focus;
mod presentation;
mod routing;

use matrix_rat_engine::engine::{EnterHint, TextFocus, TextKind};
use sha2::{Digest, Sha256};

pub use caret::{
    FieldSelection, byte_to_utf16, caret_for_value_sync, collapsed_caret, field_selection_state,
    utf16_to_byte,
};
pub use composition::{
    CompositionGuard, PendingCompositionRead, cancels_composition, is_desktop_safari_ua,
};
pub use element::{
    FieldAttrs, FieldElement, attrs_for, attrs_for_phone, attrs_for_phone_text,
    is_slash_command_draft, mount_transition,
};
pub use focus::{
    FieldFocusPlan, GestureFocus, field_focus_plan, field_left, field_synced,
    should_blur_after_gesture, should_focus_after_gesture,
};
pub use presentation::{
    FieldMode, FieldPresentation, PointerModality, STORAGE_KEY, overlay_field_scale,
};
pub use routing::{
    BeforeInputAction, FieldKeyAction, HardwareKeyboard, PhoneKeyboard, beforeinput_action_for,
    route_field_key_guarded,
};
#[cfg(test)]
pub use routing::{beforeinput_action, route_field_key, route_field_key_for};

/// Lightweight identity of the engine's current text focus (carries no text or secrets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldTarget {
    pub kind: TextKind,
    pub label: &'static str,
    pub focused: bool,
    pub auto_focus: bool,
}

impl From<&TextFocus> for FieldTarget {
    fn from(focus: &TextFocus) -> Self {
        Self {
            kind: focus.kind(),
            label: focus.label(),
            focused: focus.focused(),
            auto_focus: focus.auto_focus(),
        }
    }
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
