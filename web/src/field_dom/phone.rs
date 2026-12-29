//! The text field on a phone, and the visible one (`mr.text_field=always`): it holds all of the
//! app's text and the caret, and gets the focus only from a tap, since that opens the keyboard. The
//! rules, without a browser, are in `crate::field`.

use matrix_rat_engine::engine::{TextFocus, TextKind};

use super::TextField;
use super::control::{
    set_attr_if_changed, set_bool_marker_attr, set_or_remove_attr, sync_input_value,
    sync_textarea_value,
};
use crate::field::{
    self, FieldElement, FieldFocusPlan, FieldTarget, GestureFocus, SyncedFieldSnapshot,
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
    ) {
        let before = self.last_target.get();
        let after = focus.map(|f| FieldTarget {
            kind: f.kind(),
            label: f.label(),
            focused: f.focused(),
            auto_focus: f.auto_focus(),
        });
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
        let plan = field::field_focus_plan(before, after, gesture, was_dom_focused);

        // Attach the new control first (while any old control stays mounted) so focus
        // transfers directly `old -> new` with no unfocused gap and the blur listener
        // sees the new control already holding DOM focus.
        self.attach_control(attrs.element);

        match attrs.element {
            FieldElement::SecretInput | FieldElement::ShownSecretInput => {
                self.secret_dirty.set(true);
                let secret = self.secret_el(attrs.element);

                if secret.type_() != attrs.input_type {
                    secret.set_type(attrs.input_type);
                }
                set_or_remove_attr(secret, "inputmode", attrs.input_mode);
                set_attr_if_changed(secret, "placeholder", focus.label());
                set_attr_if_changed(secret, "aria-label", focus.label());
                set_attr_if_changed(secret, "enterkeyhint", attrs.enter_key_hint);
                set_attr_if_changed(secret, "autocomplete", attrs.autocomplete);
                set_attr_if_changed(secret, "autocapitalize", attrs.autocapitalize);
                set_attr_if_changed(secret, "autocorrect", attrs.autocorrect);
                set_attr_if_changed(secret, "spellcheck", attrs.spellcheck);
                set_bool_marker_attr(secret, "data-1p-ignore", attrs.suppress_password_managers);
                set_or_remove_attr(
                    secret,
                    "data-lpignore",
                    if attrs.suppress_password_managers {
                        "true"
                    } else {
                        ""
                    },
                );
                set_or_remove_attr(
                    secret,
                    "data-bwignore",
                    if attrs.suppress_password_managers {
                        "true"
                    } else {
                        ""
                    },
                );
                let _ = secret.remove_attribute("hidden");
                secret.set_disabled(false);

                let text_diverged = force_sync && secret.value() != focus.text();
                if text_diverged {
                    self.cancel_composition_state();
                }
                if !self.composing.get() || target_changed || text_diverged {
                    self.composing.set(false);
                    let may_set_caret = plan.may_set_caret(control_focused == Some(attrs.element));
                    sync_input_value(secret, focus.text(), focus.cursor(), may_set_caret);
                }
            }
            FieldElement::LineInput => {
                if self.line.type_() != attrs.input_type {
                    self.line.set_type(attrs.input_type);
                }
                set_or_remove_attr(&self.line, "inputmode", attrs.input_mode);
                set_attr_if_changed(&self.line, "placeholder", focus.label());
                set_attr_if_changed(&self.line, "aria-label", focus.label());
                set_attr_if_changed(&self.line, "enterkeyhint", attrs.enter_key_hint);
                set_attr_if_changed(&self.line, "autocomplete", attrs.autocomplete);
                set_attr_if_changed(&self.line, "autocapitalize", attrs.autocapitalize);
                set_attr_if_changed(&self.line, "autocorrect", attrs.autocorrect);
                set_attr_if_changed(&self.line, "spellcheck", attrs.spellcheck);
                let _ = self.line.remove_attribute("hidden");
                self.line.set_disabled(false);

                let text_diverged = force_sync && self.line.value() != focus.text();
                if text_diverged {
                    self.cancel_composition_state();
                }
                if !self.composing.get() || target_changed || text_diverged {
                    self.composing.set(false);
                    let may_set_caret =
                        plan.may_set_caret(control_focused == Some(FieldElement::LineInput));
                    sync_input_value(&self.line, focus.text(), focus.cursor(), may_set_caret);
                }
            }
            FieldElement::TextArea => {
                set_or_remove_attr(&self.textarea, "inputmode", attrs.input_mode);
                set_attr_if_changed(&self.textarea, "placeholder", focus.label());
                set_attr_if_changed(&self.textarea, "aria-label", focus.label());
                set_attr_if_changed(&self.textarea, "enterkeyhint", attrs.enter_key_hint);
                set_attr_if_changed(&self.textarea, "autocomplete", attrs.autocomplete);
                set_attr_if_changed(&self.textarea, "autocapitalize", attrs.autocapitalize);
                set_attr_if_changed(&self.textarea, "autocorrect", attrs.autocorrect);
                set_attr_if_changed(&self.textarea, "spellcheck", attrs.spellcheck);
                let _ = self.textarea.remove_attribute("hidden");
                self.textarea.set_disabled(false);

                let text_diverged = force_sync && self.textarea.value() != focus.text();
                if text_diverged {
                    self.cancel_composition_state();
                }
                if !self.composing.get() || target_changed || text_diverged {
                    self.composing.set(false);
                    let may_set_caret =
                        plan.may_set_caret(control_focused == Some(FieldElement::TextArea));
                    sync_textarea_value(
                        &self.textarea,
                        focus.text(),
                        focus.cursor(),
                        may_set_caret,
                    );
                }
            }
        }

        match plan {
            FieldFocusPlan::Release => self.cancel_composition_state(),
            FieldFocusPlan::Focus => match attrs.element {
                FieldElement::SecretInput | FieldElement::ShownSecretInput => {
                    let secret = self.secret_el(attrs.element);
                    let _ = secret.focus();
                    let pos = field::byte_to_utf16(focus.text(), focus.cursor());
                    let _ = secret.set_selection_range(pos, pos);
                }
                FieldElement::LineInput => {
                    let _ = self.line.focus();
                    let pos = field::byte_to_utf16(focus.text(), focus.cursor());
                    let _ = self.line.set_selection_range(pos, pos);
                }
                FieldElement::TextArea => {
                    let _ = self.textarea.focus();
                    let pos = field::byte_to_utf16(focus.text(), focus.cursor());
                    let _ = self.textarea.set_selection_range(pos, pos);
                }
            },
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
