//! The text field on a phone, and the visible one (`mr.text_field=always`): it holds all of the
//! app's text and the caret, and gets the focus only from a tap, since that opens the keyboard. The
//! rules, without a browser, are in `crate::field`.

use matrix_rat_engine::engine::{TextFocus, TextKind};

use super::TextField;
use super::control::{Control, set_attr_if_changed, set_bool_marker_attr, set_or_remove_attr};
use crate::field::{
    self, FieldAttrs, FieldFocusPlan, FieldTarget, GestureFocus, SyncedFieldSnapshot,
};

impl TextField {
    /// Mirrors `focus` (from `App::text_focus()`) into the DOM controls.
    ///
    /// Never rewrites `value` when the DOM already holds the same text (so iOS
    /// autocorrect is not disrupted by our own `Edit`). While an IME composition is
    /// active, leaves `value` untouched unless the target changed or `force_sync` is set
    /// and the engine's text diverged (e.g. tapping Send on Android Gboard clears the
    /// composer while Gboard still holds an open word composition). Calls `.focus()`
    /// synchronously when `gesture` warrants it so iOS Safari, iOS Firefox, and Android
    /// Chrome open the soft keyboard inside the user's tap gesture.
    ///
    /// What happens to the focus is decided first ([`field::field_focus_plan`]): the value
    /// sync moves the caret only of a control that has the focus and keeps it, and a sync
    /// after which no control is meant to have the focus blurs the one that has it then.
    pub(crate) fn sync(
        &self,
        focus: Option<&TextFocus>,
        gesture: GestureFocus,
        force_sync: bool,
        phone_enter_sends: bool,
        real_keyboard: bool,
    ) {
        let before = self.last_target.get();
        let after = focus.map(FieldTarget::from);
        self.last_target.set(after);
        self.active_kind.set(focus.map(TextFocus::kind));

        if !self.active() {
            if !matches!(focus.map(TextFocus::kind), Some(TextKind::Secret { .. })) {
                self.wipe_secret();
            }
            self.detach_inactive(None);
            return;
        }

        // Which control has the focus as the sync begins (nothing before the value sync
        // below gives a control the focus); read again at the end where none is to keep it.
        let control_focused = self.focused_control();
        let was_dom_focused = control_focused.is_some();
        let classes = self.container.class_list();
        let Some(focus) = focus else {
            self.last_synced.set(None);
            if self.cleared_when_none.get()
                && !was_dom_focused
                && !self.composing.get()
                && !self.secret_dirty.get()
                && self.mounted.get().is_none()
            {
                return;
            }
            self.cancel_composition_state();
            self.composing.set(false);
            self.send.set_disabled(true);
            self.detach_inactive(None);
            let _ = classes.remove_2("mr-field-line", "mr-field-row");
            // Read again, not taken from `was_dom_focused`: no control keeps the focus.
            self.blur_active();
            self.set_overlay_focused(false);
            self.cleared_when_none.set(true);
            return;
        };
        self.cleared_when_none.set(false);

        let next_snapshot = after.and_then(|target| {
            SyncedFieldSnapshot::from_non_secret(
                target,
                focus.text(),
                focus.cursor(),
                focus.submit_label(),
                focus.submit_enabled(),
                focus.enter_hint(),
                phone_enter_sends,
                control_focused,
                self.composing.get(),
            )
        });
        if field::can_skip_field_sync(self.last_synced.get(), next_snapshot, gesture, force_sync) {
            return;
        }

        if matches!(focus.kind(), TextKind::Line(_)) {
            let _ = classes.add_1("mr-field-line");
        } else {
            let _ = classes.remove_1("mr-field-line");
        }
        let _ = classes.toggle_with_force("mr-field-row", focus.one_row());

        let attrs = field::attrs_for_phone_text(
            focus.kind(),
            focus.enter_hint(),
            phone_enter_sends,
            focus.text(),
        );
        self.send.set_text_content(Some(focus.submit_label()));
        self.send.set_disabled(!focus.submit_enabled());

        let target_changed =
            before.map(|b| (b.kind, b.label)) != Some((focus.kind(), focus.label()));
        if target_changed {
            self.cancel_composition_state();
        }

        // Known before any value is written: whether a control may get its caret now.
        let wanted = if real_keyboard && was_dom_focused {
            after.map(FieldTarget::at_real_keyboard)
        } else {
            after
        };
        let plan = field::field_focus_plan(before, wanted, gesture, was_dom_focused);

        // Attach the new control first (while any old control stays mounted) so focus
        // transfers directly `old -> new` with no unfocused gap and the blur listener
        // sees the new control already holding DOM focus.
        self.attach_control(attrs.element);

        let control = self.control(attrs.element);
        if attrs.element.is_secret() {
            self.secret_dirty.set(true);
        }
        dress(control, attrs, focus.label());
        control.enable();

        let text_diverged = force_sync && control.holds(focus.text()) == Some(false);
        if text_diverged {
            self.cancel_composition_state();
        }
        if !self.composing.get() || target_changed || text_diverged {
            self.composing.set(false);
            let may_set_caret = plan.may_set_caret(control_focused == Some(attrs.element));
            control.sync_value(focus.text(), focus.cursor(), may_set_caret);
        }

        match plan {
            FieldFocusPlan::Release => self.cancel_composition_state(),
            FieldFocusPlan::Focus => {
                let _ = control.html().focus();
                control.set_caret(field::byte_to_utf16(focus.text(), focus.cursor()));
            }
            FieldFocusPlan::Keep | FieldFocusPlan::StayClosed => {}
        }
        // Now that focus has moved to the new control (when planned), wipe/neutralize
        // (if leaving `#field-secret`) and detach the old control in this same task.
        self.detach_inactive(Some(attrs.element));
        let ended_focused = if plan.ends_focused() {
            let focused = self.focused_control();
            self.set_overlay_focused(focused.is_some());
            focused
        } else {
            // Read again after the value sync, not taken from `was_dom_focused`: a control
            // that has the focus now (one a browser focused as its value or selection
            // changed) would hold the keyboard, or its accessory bar, open unasked.
            self.blur_active();
            self.set_overlay_focused(false);
            None
        };
        self.last_synced.set(next_snapshot.map(|mut snap| {
            snap.control_focused = ended_focused;
            snap.composing = self.composing.get();
            snap
        }));
    }
}

/// Tells the browser what is typed into `control`: which keyboard it brings up, and what it may do
/// with the text by itself.
fn dress(control: Control<'_>, attrs: FieldAttrs, label: &str) {
    control.set_type(attrs.input_type);
    let el = control.html();
    set_or_remove_attr(el, "inputmode", attrs.input_mode);
    set_attr_if_changed(el, "placeholder", label);
    set_attr_if_changed(el, "aria-label", label);
    set_attr_if_changed(el, "enterkeyhint", attrs.enter_key_hint);
    set_attr_if_changed(el, "autocomplete", attrs.autocomplete);
    set_attr_if_changed(el, "autocapitalize", attrs.autocapitalize);
    set_attr_if_changed(el, "autocorrect", attrs.autocorrect);
    set_attr_if_changed(el, "spellcheck", attrs.spellcheck);
    if attrs.element.is_secret() {
        let ignored = attrs.suppress_password_managers;
        set_bool_marker_attr(el, "data-1p-ignore", ignored);
        for name in ["data-lpignore", "data-bwignore"] {
            set_or_remove_attr(el, name, if ignored { "true" } else { "" });
        }
    }
}
