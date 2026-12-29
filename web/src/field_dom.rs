//! DOM side of the native HTML text field (`#field`, `#field-text`, `#field-line`,
//! `#field-secret`, `#field-send`) (docs/developers/WEB-PHASE-2.md §3).
//!
//! Mirrors `App::text_focus()` into a single mounted control inside `#field`:
//! `<textarea id="field-text">` (composer), `<input id="field-line">` (single-line
//! non-secret inputs), or `<input id="field-secret">` (passwords, passphrases, and
//! recovery keys). Inactive controls stay detached (and `#field-secret` is wiped and
//! neutralized before detaching) so WebKit never mistakes non-password inputs for a
//! login form. There are two elements with the id `field-secret`, of which at most one is
//! in the page: one for secrets shown as dots, and one that never was a password field, for
//! the recovery key, which a browser would else offer to save as a password. Never writes
//! back the shell's own `Edit` (which would break iOS autocorrect).

mod computer;
mod control;
mod phone;

use std::cell::Cell;

use control::{Control, neutralize_secret_el};
use matrix_rat_engine::engine::{SelectedText, TextKind, Zeroizing};
use wasm_bindgen::JsCast;
use web_sys::{
    Element, EventTarget, HtmlButtonElement, HtmlElement, HtmlInputElement, HtmlTextAreaElement,
};

use crate::dom;
use crate::field::{
    self, CompositionGuard, FieldElement, FieldMode, FieldPresentation, FieldSelection,
    FieldTarget, PendingCompositionRead, PointerModality, SyncedFieldSnapshot,
};
use crate::keys::KeyDown;
use crate::typing::{self, FieldPart, Typing};

/// Live DOM handles and state for the native text field (`Overlay` on phones and `Desktop` on
/// computers by default, or visible `Bar` with `mr.text_field=always`).
pub(crate) struct TextField {
    container: Element,
    textarea: HtmlTextAreaElement,
    line: HtmlInputElement,
    secret: HtmlInputElement,
    /// `#field-secret` for a secret shown as typed; never `type="password"`.
    shown_secret: HtmlInputElement,
    send: HtmlButtonElement,
    mode: FieldMode,
    presentation: Cell<FieldPresentation>,
    mounted: Cell<Option<FieldElement>>,
    composing: Cell<bool>,
    composition_guard: Cell<CompositionGuard>,
    pending_read: Cell<PendingCompositionRead>,
    last_target: Cell<Option<FieldTarget>>,
    active_kind: Cell<Option<TextKind>>,
    last_overlay_rect: Cell<Option<(f64, f64, f64, f64)>>,
    secret_dirty: Cell<bool>,
    cleared_when_none: Cell<bool>,
    last_synced: Cell<Option<SyncedFieldSnapshot>>,
    /// Whether this is a Mac.
    mac: bool,
    /// On a computer: which part of the app's text the control holds, and where its caret was
    /// put there (UTF-16 units).
    part: Cell<FieldPart>,
    placed: Cell<u32>,
    /// On a computer: whether the app takes text that the field is for, as of the last sync.
    wanted: Cell<bool>,
    /// On a computer: which keys were the field's.
    typing: Cell<Typing>,
}

/// Text selected in the field ([`TextField::selected`]): the bytes `start..end`, never none,
/// of all its `text`, which may be a password.
pub(crate) struct Selected {
    text: Zeroizing<String>,
    start: usize,
    end: usize,
}

impl Selected {
    pub(crate) fn as_text(&self) -> SelectedText<'_> {
        SelectedText {
            text: &self.text,
            start: self.start,
            end: self.end,
        }
    }
}

impl TextField {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let container = dom::element("field").ok_or("no #field")?;
        let textarea = dom::element("field-text")
            .ok_or("no #field-text")?
            .dyn_into::<HtmlTextAreaElement>()
            .map_err(|_| "#field-text is not a textarea")?;
        let line = dom::element("field-line")
            .ok_or("no #field-line")?
            .dyn_into::<HtmlInputElement>()
            .map_err(|_| "#field-line is not an input")?;
        let secret = dom::element("field-secret")
            .ok_or("no #field-secret")?
            .dyn_into::<HtmlInputElement>()
            .map_err(|_| "#field-secret is not an input")?;
        // Copied before the other one can have been a password field.
        let shown_secret = secret
            .clone_node()
            .ok()
            .and_then(|node| node.dyn_into::<HtmlInputElement>().ok())
            .ok_or("no copy of #field-secret")?;
        let send = dom::element("field-send")
            .ok_or("no #field-send")?
            .dyn_into::<HtmlButtonElement>()
            .map_err(|_| "#field-send is not a button")?;
        let mode = FieldMode::parse(dom::local_get(field::STORAGE_KEY).as_deref());
        let field = Self {
            container,
            textarea,
            line,
            secret,
            shown_secret,
            send,
            mode,
            presentation: Cell::new(FieldPresentation::Hidden),
            mounted: Cell::new(None),
            composing: Cell::new(false),
            composition_guard: Cell::new(CompositionGuard::new(dom::is_desktop_safari())),
            pending_read: Cell::new(PendingCompositionRead::default()),
            last_target: Cell::new(None),
            active_kind: Cell::new(None),
            last_overlay_rect: Cell::new(None),
            secret_dirty: Cell::new(false),
            cleared_when_none: Cell::new(false),
            last_synced: Cell::new(None),
            mac: dom::is_mac(),
            part: Cell::new(FieldPart::default()),
            placed: Cell::new(0),
            wanted: Cell::new(false),
            typing: Cell::new(Typing::default()),
        };
        // Detach all controls immediately so no inactive input (and especially no
        // `#field-secret`) sits in the DOM until needed.
        field.textarea.set_disabled(true);
        let _ = field.textarea.set_attribute("hidden", "");
        field.textarea.remove();
        field.line.set_disabled(true);
        let _ = field.line.set_attribute("hidden", "");
        field.line.remove();
        neutralize_secret_el(&field.secret);
        field.secret.remove();
        neutralize_secret_el(&field.shown_secret);
        Ok(field)
    }

    pub(crate) fn textarea(&self) -> &HtmlTextAreaElement {
        &self.textarea
    }

    pub(crate) fn line(&self) -> &HtmlInputElement {
        &self.line
    }

    /// Both `#field-secret` controls: the one shown as dots, and the one shown as typed.
    pub(crate) fn secrets(&self) -> [&HtmlInputElement; 2] {
        [&self.secret, &self.shown_secret]
    }

    /// The `#field-secret` that `element` names.
    fn secret_el(&self, element: FieldElement) -> &HtmlInputElement {
        if element == FieldElement::ShownSecretInput {
            &self.shown_secret
        } else {
            &self.secret
        }
    }

    pub(crate) fn send_button(&self) -> &HtmlButtonElement {
        &self.send
    }

    pub(crate) fn active(&self) -> bool {
        self.presentation.get().is_active()
    }

    pub(crate) fn has_secret_dirty(&self) -> bool {
        self.secret_dirty.get()
    }

    /// Invalidates cached sync snapshots after external DOM mutations (user typing/pasting
    /// into the control, visibility changes, or composition boundaries).
    pub(crate) fn note_dom_changed(&self) {
        self.last_synced.set(None);
        self.cleared_when_none.set(false);
    }

    pub(crate) fn is_overlay(&self) -> bool {
        self.presentation.get() == FieldPresentation::Overlay
    }

    /// Whether the field is a computer's ([`crate::typing`]).
    pub(crate) fn is_desktop(&self) -> bool {
        self.presentation.get() == FieldPresentation::Desktop
    }

    pub(crate) fn is_mac(&self) -> bool {
        self.mac
    }

    pub(crate) fn is_composing(&self) -> bool {
        self.composing.get()
    }

    pub(crate) fn composition_guard(&self) -> CompositionGuard {
        self.composition_guard.get()
    }

    /// A `keydown` in the field, after [`CompositionGuard::ignores`] was asked about it.
    pub(crate) fn guard_saw_key(&self, down: &KeyDown<'_>) {
        if self.is_desktop() && typing::says_no_composition(down) {
            self.composing.set(false);
        }
        let mut guard = self.composition_guard.get();
        guard.on_key(down);
        self.composition_guard.set(guard);
    }

    pub(crate) fn on_composition_start(&self) {
        self.composing.set(true);
        self.note_dom_changed();
        let mut guard = self.composition_guard.get();
        guard.on_composition_start();
        self.composition_guard.set(guard);
        let mut pending = self.pending_read.get();
        pending.cancel();
        self.pending_read.set(pending);
    }

    pub(crate) fn on_composition_end(&self, now_ms: f64) -> u64 {
        self.composing.set(false);
        self.note_dom_changed();
        let mut guard = self.composition_guard.get();
        guard.on_composition_end(now_ms);
        self.composition_guard.set(guard);
        let mut pending = self.pending_read.get();
        let generation = pending.arm();
        self.pending_read.set(pending);
        generation
    }

    pub(crate) fn take_composition_reread(&self, generation: u64) -> bool {
        let mut pending = self.pending_read.get();
        let taken = pending.take_if_armed(generation);
        self.pending_read.set(pending);
        taken
    }

    pub(crate) fn cancel_composition_state(&self) {
        let mut guard = self.composition_guard.get();
        guard.clear();
        self.composition_guard.set(guard);
        let mut pending = self.pending_read.get();
        pending.cancel();
        self.pending_read.set(pending);
    }

    pub(crate) fn active_kind(&self) -> Option<TextKind> {
        self.active_kind.get()
    }

    /// Updates `#field`'s presentation (`Hidden`, `Overlay`, `Desktop`, or visible `Bar`) for
    /// `modality` and `keybar_suppressed` (`mr.keybar=never`). Returns `true` when `#field`
    /// entered or left flex layout height (caller should dispatch `window` `resize`).
    pub(crate) fn update_visibility(
        &self,
        modality: PointerModality,
        keybar_suppressed: bool,
    ) -> bool {
        let prev = self.presentation.get();
        let next = self
            .mode
            .presentation_for_modality(modality, keybar_suppressed);
        self.presentation.set(next);
        self.note_dom_changed();
        let classes = self.container.class_list();
        let desktop = |of| of == FieldPresentation::Desktop;
        if desktop(prev) != desktop(next) {
            // Each begins with no control in the page and nothing focused.
            self.leave_controls();
            let _ = classes.toggle_with_force(dom::DESKTOP_FIELD, desktop(next));
            self.set_desktop_attributes(desktop(next));
        }
        match next {
            FieldPresentation::Hidden => {
                self.last_target.set(None);
                self.active_kind.set(None);
                self.cancel_composition_state();
                self.send.set_disabled(true);
                self.detach_inactive(None);
                self.blur_active();
                let _ = classes.remove_1("mr-field-overlay");
                let _ = classes.remove_1("mr-field-focused");
                let _ = classes.remove_2("mr-field-line", "mr-field-row");
                let _ = self.container.set_attribute("hidden", "");
            }
            FieldPresentation::Overlay => {
                let _ = self.container.remove_attribute("hidden");
                let _ = classes.add_1("mr-field-overlay");
                if self.is_dom_focused() {
                    let _ = classes.add_1("mr-field-focused");
                } else {
                    let _ = classes.remove_1("mr-field-focused");
                }
            }
            FieldPresentation::Desktop => {
                let _ = self.container.remove_attribute("hidden");
                let _ = classes.add_1("mr-field-overlay");
                // No click is for the field, not even after a touch that was.
                let _ = classes.remove_1("mr-field-focused");
            }
            FieldPresentation::Bar => {
                let _ = classes.remove_1("mr-field-overlay");
                let _ = classes.remove_1("mr-field-focused");
                let _ = self.container.remove_attribute("hidden");
            }
        }
        prev.takes_layout_height() != next.takes_layout_height()
    }

    /// Toggles `pointer-events` on the invisible phone overlay when `#field-text`,
    /// `#field-line`, or `#field-secret` gains or loses DOM focus so native long-press
    /// Paste works while focused and taps hit `#term` when unfocused.
    pub(crate) fn set_overlay_focused(&self, focused: bool) {
        let classes = self.container.class_list();
        if focused && self.is_overlay() {
            let _ = classes.add_1("mr-field-focused");
        } else {
            let _ = classes.remove_1("mr-field-focused");
        }
    }

    /// Moves the invisible phone overlay (`--mr-field-*`) over the focused text's grid
    /// cells (no-op in `Hidden` or `Bar` mode or when unchanged).
    pub(crate) fn sync_overlay_rect(&self, rect: (f64, f64, f64, f64)) {
        let laid_over = self.is_overlay() || self.is_desktop();
        if !laid_over || self.last_overlay_rect.get() == Some(rect) {
            return;
        }
        self.last_overlay_rect.set(Some(rect));
        dom::apply_field_rect(rect.0, rect.1, rect.2, rect.3);
    }

    /// Keeps `#field-text.scrollTop` synchronized with the engine's `composer_view.first_row`
    /// in `Overlay` mode so taps on scrolled multi-line drafts land on the visible row.
    pub(crate) fn sync_composer_scroll_top(&self, scroll_top: i32) {
        if !self.is_overlay() && !self.is_desktop() {
            return;
        }
        if self.textarea.scroll_top() != scroll_top {
            self.textarea.set_scroll_top(scroll_top);
        }
    }

    /// Whether `target` is `#field-text`, `#field-line`, or `#field-secret`.
    pub(crate) fn is_field_target(&self, target: &EventTarget) -> bool {
        target.dyn_ref::<Element>().is_some_and(|el| {
            matches!(
                el.id().as_str(),
                "field-text" | "field-line" | "field-secret"
            )
        })
    }

    /// Whether `#field-text`, `#field-line`, or `#field-secret` currently has DOM focus.
    pub(crate) fn is_dom_focused(&self) -> bool {
        self.focused_control().is_some()
    }

    /// Which of the field's controls has the DOM focus, if one has.
    fn focused_control(&self) -> Option<FieldElement> {
        let active = dom::document().and_then(|doc| doc.active_element())?;
        match active.id().as_str() {
            "field-text" => Some(FieldElement::TextArea),
            "field-line" => Some(FieldElement::LineInput),
            "field-secret" => Some(FieldElement::for_secret(
                active.dyn_ref::<HtmlInputElement>() != Some(&self.shown_secret),
            )),
            _ => None,
        }
    }

    /// Reads the current value and UTF-8 grapheme-boundary caret offset from whichever
    /// field control is active. A computer's field for a secret is never read.
    pub(crate) fn read_value_and_cursor(&self) -> Option<(String, usize)> {
        if !self.active() || (self.is_desktop() && self.is_for_secret()) {
            return None;
        }
        let kind = self.active_kind.get()?;
        let (value, sel) = match kind {
            TextKind::Secret { masked, .. } => {
                let secret = self.secret_el(FieldElement::for_secret(masked));
                let value = secret.value();
                let sel = secret
                    .selection_start()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| field::byte_to_utf16(&value, value.len()));
                (value, sel)
            }
            TextKind::Line(_) => {
                let value = self.line.value();
                let sel = self
                    .line
                    .selection_start()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| field::byte_to_utf16(&value, value.len()));
                (value, sel)
            }
            TextKind::Composer => {
                let value = self.textarea.value();
                let sel = self
                    .textarea
                    .selection_start()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| field::byte_to_utf16(&value, value.len()));
                (value, sel)
            }
        };
        let cursor = field::utf16_to_byte(&value, sel);
        Some((value, cursor))
    }

    /// Reads the active field's kind, current value, and grapheme-aligned selection
    /// (collapsed caret or non-empty byte range). A computer's field for a secret is never read.
    pub(crate) fn read_selection(&self) -> Option<(TextKind, String, FieldSelection)> {
        if !self.active() || (self.is_desktop() && self.is_for_secret()) {
            return None;
        }
        let kind = self.active_kind.get()?;
        let (value, start, end) = match kind {
            TextKind::Secret { masked, .. } => {
                let secret = self.secret_el(FieldElement::for_secret(masked));
                (
                    secret.value(),
                    secret.selection_start().ok().flatten(),
                    secret.selection_end().ok().flatten(),
                )
            }
            TextKind::Line(_) => (
                self.line.value(),
                self.line.selection_start().ok().flatten(),
                self.line.selection_end().ok().flatten(),
            ),
            TextKind::Composer => (
                self.textarea.value(),
                self.textarea.selection_start().ok().flatten(),
                self.textarea.selection_end().ok().flatten(),
            ),
        };
        let selection = field::field_selection_state(&value, start, end)?;
        Some((kind, value, selection))
    }

    /// What is selected in a phone's field while it has the focus: a field without it keeps
    /// its range, but nothing shows it. None within a composition, and none on a computer,
    /// whose field has only a caret.
    pub(crate) fn selected(&self) -> Option<Selected> {
        if self.is_desktop() || self.is_composing() || !self.is_dom_focused() {
            return None;
        }
        let (_, text, selection) = self.read_selection()?;
        let text = Zeroizing::new(text);
        match selection {
            FieldSelection::Range(start, end) => Some(Selected { text, start, end }),
            FieldSelection::Caret(_) => None,
        }
    }

    /// Puts the caret of the control that has the focus where byte `at` of the app's `text` is,
    /// also over a selected range. (Another text there is for the next sync to write, with its
    /// caret.)
    pub(crate) fn put_caret(&self, text: &str, at: usize) {
        let at = field::byte_to_utf16(text, at);
        match self.focused_control() {
            Some(FieldElement::TextArea) => Control::Area(&self.textarea).set_caret(at),
            Some(FieldElement::LineInput) => Control::Input(&self.line).set_caret(at),
            Some(secret @ (FieldElement::SecretInput | FieldElement::ShownSecretInput)) => {
                Control::Secret(self.secret_el(secret)).set_caret(at);
            }
            None => {}
        }
    }

    /// Attaches `next` before `#field-send` without detaching any currently mounted
    /// control yet, and leaves `self.mounted` pointing at the previous control until
    /// [`Self::detach_inactive`] finishes the swap in the same synchronous call.
    fn attach_control(&self, next: FieldElement) {
        let plan = field::mount_transition(self.mounted.get(), Some(next));
        if let Some(active) = plan.attach {
            let node: &Element = match active {
                FieldElement::TextArea => self.textarea.as_ref(),
                FieldElement::LineInput => self.line.as_ref(),
                FieldElement::SecretInput | FieldElement::ShownSecretInput => {
                    self.secret_el(active).as_ref()
                }
            };
            if node.parent_element().as_ref() != Some(&self.container) {
                let _ = self.container.insert_before(node, Some(self.send.as_ref()));
            }
        }
    }

    /// Wipes/neutralizes `#field-secret` (when leaving it or when `secret_dirty` is set
    /// for a non-secret target), detaches every control except `next`, and updates
    /// `self.mounted` so at most one control remains mounted when `sync` returns.
    fn detach_inactive(&self, next: Option<FieldElement>) {
        let prev = self.mounted.get();
        let plan = field::mount_transition(prev, next);

        if plan.detach_textarea {
            if !self.textarea.value().is_empty() {
                self.textarea.set_value("");
            }
            self.textarea.set_disabled(true);
            let _ = self.textarea.set_attribute("hidden", "");
            if self.textarea.parent_node().is_some() {
                self.textarea.remove();
            }
        }
        if plan.detach_line {
            if !self.line.value().is_empty() {
                self.line.set_value("");
            }
            self.line.set_disabled(true);
            let _ = self.line.set_attribute("hidden", "");
            if self.line.parent_node().is_some() {
                self.line.remove();
            }
        }
        let to_secret = next.is_some_and(FieldElement::is_secret);
        for element in [FieldElement::SecretInput, FieldElement::ShownSecretInput] {
            let secret = self.secret_el(element);
            let leaving = plan.leave_secret == Some(element);
            if leaving || (!to_secret && self.secret_dirty.get()) {
                neutralize_secret_el(secret);
            }
            if leaving && secret.parent_node().is_some() {
                secret.remove();
            }
        }
        if !to_secret {
            self.secret_dirty.set(false);
        }
        self.mounted.set(next);
    }

    /// Takes every control out of the page and the focus from it.
    fn leave_controls(&self) {
        self.composing.set(false);
        self.forget_desktop();
        self.cancel_composition_state();
        self.last_target.set(None);
        self.active_kind.set(None);
        self.blur_active();
        self.detach_inactive(None);
        let _ = self
            .container
            .class_list()
            .remove_2("mr-field-line", "mr-field-row");
    }

    /// Wipes any secret value, neutralizes and detaches inactive controls, disables
    /// controls, and blurs on `Shell::stop`.
    pub(crate) fn clear_on_stop(&self) {
        self.composing.set(false);
        self.forget_desktop();
        self.note_dom_changed();
        self.cancel_composition_state();
        self.send.set_disabled(true);
        self.detach_inactive(None);
        self.blur_active();
        self.set_overlay_focused(false);
        let classes = self.container.class_list();
        let _ = classes.remove_2("mr-field-line", "mr-field-row");
    }

    pub(crate) fn wipe_secret(&self) {
        if !self.secret_dirty.get() {
            return;
        }
        for secret in self.secrets() {
            secret.set_value("");
        }
        self.secret_dirty.set(false);
    }

    fn blur_active(&self) {
        if let Some(el) = dom::document()
            .and_then(|doc| doc.active_element())
            .filter(|el| {
                matches!(
                    el.id().as_str(),
                    "field-text" | "field-line" | "field-secret"
                )
            })
            && let Some(html) = el.dyn_ref::<HtmlElement>()
        {
            let _ = html.blur();
        }
    }
}
