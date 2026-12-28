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

use std::cell::Cell;

use matrix_rat_engine::engine::{SelectedText, TextFocus, TextKind, Zeroizing};
use wasm_bindgen::JsCast;
use web_sys::{
    Element, Event, EventTarget, HtmlButtonElement, HtmlElement, HtmlInputElement,
    HtmlTextAreaElement,
};

use crate::dom;
use crate::field::{
    self, CompositionGuard, FieldElement, FieldFocusPlan, FieldMode, FieldPresentation,
    FieldSelection, FieldTarget, GestureFocus, PendingCompositionRead, PointerModality,
    SyncedFieldSnapshot,
};
use crate::keys::KeyDown;
use crate::typing::{self, FieldPart, Holder, Typing};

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

/// A control of the field on a computer, whichever it is. That for a secret is written, but
/// never read: a password manager may have put one there, and nothing wipes a copy of it.
#[derive(Clone, Copy)]
enum Control<'a> {
    Area(&'a HtmlTextAreaElement),
    Input(&'a HtmlInputElement),
    Secret(&'a HtmlInputElement),
}

impl<'a> Control<'a> {
    fn html(self) -> &'a HtmlElement {
        match self {
            Self::Area(el) => el.as_ref(),
            Self::Input(el) | Self::Secret(el) => el.as_ref(),
        }
    }

    /// Whether `text` is what it holds; `None` where that is not to be read.
    fn holds(self, text: &str) -> Option<bool> {
        match self {
            Self::Area(el) => Some(el.value() == text),
            Self::Input(el) => Some(el.value() == text),
            Self::Secret(_) => None,
        }
    }

    /// Puts `text` there; the control for a secret is emptied.
    fn put(self, text: &str) {
        match self {
            Self::Area(el) => el.set_value(text),
            Self::Input(el) => el.set_value(text),
            Self::Secret(el) => el.set_value(""),
        }
    }

    /// The selection, in UTF-16 units.
    fn selection(self) -> Option<(u32, u32)> {
        let (start, end) = match self {
            Self::Area(el) => (el.selection_start(), el.selection_end()),
            Self::Input(el) | Self::Secret(el) => (el.selection_start(), el.selection_end()),
        };
        Some((start.ok()??, end.ok()??))
    }

    fn set_caret(self, at: u32) {
        let _ = match self {
            Self::Area(el) => el.set_selection_range(at, at),
            Self::Input(el) | Self::Secret(el) => el.set_selection_range(at, at),
        };
    }

    fn enable(self) {
        match self {
            Self::Area(el) => el.set_disabled(false),
            Self::Input(el) | Self::Secret(el) => el.set_disabled(false),
        }
        let _ = self.html().remove_attribute("hidden");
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
    fn set_desktop_attributes(&self, desktop: bool) {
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

    /// Forgets what a computer's field knows of the text and the keys it was for.
    fn forget_desktop(&self) {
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

fn neutralize_secret_el(el: &HtmlInputElement) {
    el.set_value("");
    if el.type_() != "text" {
        el.set_type("text");
    }
    for attr in [
        "placeholder",
        "aria-label",
        "inputmode",
        "enterkeyhint",
        "tabindex",
    ]
    .into_iter()
    .chain(typing::ATTRIBUTES_HERE_ONLY.map(|(name, _)| name))
    .chain(typing::SECRET_ATTRIBUTES.map(|(name, _)| name))
    {
        if el.has_attribute(attr) {
            let _ = el.remove_attribute(attr);
        }
    }
    set_attr_if_changed(el, "autocomplete", "off");
    set_attr_if_changed(el, "autocapitalize", "off");
    set_attr_if_changed(el, "autocorrect", "off");
    set_attr_if_changed(el, "spellcheck", "false");
    el.set_disabled(true);
    let _ = el.set_attribute("hidden", "");
}

fn set_attr_if_changed(el: &Element, name: &str, value: &str) {
    if el.get_attribute(name).as_deref() != Some(value) {
        let _ = el.set_attribute(name, value);
    }
}

fn set_or_remove_attr(el: &Element, name: &str, value: &str) {
    if value.is_empty() {
        if el.has_attribute(name) {
            let _ = el.remove_attribute(name);
        }
    } else {
        set_attr_if_changed(el, name, value);
    }
}

fn set_bool_marker_attr(el: &Element, name: &str, present: bool) {
    if present {
        if el.get_attribute(name).as_deref() != Some("") {
            let _ = el.set_attribute(name, "");
        }
    } else if el.has_attribute(name) {
        let _ = el.remove_attribute(name);
    }
}

/// Writes `text` into the `<textarea>` if it differs, and the caret only as
/// [`field::caret_for_value_sync`] allows (`may_set_caret`: the control has the focus and
/// keeps it).
fn sync_textarea_value(el: &HtmlTextAreaElement, text: &str, cursor: usize, may_set_caret: bool) {
    let current = el.value();
    let same = current == text;
    if !same {
        el.set_value(text);
    }
    // The selection of the same text is read only where the caret may move.
    let selection = if same && may_set_caret {
        (
            el.selection_start().ok().flatten(),
            el.selection_end().ok().flatten(),
        )
    } else {
        (None, None)
    };
    if let Some(pos) = field::caret_for_value_sync(may_set_caret, &current, selection, text, cursor)
    {
        let _ = el.set_selection_range(pos, pos);
    }
}

/// As [`sync_textarea_value`], for an `<input>` (`#field-line` or `#field-secret`).
fn sync_input_value(el: &HtmlInputElement, text: &str, cursor: usize, may_set_caret: bool) {
    let current = el.value();
    let same = current == text;
    if !same {
        el.set_value(text);
    }
    let selection = if same && may_set_caret {
        (
            el.selection_start().ok().flatten(),
            el.selection_end().ok().flatten(),
        )
    } else {
        (None, None)
    };
    if let Some(pos) = field::caret_for_value_sync(may_set_caret, &current, selection, text, cursor)
    {
        let _ = el.set_selection_range(pos, pos);
    }
}
