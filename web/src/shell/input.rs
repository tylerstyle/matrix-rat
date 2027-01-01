//! Keys, fingers and the page's own text field: which one a key goes to, the key bar for phones, an
//! input method that composes, scrolling that glides on. What the app does with it all is in the
//! engine; the field itself is `crate::field_dom`.

use super::{CellRect, Shell, Work};
use crate::field::{self, BeforeInputAction, FieldKeyAction, GestureFocus};
use crate::keybar::{self, BarKey, KeyBarMode, ModifierLatch};
use crate::keys::KeyDown;
use crate::typing::{self, Step, Wanted};
use crate::{bitmaps, dom, field_dom};
use matrix_rat_engine::engine::{App, InputEvent, KeyEvent, LineKind, TextKind, Touched};
use std::rc::Rc;

/// The rows of the grid that the message box takes at the least, its frame with them.
const MESSAGE_BOX_ROWS: f64 = 3.0;

impl Shell {
    pub(crate) fn field(&self) -> &field_dom::TextField {
        &self.field
    }

    /// What a finger comes down on at grid cell `(col, row)`. `None` while the app cannot say.
    pub(crate) fn touched_at(&self, col: u16, row: u16) -> Option<Touched> {
        let app = self.app.try_borrow().ok()?;
        Some(app.touched_at(col, row))
    }

    /// Whether grid cell `(col, row)` sits on a text input or the composer pane.
    pub(crate) fn is_text_hit(&self, col: u16, row: u16) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.is_text_hit(col, row))
    }

    /// Whether grid cell `(col, row)` sits on a `"Paste text"` button in a password or
    /// recovery modal.
    pub(crate) fn is_paste_text_hit(&self, col: u16, row: u16) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.is_paste_text_hit(col, row))
    }

    /// Whether the text target in focus holds exactly `text` (nothing is copied).
    pub(crate) fn active_text_matches(&self, text: &str) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.active_text_matches(text))
    }

    /// Whether the text target in focus holds exactly `text` with its caret at `cursor`
    /// (nothing is copied).
    pub(crate) fn active_text_and_cursor_matches(&self, text: &str, cursor: usize) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.active_text_and_cursor_matches(text, cursor))
    }

    /// Returns the grid key-bar button at `(col, row)`, if any.
    pub(crate) fn key_bar_hit(&self, col: u16, row: u16) -> Option<BarKey> {
        self.app
            .try_borrow()
            .ok()
            .and_then(|app| app.key_bar_hit(col, row))
    }

    /// Whether grid cell `(col, row)` sits on the phone Send block beside the message box.
    pub(crate) fn is_composer_send_hit(&self, col: u16, row: u16) -> bool {
        self.app
            .try_borrow()
            .is_ok_and(|app| app.is_composer_send_hit(col, row))
    }

    /// Pane bucket under `(column, row)` for resetting browser wheel fractional remainders
    /// when the pointer moves between panes or modals.
    pub(crate) fn scroll_pane_key(&self, column: u16, row: u16) -> u8 {
        self.app
            .try_borrow()
            .map_or(0, |app| app.scroll_pane_key(column, row))
    }

    /// Starts an inertia scroll glide from a touch swipe release velocity (`px/ms`).
    pub(crate) fn start_glide(
        self: &Rc<Self>,
        velocity_px_per_ms: f64,
        cell: (u16, u16),
        now_ms: f64,
    ) {
        if self.stopped() {
            return;
        }
        self.cancel_glide();
        let active = self.glide.try_borrow_mut().is_ok_and(|mut glide| {
            glide.start(velocity_px_per_ms, cell, now_ms);
            glide.is_active()
        });
        if active {
            self.schedule_frame();
        }
    }

    /// Cancels any active inertia glide immediately.
    pub(crate) fn cancel_glide(&self) {
        if let Ok(mut glide) = self.glide.try_borrow_mut() {
            glide.cancel();
        }
    }

    /// Updates engine key-bar visibility and `#field` presentation when the primary
    /// pointer coarseness changes (e.g. tablet docking/undocking a mouse).
    pub(crate) fn update_coarse_pointer(self: &Rc<Self>, coarse: bool) {
        if self.stopped() {
            return;
        }
        let mut modality = self.pointer_modality.get();
        modality.on_coarse_media_change(coarse);
        self.pointer_modality.set(modality);
        let bar_visible = self.keybar_mode.visible(coarse);
        let bar_changed = self.app.try_borrow_mut().is_ok_and(|mut app| {
            let before = app.key_bar_visible();
            app.set_coarse_pointer(coarse);
            app.set_key_bar(bar_visible);
            app.set_browser_animation_limit(bitmaps::browser_anim_file_limit(coarse));
            before != bar_visible
        });
        self.change_anims(|store| store.set_anim_limits(coarse));
        let was_overlay = self.field.is_overlay();
        let field_layout_changed = self
            .field
            .update_visibility(modality, self.keybar_mode == KeyBarMode::Never);
        self.sync_field(GestureFocus::None, true);
        self.sync_overlay_rect();
        if field_layout_changed {
            dom::dispatch_resize();
        } else if bar_changed || was_overlay != self.field.is_overlay() {
            self.ask_frame();
        }
    }

    /// The user tapped the page's own text field.
    pub(crate) fn field_tapped(&self) {
        if self.stopped() {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.field_tapped();
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    /// Updates hybrid-device pointer modality from `PointerEvent.pointerType` (`"touch"`
    /// vs `"mouse"`), immediately switching `#field` between `Overlay` and `Desktop` (or
    /// `Hidden` on a tablet, in `FieldMode::Auto`) without touching the grid key bar.
    pub(crate) fn observe_pointer_type(&self, pointer_type: &str) {
        if self.stopped() {
            return;
        }
        let mut modality = self.pointer_modality.get();
        if !modality.observe_pointer_type(pointer_type) {
            return;
        }
        self.pointer_modality.set(modality);
        let was_overlay = self.field.is_overlay();
        let field_layout_changed = self
            .field
            .update_visibility(modality, self.keybar_mode == KeyBarMode::Never);
        self.sync_field(GestureFocus::None, true);
        self.sync_overlay_rect();
        if field_layout_changed {
            dom::dispatch_resize();
        } else if was_overlay != self.field.is_overlay() {
            self.ask_frame();
        }
    }

    /// Re-positions `#field.mr-field-overlay` over the active text target's grid cells
    /// (relative to `body`, so it moves atomically with `--vv-top`/`--vv-left` and stays
    /// exact after viewport offset changes or resizes).
    pub(crate) fn sync_overlay_rect(&self) {
        if self.stopped() || !(self.field.is_overlay() || self.field.is_desktop()) {
            return;
        }
        let Some(cell_size) = self.cell_metrics.get() else {
            return;
        };
        let Ok(app) = self.app.try_borrow() else {
            return;
        };
        self.sync_overlay_rect_for(
            app.text_focus_rect(),
            cell_size,
            app.composer_first_row(),
            app.text_size(),
        );
    }

    pub(super) fn sync_overlay_rect_for(
        &self,
        focus_rect: Option<CellRect>,
        cell_size: (f32, f32),
        composer_first_row: usize,
        text_size: u8,
    ) {
        // On a computer the place matters for an input method's window only. It is measured when
        // the grid or the box has moved, not with every frame: that would lay the page out once
        // more for each key.
        let desktop = self.field.is_desktop();
        let place = (focus_rect, cell_size, self.cached_grid.get());
        if !(self.field.is_overlay() || desktop)
            || (desktop && self.field_place.replace(Some(place)) == Some(place))
        {
            return;
        }
        let Some(term) = dom::element("term") else {
            return;
        };
        let Some(body) = dom::document().and_then(|d| d.body()) else {
            return;
        };
        let tr = term.get_bounding_client_rect();
        let br = body.get_bounding_client_rect();
        let origin_x = tr.left() - br.left();
        let origin_y = tr.top() - br.top();
        let cw = f64::from(cell_size.0);
        let ch = f64::from(cell_size.1);
        let rect = match focus_rect {
            Some((x, y, w, h)) if w > 0 && h > 0 => (
                origin_x + f64::from(x) * cw,
                origin_y + f64::from(y) * ch,
                f64::from(w) * cw,
                f64::from(h) * ch,
            ),
            // For a moment of a turn the page can be too low for the message box. The field of a
            // phone keeps its size then, as it has the focus and the keyboard is there for it.
            _ if !desktop && tr.height() < MESSAGE_BOX_ROWS * ch && self.field.is_dom_focused() => {
                return;
            }
            _ => (
                origin_x,
                (tr.bottom() - br.top() - 1.0).max(origin_y),
                1.0,
                1.0,
            ),
        };
        self.field.sync_overlay_rect(rect);
        if !desktop && self.field.active_kind() == Some(TextKind::Composer) {
            let (_, _, inv_scale) = field::overlay_field_scale(text_size);
            let scroll_top =
                (composer_first_row as f64 * f64::from(cell_size.1) * inv_scale).round() as i32;
            self.field.sync_composer_scroll_top(scroll_top);
        }
    }

    fn set_latch(&self, latch: ModifierLatch) {
        let changed = self.app.try_borrow_mut().is_ok_and(|mut app| {
            let before = app.key_bar_latch();
            app.set_key_bar_latch(latch);
            before != latch
        });
        if changed {
            self.ask_frame();
        }
    }

    pub(crate) fn on_composition_start(&self) {
        if !self.stopped() {
            self.field.on_composition_start();
        }
    }

    pub(crate) fn on_composition_end(&self, now_ms: f64) -> u64 {
        self.field.on_composition_end(now_ms)
    }

    pub(crate) fn take_composition_reread(&self, generation: u64) -> bool {
        self.field.take_composition_reread(generation)
    }

    pub(crate) fn cancel_composition_state(&self) {
        self.field.cancel_composition_state();
    }

    /// Whether a real keyboard is there, by the keys seen so far and by what the page knows of
    /// the phone's own keyboard now. Without a visual viewport nothing is known of that, and it
    /// counts as closed.
    fn hardware_keyboard(&self) -> field::HardwareKeyboard {
        let mut keyboard = self.hardware_keyboard.get();
        if let Some(watch) = &self.viewport_watch {
            keyboard.follow(watch.keyboard());
        }
        keyboard
    }

    /// Routes a `keydown` inside `#field-text`, `#field-line`, or `#field-secret` using the active text
    /// kind, composition state, post-`compositionend` Enter guard, key-bar latch, effective
    /// pointer modality, and hardware-keyboard tracker. Returns `(action, had_bar_modifier)`.
    pub(crate) fn route_field_key(
        &self,
        down: &KeyDown<'_>,
        now_ms: f64,
    ) -> (FieldKeyAction, bool) {
        let mut latch = self.latch();
        let had_bar_modifier = latch.is_active();
        let kind = self
            .field
            .active_kind()
            .unwrap_or(TextKind::Line(LineKind::Identifier));
        let (completion_open, phone_enter_sends) =
            self.app.try_borrow().map_or((false, false), |app| {
                (app.completion_open(), app.phone_enter_sends())
            });
        let mut hw = self.hardware_keyboard();
        let action = field::route_field_key_guarded(
            down,
            &mut latch,
            kind,
            self.field.is_composing(),
            self.pointer_modality.get().effective_touch(),
            completion_open,
            &mut hw,
            phone_enter_sends,
            self.field.composition_guard(),
            now_ms,
        );
        self.field.guard_saw_key(down);
        self.hardware_keyboard.set(hw);
        self.set_latch(latch);
        (action, had_bar_modifier)
    }

    /// Handles a `beforeinput` event inside `#field-text`, `#field-line`, or `#field-secret`: joins
    /// the key bar's Ctrl/Alt latch and turns soft-keyboard line breaks into `Submit` on
    /// single-line / secret fields (or `Enter` to accept an open completion popup).
    /// Returns `(action, had_bar_modifier)`.
    pub(crate) fn handle_field_beforeinput(
        &self,
        input_type: &str,
        data: Option<&str>,
    ) -> (BeforeInputAction, bool) {
        let mut latch = self.latch();
        let had_bar_modifier = latch.is_active();
        let kind = self
            .field
            .active_kind()
            .unwrap_or(TextKind::Line(LineKind::Identifier));
        let (completion_open, phone_enter_sends) =
            self.app.try_borrow().map_or((false, false), |app| {
                (app.completion_open(), app.phone_enter_sends())
            });
        let phone = field::PhoneKeyboard {
            coarse_pointer: self.pointer_modality.get().effective_touch(),
            hardware_active: self.hardware_keyboard().is_active(),
            enter_sends: phone_enter_sends,
        };
        let action = field::beforeinput_action_for(
            input_type,
            data,
            &mut latch,
            kind,
            self.field.is_composing(),
            completion_open,
            phone,
        );
        self.set_latch(latch);
        (action, had_bar_modifier)
    }

    /// Mirrors `App::text_focus()` into `#field` without holding the `App` borrow while
    /// touching the DOM (since `.focus()` may fire synchronous DOM listeners). What the field
    /// holds is written anew, also in the middle of a composition, with `force_sync` and when
    /// it was typed for another place or went nowhere (`App::take_field_stale`, asked here for
    /// every caller).
    pub(super) fn sync_field(&self, gesture: GestureFocus, force_sync: bool) {
        if !self.field.active() && !self.field.has_secret_dirty() {
            return;
        }
        let (focus, stale, phone_enter_sends) =
            self.app
                .try_borrow_mut()
                .map_or((None, false, false), |mut app| {
                    let stale = app.take_field_stale();
                    (app.text_focus(), stale, app.phone_enter_sends())
                });
        let force_sync = force_sync || stale;
        if self.field.is_desktop() {
            let (covered, mac) = (self.video_interactive(), self.field.is_mac());
            let dead_key = self.field.typing().after_dead() || self.field.is_composing();
            let wanted = Wanted::new(focus.as_ref(), covered, mac, dead_key).takes_focus();
            self.field.sync_desktop(focus.as_ref(), wanted, force_sync);
            return;
        }
        let real = self.hardware_keyboard().in_use();
        self.field
            .sync(focus.as_ref(), gesture, force_sync, phone_enter_sends, real);
        // (What the field's own listeners do about its new focus comes after the work under way.)
        if let Ok(mut app) = self.app.try_borrow_mut() {
            field::field_synced(&mut app, self.field.is_dom_focused(), real);
        }
    }

    /// Gives the field on a computer the focus back when nothing on the page has it.
    pub(crate) fn recover_field_focus(&self) {
        if !self.stopped() && self.field.lost_focus() {
            self.sync_field(GestureFocus::None, false);
        }
    }

    /// What happens to a `keydown` on a computer ([`Typing::keydown`]); `in_field`: the field
    /// has it. The page has it where the field has not the focus. A plain dead key brings the
    /// focus there if text is typed here at all: some systems then still make the accent, and
    /// the others the letter.
    pub(crate) fn desktop_keydown(&self, down: &KeyDown<'_>, in_field: bool) -> Step {
        let mut in_field = in_field;
        let confirms = self.field.composition_guard().ignores(down, dom::now_ms());
        self.field.guard_saw_key(down);
        if confirms {
            return Step::Stop;
        }
        if !in_field && typing::is_plain_dead(down) {
            let covered = self.video_interactive();
            let focus = self.app.try_borrow().ok().and_then(|app| app.text_focus());
            if Wanted::new(focus.as_ref(), covered, self.field.is_mac(), true).takes_focus() {
                self.field.sync_desktop(focus.as_ref(), true, false);
                in_field = self.field.is_dom_focused();
            }
        }
        let (mut typing, mut latch) = (self.field.typing(), self.latch());
        let step = self.app.try_borrow().map_or(Step::Native, |app| {
            typing.keydown(down, in_field, self.field.is_mac(), &mut latch, &*app)
        });
        self.field.set_typing(typing);
        self.set_latch(latch);
        step
    }

    /// What the field on a computer holds now, as an edit of the app's text: the field may have
    /// only a part of that. `None` where it is no part of what the app has by now; the field is
    /// then written anew.
    pub(crate) fn desktop_edit(&self) -> Option<InputEvent> {
        let (value, caret) = self.field.read_value_and_cursor()?;
        let part = self.field.part();
        let (text, cursor) = if part.is_whole() {
            (value, caret)
        } else {
            let focus = self.app.try_borrow().ok()?.text_focus()?;
            part.put_back(focus.text(), &value, caret)?
        };
        Some(InputEvent::Edit { text, cursor })
    }

    /// The field takes on what the app has now; a composition in it goes on.
    pub(crate) fn follow_app(&self) {
        self.sync_field(GestureFocus::None, false);
    }

    /// Writes the field on a computer anew from the app.
    pub(crate) fn rewrite_field(&self) {
        self.sync_field(GestureFocus::None, true);
    }

    /// Whether the app handles `key` in its current screen (docs/developers/WEB-PHASE-2.md §2).
    pub(crate) fn binds(&self, key: KeyEvent) -> bool {
        self.app.try_borrow().is_ok_and(|app| app.binds(key))
    }

    /// Current `Ctrl`/`Alt` latch state of the grid key bar.
    pub(crate) fn latch(&self) -> ModifierLatch {
        self.app
            .try_borrow()
            .map(|app| app.key_bar_latch())
            .unwrap_or_default()
    }

    /// Whether either key-bar modifier is currently latched or locked.
    pub(crate) fn latch_active(&self) -> bool {
        self.latch().is_active()
    }

    /// Translates `down` with any active key-bar modifiers and consumes one-shot latches
    /// when a real key is produced.
    pub(crate) fn apply_keydown(&self, down: KeyDown<'_>) -> Option<KeyEvent> {
        let mut latch = self.latch();
        let key = keybar::apply_keydown(&mut latch, down);
        self.set_latch(latch);
        key
    }

    /// Translates `down` using the current key-bar latch without consuming one-shot
    /// latches (used to query [`Self::binds`] while routing keys on `#video-overlay`).
    pub(crate) fn peek_keydown(&self, down: KeyDown<'_>) -> Option<KeyEvent> {
        let mut latch = self.latch();
        keybar::apply_keydown(&mut latch, down)
    }

    /// Clears one-shot latches (`Latched -> Off`) while keeping locked modifiers.
    pub(crate) fn clear_latched(&self) -> bool {
        let mut latch = self.latch();
        let changed = latch.clear_latched();
        if changed {
            self.set_latch(latch);
        }
        changed
    }

    /// Handles a tap on one of the engine-drawn key bar's cells in `#term`.
    pub(crate) fn press_bar_key(self: &Rc<Self>, key: BarKey) {
        self.run_bar_key(key, App::press_bar_key);
    }

    /// An arrow of the key bar goes on, because it is held.
    pub(crate) fn repeat_bar_key(self: &Rc<Self>, key: BarKey) {
        self.run_bar_key(key, App::repeat_bar_key);
    }

    /// Does what `key` of the key bar stands for just now, as `pressed` says.
    fn run_bar_key(
        self: &Rc<Self>,
        key: BarKey,
        pressed: fn(&mut App, BarKey) -> Option<InputEvent>,
    ) {
        if self.stopped() {
            return;
        }
        let (event, dirty) = self.app.try_borrow_mut().map_or((None, false), |mut app| {
            (pressed(&mut app, key), app.take_dirty())
        });
        if dirty {
            self.ask_frame();
        }
        if let Some(event) = event {
            let gesture = if key == BarKey::Paste {
                GestureFocus::Preserve
            } else {
                GestureFocus::KeyOrBar
            };
            self.run_gesture(Work::Input(event), gesture);
        }
    }

    /// Handles a long-press (>= 450 ms) on `Ctrl` or `Alt` on the key bar: locks the
    /// modifier across keys and shows the one-time release hint toast.
    pub(crate) fn long_press_bar_key(&self, key: BarKey) {
        if self.stopped() {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.long_press_bar_key(key);
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    /// Mirrors a non-collapsed DOM selection (or clears it) into `App`'s composer.
    pub(crate) fn set_composer_selection(&self, range: Option<(usize, usize)>) {
        if self.stopped() {
            return;
        }
        if self.busy.get() {
            self.queue
                .borrow_mut()
                .push_back((Work::ComposerSelection(range), GestureFocus::None));
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.set_composer_selection(range);
            if app.take_dirty() {
                drop(app);
                self.ask_frame();
            }
        }
    }

    /// Clears active room-filter focus after the shell's native text control loses DOM
    /// focus, skipping queued work when the room filter is not currently active.
    pub(crate) fn clear_room_filter_active(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        if self
            .app
            .try_borrow()
            .is_ok_and(|app| !app.room_filter_active())
        {
            return;
        }
        self.run(Work::ClearRoomFilterActive);
    }

    /// The phone's text field has lost the focus: the app hears of it at once, as the next tap may
    /// come before the next beat. In the middle of work of ours (a control of the field gives the
    /// focus to another, a window takes it) nobody knows yet who has it in the end: the sync after
    /// that work says it.
    pub(crate) fn field_left(&self) {
        if self.stopped() || self.busy.get() {
            return;
        }
        if let Ok(mut app) = self.app.try_borrow_mut() {
            field::field_left(&mut app);
        }
    }

    /// Handles a tap on the phone Send block beside the message box: submits the composer
    /// when enabled while preserving soft-keyboard focus state (no blur if open, no
    /// unsolicited open if the timeline was focused).
    pub(crate) fn press_composer_send(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        if !self
            .app
            .try_borrow()
            .is_ok_and(|app| app.composer_send_available())
        {
            return;
        }
        self.clear_latched();
        self.run_gesture(
            Work::Input(InputEvent::Shell(
                matrix_rat_engine::engine::ShellCommand::SendComposer,
            )),
            GestureFocus::Preserve,
        );
    }
}
