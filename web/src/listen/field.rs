//! What is typed into the page's own text field, which stands for the app's: its text and caret go
//! to the app. On a phone it is what opens the keyboard; on a computer it is there for dead keys and
//! input methods. The field itself is `crate::field_dom`; its keys are in `keys.rs`.

use std::rc::Rc;

use matrix_rat_engine::engine::{InputEvent, ShellCommand, TextKind, Zeroizing};
use web_sys::{CompositionEvent, InputEvent as DomInputEvent, PointerEvent};

use super::pointers::is_touch;
use crate::field::{BeforeInputAction, FieldSelection, GestureFocus};
use crate::shell::{Shell, Work};
use crate::{keys, typing};

/// A tap or primary press on the native text field's Send button (`mr.text_field=always`):
/// `pointerdown` with `preventDefault` leaves the soft keyboard as it is (open stays open,
/// closed stays closed) while sending `ShellCommand::Submit`.
pub(super) fn field_send_down(shell: &Rc<Shell>, event: &PointerEvent) {
    if shell.stopped() {
        return;
    }
    shell.cancel_glide();
    if !is_touch(event) && event.button() != 0 {
        return;
    }
    event.prevent_default();
    if shell.field().send_button().disabled() {
        return;
    }
    shell.run_gesture(
        Work::Input(InputEvent::Shell(ShellCommand::Submit)),
        GestureFocus::Preserve,
    );
    shell.observe_pointer_type(&event.pointer_type());
}

/// Intercepts `beforeinput` on `#field-text` / `#field-line` / `#field-secret` for step 14's latched
/// `Ctrl`/`Alt` chords (phone soft keyboards) and mobile soft-keyboard line-break submits.
pub(super) fn field_beforeinput(shell: &Rc<Shell>, event: &DomInputEvent) {
    if shell.stopped() {
        return;
    }
    if shell.field().is_desktop() {
        let field = shell.field();
        if !field
            .typing()
            .allows(&event.input_type(), field.is_composing())
        {
            event.prevent_default();
        }
        return;
    }
    let input_type = event.input_type();
    let data = event.data();
    let (action, _) = shell.handle_field_beforeinput(&input_type, data.as_deref());
    match action {
        BeforeInputAction::Allow => {}
        BeforeInputAction::Key(key) => {
            event.prevent_default();
            if keys::accepts(key, shell.binds(key)) {
                shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
            }
        }
        BeforeInputAction::Submit => {
            event.prevent_default();
            shell.run_gesture(
                Work::Input(InputEvent::Shell(ShellCommand::Submit)),
                GestureFocus::Preserve,
            );
        }
    }
}

/// Pushes the native field's full text and grapheme-aligned caret to `App` as one `Edit`.
/// Not when the field has lost the focus meanwhile and its text is the engine's already (a
/// tap on a message commits an open word on blur): the caret the browser reports for a
/// blurred field must not replace the engine's, nor take the focus back.
pub(super) fn field_input(shell: &Rc<Shell>) {
    if shell.stopped() {
        return;
    }
    shell.field().note_dom_changed();
    let Some((text, cursor)) = shell.field().read_value_and_cursor() else {
        return;
    };
    if !shell.field().is_dom_focused() && shell.active_text_matches(&text) {
        return;
    }
    shell.run(Work::Input(InputEvent::Edit { text, cursor }));
}

/// Something was typed into the field on a computer: its text goes to the app, or, where it is
/// not from an input method or a dead key, the app's into the field.
pub(super) fn desktop_input(shell: &Rc<Shell>, event: Option<&DomInputEvent>) {
    if shell.stopped() {
        return;
    }
    let (field, kind) = (shell.field(), event.map(DomInputEvent::input_type));
    let typed = !field.drops_input(false)
        && kind
            .as_deref()
            .is_none_or(|kind| field.typing().allows(kind, field.is_composing()));
    if field.is_for_secret() {
        // What a composition makes is known at its end.
        if !field.is_composing() {
            let inserted = typed && kind.as_deref() == Some("insertText");
            desktop_secret(
                shell,
                event.filter(|_| inserted).and_then(DomInputEvent::data),
            );
        }
    } else if typed {
        desktop_edit(shell);
    } else {
        shell.rewrite_field();
    }
}

/// Empties the field for a secret on a computer and hands the app what was typed there. That is
/// what the browser says was typed, never what the field holds: a password manager may have
/// put something there.
fn desktop_secret(shell: &Rc<Shell>, typed: Option<String>) {
    let typed = Zeroizing::new(typed.unwrap_or_default());
    shell.rewrite_field();
    for key in typing::secret_keys(&typed) {
        shell.run(Work::Input(InputEvent::Key(key)));
    }
}

/// A composition in the field on a computer is over. Its text is the app's already, unless the
/// browser says the last of it only now, or right after this.
pub(super) fn desktop_composed(shell: &Rc<Shell>, event: Option<&CompositionEvent>) {
    if shell.field().drops_input(true) {
        shell.rewrite_field();
    } else if shell.field().is_for_secret() {
        desktop_secret(shell, event.and_then(CompositionEvent::data));
    } else {
        desktop_edit(shell);
    }
}

/// Hands the field's text and caret on a computer to the app if they are not the app's.
fn desktop_edit(shell: &Rc<Shell>) {
    let Some(InputEvent::Edit { text, cursor }) = shell.desktop_edit() else {
        shell.rewrite_field();
        return;
    };
    if shell.active_text_and_cursor_matches(&text, cursor) {
        // Out of a composition the field may still want the text around the caret.
        shell.follow_app();
        return;
    }
    // A click ends a composition and takes the focus first: the caret of a field without it is
    // not where the app's is.
    if !shell.field().is_dom_focused() && shell.active_text_matches(&text) {
        return;
    }
    shell.run(Work::Input(InputEvent::Edit { text, cursor }));
}

/// Pushes caret movement or non-collapsed composer selection inside the focused native field to `App`.
pub(super) fn field_selection(shell: &Rc<Shell>) {
    if !shell.stopped() && shell.field().is_desktop() {
        shell.field().hold_caret();
        return;
    }
    if shell.stopped()
        || shell.is_busy()
        || !shell.field().active()
        || !shell.field().is_dom_focused()
        || shell.field().is_composing()
    {
        return;
    }
    let Some((kind, text, selection)) = shell.field().read_selection() else {
        return;
    };
    match selection {
        FieldSelection::Caret(cursor) => {
            shell.set_composer_selection(None);
            if !shell.active_text_and_cursor_matches(&text, cursor) {
                shell.run(Work::Input(InputEvent::Edit { text, cursor }));
            }
        }
        FieldSelection::Range(start, end) => {
            if kind == TextKind::Composer {
                shell.set_composer_selection(Some((start, end)));
            } else {
                shell.set_composer_selection(None);
            }
        }
    }
}
