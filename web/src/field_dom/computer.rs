//! The text field on a computer: nobody sees it, it has the focus as long as the app takes text, and
//! holds the text around the caret, for dead keys and input methods. The rules, without a browser,
//! are in `crate::typing`.

use matrix_rat_engine::engine::{TextFocus, TextKind};
use web_sys::{Element, Event, EventTarget};

use super::TextField;
use super::control::{Control, set_attr_if_changed, set_or_remove_attr};
use crate::dom;
use crate::field::{self, FieldElement, FieldFocusPlan, FieldTarget};
use crate::typing::{self, FieldPart, Holder, Typing};

impl TextField {
    pub(crate) fn typing(&self) -> Typing {
        self.typing.get()
    }

    /// The keys so far, after another one.
    pub(crate) fn set_typing(&self, typing: Typing) {
        self.typing.set(typing);
    }

    /// The field has lost the focus.
    pub(crate) fn forget_keys(&self) {
        let mut typing = self.typing.get();
        typing.loses_focus();
        self.typing.set(typing);
    }

    /// Whether a composition that has just begun on a computer goes on. If not it is ended at
    /// once, and nothing of it is the app's.
    pub(crate) fn begin_desktop_composition(&self) -> bool {
        let mut typing = self.typing.get();
        let goes_on = typing.composition_starts();
        self.typing.set(typing);
        if !goes_on {
            self.blur_active();
            self.composing.set(false);
        }
        goes_on
    }

    /// Whether `event` is of the control for the app's text target of now. When the app goes to
    /// another field in the middle of an accent (a window has opened by itself), the browser
    /// ends that one in the control that is left, and what it says of it must not get into the
    /// next: that can be a password's.
    pub(crate) fn is_from_target(&self, event: &Event) -> bool {
        self.active_kind.get().is_some_and(|kind| {
            let (_, control) = self.desktop_control(kind);
            let control: &EventTarget = control.html().as_ref();
            event.target().is_some_and(|target| target == *control)
        })
    }

    /// [`Typing::drops_input`]
    pub(crate) fn drops_input(&self, ended: bool) -> bool {
        let mut typing = self.typing.get();
        let dropped = typing.drops_input(ended);
        self.typing.set(typing);
        dropped
    }

    /// The attributes of a computer's field, or without those a phone's sync does not set.
    pub(super) fn set_desktop_attributes(&self, desktop: bool) {
        let controls: [&Element; 2] = [self.textarea.as_ref(), self.line.as_ref()];
        for control in controls {
            if desktop {
                for (name, value) in typing::ATTRIBUTES {
                    set_attr_if_changed(control, name, value);
                }
            } else {
                let _ = control.remove_attribute("tabindex");
            }
            for (name, value) in typing::ATTRIBUTES_HERE_ONLY {
                set_or_remove_attr(control, name, if desktop { value } else { "" });
            }
        }
        if desktop {
            // Only of a text field can the selection be read and set.
            self.line.set_type("text");
        }
    }

    /// Forgets what a computer's field knows of the text and the keys it was for.
    pub(super) fn forget_desktop(&self) {
        self.wanted.set(false);
        self.typing.set(Typing::default());
        self.part.set(FieldPart::default());
        self.placed.set(0);
    }

    /// The control on a computer for a text target of this kind.
    fn desktop_control(&self, kind: TextKind) -> (FieldElement, Control<'_>) {
        match kind {
            TextKind::Composer => (FieldElement::TextArea, Control::Area(&self.textarea)),
            TextKind::Line(_) => (FieldElement::LineInput, Control::Input(&self.line)),
            TextKind::Secret { .. } => {
                let element = FieldElement::for_secret_on_a_computer(dom::text_can_be_private());
                (element, Control::Secret(self.secret_el(element)))
            }
        }
    }

    /// Makes the control of `element` what a secret is typed into on a computer.
    fn dress_secret(&self, element: FieldElement) {
        let secret = self.secret_el(element);
        self.secret_dirty.set(true);
        let password = element == FieldElement::SecretInput;
        let input_type = if password { "password" } else { "text" };
        if secret.type_() != input_type {
            secret.set_type(input_type);
        }
        let attributes = typing::ATTRIBUTES.into_iter();
        for (name, value) in attributes
            .chain(typing::ATTRIBUTES_HERE_ONLY)
            .chain(typing::SECRET_ATTRIBUTES)
        {
            set_attr_if_changed(secret, name, value);
        }
    }

    /// Whether the field on a computer is for a secret now: nothing of that is ever in it.
    pub(crate) fn is_for_secret(&self) -> bool {
        matches!(self.active_kind.get(), Some(TextKind::Secret { .. }))
    }

    /// [`Self::sync`] on a computer: the control of the app's text target has the focus while
    /// it is `wanted`, whatever the user did last, and holds the app's text around the caret.
    /// Out of a composition, or with `force_sync` and another text, that is written anew.
    pub(crate) fn sync_desktop(&self, focus: Option<&TextFocus>, wanted: bool, force_sync: bool) {
        self.wanted.set(wanted && focus.is_some());
        let Some(focus) = focus.filter(|_| wanted) else {
            if self.mounted.get().is_some() || self.is_dom_focused() {
                self.leave_controls();
            }
            return;
        };
        let (element, control) = self.desktop_control(focus.kind());
        // The app shows and keeps a secret itself.
        let (text, cursor) = if element.is_secret() {
            ("", 0)
        } else {
            (focus.text(), focus.cursor())
        };
        let after = FieldTarget {
            kind: focus.kind(),
            label: focus.label(),
            focused: focus.focused(),
            auto_focus: focus.auto_focus(),
        };
        let before = self.last_target.replace(Some(after));
        let target_changed = before.map(|b| (b.kind, b.label)) != Some((after.kind, after.label));
        self.active_kind.set(Some(focus.kind()));
        if target_changed {
            self.cancel_composition_state();
            self.typing.set(Typing::default());
            let classes = self.container.class_list();
            let _ = classes.toggle_with_force("mr-field-line", element == FieldElement::LineInput);
            let _ = classes.toggle_with_force("mr-field-row", focus.one_row());
            if element.is_secret() {
                self.dress_secret(element);
            }
            set_attr_if_changed(control.html(), "aria-label", focus.label());
        }
        let holder = match self.focused_control() {
            Some(focused) if focused == element => Holder::Target,
            Some(_) => Holder::OtherControl,
            None if dom::focused_element().is_some() => Holder::Elsewhere,
            None => Holder::Nothing,
        };
        self.attach_control(element);
        control.enable();
        let held = || {
            let part = self.part.get().of(text);
            part.is_some_and(|part| control.holds(part).unwrap_or(true))
        };
        if !self.composing.get() || target_changed || (force_sync && !held()) {
            self.composing.set(false);
            self.cancel_composition_state();
            self.write_part(control, text, cursor);
        }
        if typing::focus_plan(wanted, holder) == FieldFocusPlan::Focus {
            dom::focus_no_scroll(control.html());
            control.set_caret(self.placed.get());
        }
        self.detach_inactive(Some(element));
    }

    /// The app's text around its caret, and the caret.
    fn write_part(&self, control: Control<'_>, text: &str, cursor: usize) {
        let part = FieldPart::around(text, cursor);
        let held = part.of(text).unwrap_or_default();
        self.part.set(part);
        if control.holds(held) != Some(true) {
            control.put(held);
        }
        let caret = field::byte_to_utf16(held, part.caret(cursor));
        self.placed.set(caret);
        if control.selection() != Some((caret, caret)) {
            control.set_caret(caret);
        }
    }

    /// Which part of the app's text the field on a computer holds.
    pub(crate) fn part(&self) -> FieldPart {
        self.part.get()
    }

    /// Puts the caret back where the app has it, on a computer: nothing but the app moves it,
    /// and what is selected in a field that nobody sees would go with the next accent.
    pub(crate) fn hold_caret(&self) {
        if self.composing.get() {
            return;
        }
        let control = self
            .active_kind
            .get()
            .map(|kind| self.desktop_control(kind).1);
        let placed = self.placed.get();
        if let Some(control) = control
            && control.selection() != Some((placed, placed))
        {
            control.set_caret(placed);
        }
    }

    /// Whether the field on a computer is to have the focus and nothing on the page has it: what
    /// had it (the emoji picker, a button) has gone, or a click has taken it. Not while text of
    /// the page is marked: that would go with the focus.
    pub(crate) fn lost_focus(&self) -> bool {
        self.is_desktop()
            && self.wanted.get()
            && dom::focused_element().is_none()
            && !dom::page_text_selected()
    }

    /// Ends a composition on a computer the way a click does in any field: what is composed
    /// stays, and its `input` goes to the app before this returns.
    pub(crate) fn commit_composition(&self) {
        if self.is_desktop() && self.composing.get() {
            self.blur_active();
        }
    }
}
