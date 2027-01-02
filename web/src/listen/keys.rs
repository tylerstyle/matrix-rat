//! A key pressed anywhere on the page, and the browser's paste: whose it is (the app's, the text
//! field's, a window's over the app, the browser's), and what the app gets of it. What a key means
//! is in `crate::keys`.

use std::rc::Rc;

use matrix_rat_engine::engine::{InputEvent, ShellCommand};
use wasm_bindgen::JsCast;
use web_sys::{ClipboardEvent, Document, Element, HtmlElement, KeyboardEvent};

use crate::field::{FieldKeyAction, GestureFocus};
use crate::keys::{self, KeyDown, ReloadButtonKey};
use crate::listener::{NotAdded, on, with};
use crate::shell::{Shell, Work};
use crate::typing::Step;
use crate::{dom, files_dom};

pub(super) fn install(shell: &Rc<Shell>, document: &Document) -> Result<(), NotAdded> {
    on(document, "keydown", with(shell, keydown))?;
    on(document, "paste", with(shell, paste))
}

/// A key: to the app, with the browser's own action stopped, only when the engine binds
/// it in the current screen to an action not hidden in the browser.
fn keydown(shell: &Rc<Shell>, event: &KeyboardEvent) {
    // Once the app is closed or stopped, every key is the browser's again.
    if shell.stopped() {
        return;
    }
    shell.cancel_glide();
    let (key, code) = (event.key(), event.code());
    // The update prompt's Reload button, a real button in the top bar: Enter and Space
    // press it (the browser does, so the key must not be stopped or sent to the app),
    // and Escape lets go of it.
    let target = event.target();
    if let Some(el) = target
        .as_ref()
        .and_then(|target| target.dyn_ref::<Element>())
        && el.id() == "bar-reload"
    {
        match keys::reload_button_key(
            &key,
            event.ctrl_key() || shell.latch().ctrl.is_active(),
            event.alt_key() || shell.latch().alt.is_active(),
            event.meta_key(),
        ) {
            ReloadButtonKey::Activate => return,
            ReloadButtonKey::Blur => {
                if let Some(button) = el.dyn_ref::<HtmlElement>() {
                    let _ = button.blur();
                }
                shell.recover_field_focus();
                event.prevent_default();
                return;
            }
            ReloadButtonKey::Pass => {}
        }
    }
    let down = KeyDown {
        key: &key,
        code: &code,
        ctrl: event.ctrl_key(),
        alt: event.alt_key(),
        shift: event.shift_key(),
        meta: event.meta_key(),
        alt_graph: event.get_modifier_state("AltGraph"),
        composing: event.is_composing(),
        key_code: event.key_code(),
        repeat: event.repeat(),
    };
    // Before anybody takes the key: many that tell of a real keyboard go no further than that.
    if keys::only_on_a_real_keyboard(&down) && !shell.latch_active() {
        shell.real_key();
    }
    // While the video overlay is topmost, let the browser exit element fullscreen on Esc
    // first, trap Tab inside the overlay's visible controls, route keys bound by the
    // engine in video mode (Esc, q, F1, plus Save/Help/Palette under custom bindings),
    // let native `<video controls>` / overlay buttons keep Space, Enter, Arrow, etc., and
    // swallow scrolling keys on the bare overlay container.
    if shell.video_interactive() {
        let on_control = target.as_ref().is_some_and(|t| {
            shell
                .video()
                .is_some_and(|video| video.is_control_target(t))
        });
        let fullscreen = crate::video_dom::document_fullscreen_element().is_some();
        let ctrl = event.ctrl_key() || shell.latch().ctrl.is_active();
        let alt = event.alt_key() || shell.latch().alt.is_active();
        let meta = event.meta_key();
        if !ctrl
            && !alt
            && !meta
            && key == "Tab"
            && let Some(video) = shell.video()
        {
            video.note_tab_direction(event.shift_key());
        }
        let engine_bound = shell.peek_keydown(down).is_some_and(|k| shell.binds(k));
        match crate::video::route_key(&key, ctrl, alt, meta, on_control, fullscreen, engine_bound) {
            crate::video::KeyRoute::Native | crate::video::KeyRoute::ExitFullscreen => return,
            crate::video::KeyRoute::Swallow => {
                event.prevent_default();
                return;
            }
            crate::video::KeyRoute::Engine => {}
        }
    }
    if shell.emoji_interactive() {
        if target
            .as_ref()
            .is_some_and(|t| shell.emoji().is_some_and(|e| e.is_overlay_target(t)))
        {
            return;
        }
        if key == "Escape" {
            event.prevent_default();
            shell.run(Work::EmojiClose);
            return;
        }
        // Any other key is the browser's: Tab moves the focus back into `#emoji-overlay`.
        return;
    }
    // Keys in the native text field edit natively unless they mean more than
    // editing (Enter, Esc, Tab, Up/Down, PageUp/PageDown, F-keys, app Ctrl/Alt chords,
    // or any key with the key bar's Ctrl/Alt latch active).
    let in_field = target
        .as_ref()
        .is_some_and(|t| shell.field().is_field_target(t));
    if in_field && !shell.field().is_desktop() {
        let (action, had_bar_modifier) = shell.route_field_key(&down, dom::now_ms());
        let key = match action {
            FieldKeyAction::Engine(key) => key,
            FieldKeyAction::Submit => {
                // Return sends (the setting "Enter on phones"); the keyboard stays as it is.
                event.prevent_default();
                shell.run_gesture(
                    Work::Input(InputEvent::Shell(ShellCommand::Submit)),
                    GestureFocus::Preserve,
                );
                return;
            }
            FieldKeyAction::Ignore => {
                // Safari's confirming Enter immediately after compositionend: neither send
                // nor insert a stray newline.
                event.prevent_default();
                return;
            }
            FieldKeyAction::Native => return,
        };
        if !keys::accepts(key, shell.binds(key)) {
            if had_bar_modifier && !event.ctrl_key() && !event.alt_key() && !event.meta_key() {
                event.prevent_default();
            }
            return;
        }
        event.prevent_default();
        shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
        return;
    }
    if shell.field().is_desktop() {
        match shell.desktop_keydown(&down, in_field) {
            Step::Native => {}
            Step::Stop => event.prevent_default(),
            Step::Key(key) => {
                event.prevent_default();
                shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
            }
        }
        return;
    }
    let had_bar_modifier = shell.latch_active();
    let Some(key) = shell.apply_keydown(down) else {
        return;
    };
    if !keys::accepts(key, shell.binds(key)) {
        if had_bar_modifier && !event.ctrl_key() && !event.alt_key() && !event.meta_key() {
            event.prevent_default();
        }
        return;
    }
    event.prevent_default();
    shell.run_gesture(Work::Input(InputEvent::Key(key)), GestureFocus::KeyOrBar);
}

/// Pasted files and pictures go to `App::on_files_for`; otherwise pasted text becomes
/// `InputEvent::Paste(text)` while the grid takes keys and on a computer, or pastes natively
/// into a phone's `#field` when focused (and `input` carries the result to the engine as `InputEvent::Edit`).
fn paste(shell: &Rc<Shell>, event: &ClipboardEvent) {
    if shell.stopped() {
        return;
    }
    // (The browser's menu pastes without a key.)
    shell.cancel_glide();
    // Files and pictures first: copying a file in a desktop file manager can also put its
    // name or path in `text/plain`, which must not be pasted alongside the file.
    if files_dom::paste_files(shell, event) {
        return;
    }
    // On a computer the app pastes, as everywhere.
    if !shell.field().is_desktop()
        && event
            .target()
            .is_some_and(|target| shell.field().is_field_target(&target))
    {
        return;
    }
    let Some(data) = event.clipboard_data() else {
        return;
    };
    let Ok(text) = data.get_data("text/plain") else {
        return;
    };
    if text.is_empty() {
        return;
    }
    event.prevent_default();
    shell.run(Work::Input(InputEvent::Paste(text)));
}
