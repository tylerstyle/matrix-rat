//! Where every input comes in (`App::on_event`), and what keys and pasted text do: which pane has
//! the focus, whether a key is text or a command, and what Esc steps back from. A key that is
//! bound becomes an `Action`, which `App::perform` carries out. Clicks and the wheel are in
//! `mouse.rs`, keys in a window in `popups.rs`, the bindings in `keymap.rs`.

use std::time::Duration;

use super::mouse::ScrollAmount;
use super::{App, lists, typed};
use crate::action::{Action, Pane};
use crate::app::composer::ComposeMode;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::keymap::{self, Context};
use crate::lineedit::{EditKeys, EditOutcome};
use crate::matrix::MatrixCmd;
use crate::modal::Modal;
use crate::time::Instant;

/// Where a key came from, for the one step that tells them apart (`App::on_key_from`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyFrom {
    /// A keyboard, or a key the shell passes on as one.
    Keys,
    /// The key bar's `↵` with no `Ctrl` or `Alt` on
    /// ([`crate::input::ShellCommand::Enter`]).
    BarEnter,
}

impl App {
    pub(super) fn set_focus(&mut self, pane: Pane) {
        self.sidebar.filter_active = false;
        self.sidebar.filter_opened = false;
        if self.chat_closed {
            // No chat is open: there are no messages and no composer to go to, and
            // the list's cursor stays where the user has it.
            self.focus = Pane::Sidebar;
            if self.composer.set_selection(None) {
                self.dirty = true;
            }
            self.timeline.selected = None;
            self.sidebar.reveal_cursor = true;
            self.sync_completion();
            return;
        }
        self.focus = pane;
        if pane != Pane::Composer && self.composer.set_selection(None) {
            self.dirty = true;
        }
        match pane {
            Pane::Timeline => {
                // While reading older messages, focusing the pane (a click on empty
                // space, Tab) must not pull the view back to the newest message.
                if self.timeline.scroll == 0 {
                    if self.timeline.selected.is_none() {
                        self.timeline.selected = self.find_selectable(usize::MAX, false);
                    }
                    self.timeline.reveal_selected = true;
                }
            }
            Pane::Sidebar => {
                self.timeline.selected = None;
                let open = self.open_index();
                if let Some(at) = self.visible_rooms().iter().position(|i| Some(*i) == open) {
                    self.sidebar.cursor = at;
                }
                self.sidebar.reveal_cursor = true;
            }
            Pane::Composer => self.timeline.selected = None,
        }
        self.sync_completion();
    }

    /// Esc: undo the most recent "mode" first, then head back to the composer; from
    /// there, with nothing left to cancel and no thread open, the chat closes (the
    /// `esc_closes_chat` setting).
    pub(super) fn back(&mut self) {
        if self.help_open {
            self.help_open = false;
        } else if self.audio_loading() {
            // A sound's download is given up first: it is what is under way.
            self.stop_audio();
        } else if self.focus == Pane::Timeline && self.stop_selected_note() {
            // So is the program that runs for the selected message.
        } else if self.focus == Pane::Sidebar
            && (!self.sidebar.filter.is_empty()
                || self.sidebar.unread_only
                || self.sidebar.people_only)
        {
            self.sidebar.filter.clear();
            self.sidebar.filter_opened = false;
            self.sidebar.unread_only = false;
            self.sidebar.people_only = false;
            self.sidebar.cursor = 0;
            self.sidebar.reveal_cursor = true;
        } else if self.chat_closed {
            // Nothing is left to step back from: the room list is all there is.
            self.sidebar.filter_opened = false;
        } else if self.focus != Pane::Composer {
            self.set_focus(Pane::Composer);
        } else if self.compose_mode != ComposeMode::Normal {
            self.cancel_compose();
        } else if self.restore_aside_draft_on_cancel() {
            // Gives up the carried slash command and brings the saved draft back.
        } else if self.thread_open() {
            self.close_thread();
        } else if self.esc_closes_chat {
            self.close_chat();
        }
    }

    pub fn on_event(&mut self, event: InputEvent) {
        self.check_question();
        if let InputEvent::Mouse(mouse) = &event
            && self.is_second_click(mouse)
        {
            return;
        }
        let is_bar_tap = self.is_bar_tap(&event);
        let input = self.input_kind(&event);
        if self.drops_typed(input) {
            return self.wipe_typed(event);
        }
        let along = self.along(&event);
        if along == typed::Along::Nowhere {
            return;
        }
        let before = self.keys_place();
        self.look_at_unseen_draft(input);
        self.look_at_files_back(input);
        self.look_at_edit_back(input);
        self.show_open_field(&event);
        self.typing_from = Some(self.composer_mark());
        self.first_room_used(&event);
        self.asking.by_held_key =
            matches!(&event, InputEvent::Key(key) if key.kind == KeyEventKind::Repeat);
        self.asking.stays = false;
        match event {
            _ if along == typed::Along::NewLine => {
                self.perform(Action::Newline);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Key(key) if key.kind != KeyEventKind::Release => {
                if !is_bar_tap {
                    self.key_between_clicks();
                }
                self.on_key(key);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Mouse(mouse) => {
                self.take_mouse(mouse);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Scroll { column, row, lines } => {
                self.scroll_at(column, row, ScrollAmount::Lines(lines));
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Paste(mut text) => {
                self.enter_let_go();
                // A secret is taken as it is; everything else goes the usual way.
                if !self.paste_secret(&text) {
                    self.on_paste(&text);
                }
                // It may have been a password.
                zeroize::Zeroize::zeroize(&mut text);
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Edit { mut text, cursor } => {
                // Typed into the shell's own field: what typing runs after runs only
                // if the draft changed (no typing notice for a moved caret).
                if self.on_edit(&text, cursor) {
                    self.drafts.edited_now();
                    self.update_typing();
                    self.note_draft();
                }
                // It may have been a password.
                zeroize::Zeroize::zeroize(&mut text);
            }
            InputEvent::Shell(command) => {
                // (The Enter of an on-screen keyboard, which sends a slash command.)
                let enter = command == crate::input::ShellCommand::Submit;
                let place = self.enter_place();
                self.on_shell(command);
                if enter {
                    self.note_enter(place);
                }
                self.update_typing();
                self.note_draft();
            }
            InputEvent::Resize(..) => {
                // A resized terminal may have dropped kitty pictures it was sent.
                // Half-block grids live in memory and stay valid whenever a picture's
                // cell dimensions did not change (e.g. a phone keyboard changing height).
                if self.images.is_kitty() {
                    self.images.forget_encoded();
                }
                self.dirty = true;
            }
            InputEvent::FocusGained => {
                // Back after a while: a sync that stalled meanwhile is seen to now, not
                // after the worker's watchdog. The browser has its own (page shown again,
                // back online).
                if self
                    .focus_lost_at
                    .take()
                    .is_some_and(|at| at.elapsed() >= AWAY_NUDGE)
                    && !self.platform.is_browser()
                    && !self.logged_out
                    && self.worker_live()
                {
                    self.send_matrix(MatrixCmd::NudgeSyncAfterFocus);
                }
                self.window_focused = true;
                self.found.focus_reports = true;
                if let Some(room_id) = self.open_room_at_main_bottom().map(str::to_owned) {
                    self.clear_room_notice_cooldown(&room_id);
                }
                self.dirty = true;
            }
            InputEvent::FocusLost => {
                // Terminal: nobody watches the microphone from another window.
                // Browser: a plain `blur` fires while the microphone permission prompt
                // takes focus (dropping the first take); the web shell stops recordings
                // on `visibilitychange` -> hidden instead.
                if !self.platform.is_browser() {
                    self.stop_recording();
                }
                self.window_focused = false;
                self.focus_lost_at.get_or_insert_with(Instant::now);
                self.found.focus_reports = true;
                if self.composer.set_selection(None) {
                    self.dirty = true;
                }
                // Nobody watches what plays either: it is told to stop with the next draw.
                #[cfg(any(not(target_family = "wasm"), test))]
                if self.images.in_motion() {
                    self.dirty = true;
                }
            }
            // A key coming up: only presses (and their repeats) count.
            InputEvent::Key(_) => {}
        }
        self.asking.by_held_key = false;
        // A window or the help that was over the gallery's viewer or video, gone
        // meanwhile, closed: the gallery shows again.
        self.gallery_back();
        self.resume_timeline_viewer();
        self.prune_pending_pastes();
        // A replaced room kept in the list while it was open goes once another room is
        // open, however that came about (the list, the rooms bar, a key, the palette, a
        // command). Here, after the input is done with, not where a room is opened: what
        // opened it may still look rooms up by their place in the list.
        self.hide_left_replaced();
        self.typing_from = None;
        self.input_done(input, &before);
    }

    /// Whether what is typed goes into the message box: it has the focus, and nothing is over
    /// it (a popup, the help, the picture viewer or a video, which leave the focus there).
    pub(crate) fn typing_in_composer(&self) -> bool {
        self.focus == Pane::Composer
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
    }

    /// Mirrors a non-collapsed DOM text selection (or clears it) in the focused composer
    /// without moving the engine's caret.
    pub fn set_composer_selection(&mut self, range: Option<(usize, usize)>) {
        let next = range.filter(|_| self.typing_in_composer());
        if self.composer.set_selection(next) {
            self.dirty = true;
        }
    }

    /// Whose keys count where the focus is.
    pub(super) fn focus_context(&self) -> Context {
        match self.focus {
            Pane::Sidebar => Context::Sidebar,
            Pane::Timeline => Context::Timeline,
            Pane::Composer => Context::Composer,
        }
    }

    /// What `key` is bound to where the focus is, if to anything. A letter or another character
    /// is text while the room list's filter is typed into, as it always is in the message box.
    pub(super) fn bound_key(&self, key: KeyEvent) -> Option<Action> {
        let (code, mods) = keymap::normalize(key);
        let character = mods.is_empty() && matches!(code, KeyCode::Char(_));
        if character && self.focus == Pane::Sidebar && self.sidebar.typing_in_filter() {
            return None;
        }
        self.keymap.lookup(self.focus_context(), key)
    }

    /// Whether this key has a meaning in the current screen on [`self.platform`], so the
    /// browser shell should call `preventDefault` and hand it to [`Self::on_event`]
    /// instead of leaving it to the browser (docs/developers/WEB-PHASE-2.md §2, "Keys and mouse").
    ///
    /// Actions hidden on [`self.platform`] (such as `SearchEverywhere` on `Ctrl-G`,
    /// `Quit` on `Ctrl-Q`, `Suspend` on `Ctrl-Z` in the browser) return `false`.
    pub fn binds(&self, key: KeyEvent) -> bool {
        let (code, mods) = keymap::normalize(key);
        if self.is_keybinds_capturing() {
            return true;
        }
        if (self.modal.is_some()
            || self.help_open
            || self.images.viewer_open()
            || self.video_open())
            && self
                .keymap
                .lookup_popup_global(code, mods)
                .is_some_and(|a| a.available_on(self.platform))
        {
            return true;
        }
        if let Some(modal) = &self.modal {
            // The other chords with an arrow or the like are the browser's.
            let moves = matches!(code, KeyCode::Char(_)) && self.list_move(key).is_some();
            if moves || self.closes_again(key) {
                return true;
            }
            let modal_chord = match modal {
                Modal::RoomInfo(info) => {
                    lists::on_first_page(info)
                        && mods == KeyModifiers::ALT
                        && matches!(code, KeyCode::Char('i' | 'b' | 'r'))
                }
                Modal::Search(_) => self.find_bar_way_out(code, mods).is_some(),
                Modal::PollForm(_) => (code, mods) == (KeyCode::Delete, KeyModifiers::CONTROL),
                Modal::Emoji(_) => {
                    mods == KeyModifiers::ALT && matches!(code, KeyCode::Left | KeyCode::Right)
                }
                Modal::Settings(_)
                | Modal::Keybinds(_)
                | Modal::Palette(_)
                | Modal::QuickReact(_)
                | Modal::GlobalSearch(_)
                | Modal::Threads(_)
                | Modal::Keywords(_)
                | Modal::Stickers(_)
                | Modal::Gallery(_)
                | Modal::IgnoredUsers(_)
                | Modal::Menu(_)
                | Modal::Login(_)
                | Modal::Recovery(_)
                | Modal::Verify(_)
                | Modal::New(_)
                | Modal::UserInfo(_)
                | Modal::OwnProfile(_)
                | Modal::Report(_)
                | Modal::Pinned(_)
                | Modal::ReasonConfirm(_)
                | Modal::Sessions(_)
                | Modal::Keys(_)
                | Modal::PollVote(_)
                | Modal::Details(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Saved(_)
                | Modal::Collect(_)
                | Modal::Toast(_) => false,
            };
            if modal_chord {
                return true;
            }
            // Check chord first and use `has_text_focus` (borrows without copying secrets).
            if Self::is_line_edit_chord(code, mods) && self.has_text_focus() {
                return true;
            }
            return Self::is_plain_app_key(code, mods);
        }
        if self.help_open {
            return self.closes_again(key) || Self::is_plain_app_key(code, mods);
        }
        if self.video_open() {
            return matches!(
                (code, mods),
                (KeyCode::Esc | KeyCode::Char('q'), KeyModifiers::NONE)
            ) || self.keymap.lookup(Context::Timeline, key).is_some_and(|a| {
                matches!(a, Action::Save | Action::ToggleHelp | Action::OpenPalette)
                    && a.available_on(self.platform)
            });
        }
        if self.images.viewer_open() {
            return self.viewer_action(key).is_some() || Self::is_plain_app_key(code, mods);
        }
        // Ctrl-C clears a non-empty draft (or reply/edit mode / waiting attachments),
        // and on the terminal shows a quit hint when the draft is empty.
        if (code, mods) == (KeyCode::Char('c'), KeyModifiers::CONTROL) {
            return !self.composer.is_empty()
                || self.compose_mode != ComposeMode::Normal
                || !self.attachments().is_empty()
                || Action::Quit.available_on(self.platform);
        }
        if let Some(action) = self.bound_key(key) {
            return action.available_with_voice(self.platform, self.browser_voice_enabled());
        }
        match self.focus {
            Pane::Composer if Self::is_composer_chord(code, mods) => return true,
            Pane::Sidebar if Self::is_line_edit_chord(code, mods) => return true,
            Pane::Composer | Pane::Sidebar | Pane::Timeline => {}
        }
        Self::is_plain_app_key(code, mods)
    }

    /// Whether `key` does something here because the user said so in `[keys]` (or in the
    /// key editor), and not because the preset does. A shell on a Mac asks: Option with some
    /// letters begins an accent there, which goes before the preset's shortcut in a text field,
    /// but not before the user's own.
    pub fn binds_by_choice(&self, key: KeyEvent) -> bool {
        let covered = self.modal.is_some()
            || self.help_open
            || self.images.viewer_open()
            || self.video_open();
        let context = self.focus_context();
        !covered && self.keymap.is_own(context, key) && self.binds(key)
    }

    pub(super) fn on_key(&mut self, key: KeyEvent) {
        self.on_key_from(key, KeyFrom::Keys);
    }

    /// `key` as from a keyboard. `from` counts at one step only, the keymap's: there the
    /// key bar's `↵` in the message box follows "Enter on phones".
    pub(super) fn on_key_from(&mut self, key: KeyEvent, from: KeyFrom) {
        self.dirty = true;
        self.verify.last_key = Some(Instant::now());
        if self.is_held(key) {
            self.asking.stays = true;
            return;
        }
        let before = self.keys_go();
        self.take_key(key, from);
        self.note_asked(key);
        self.note_moved(key, before);
        if key.code == KeyCode::Enter {
            self.note_enter(before.place);
        }
    }

    fn take_key(&mut self, key: KeyEvent, from: KeyFrom) {
        if key.kind == KeyEventKind::Repeat && !self.goes_on(key) {
            self.asking.stays = true;
            return;
        }
        let (code, mods) = keymap::normalize(key);

        if self.is_keybinds_capturing() {
            self.on_keybinds_key(key, code, mods);
            return;
        }

        // Quit and suspend work everywhere, including behind popups (handy for fetching
        // a password from another program).
        if (self.modal.is_some() || self.help_open)
            && let Some(action) = self
                .keymap
                .lookup_popup_global(code, mods)
                .filter(|a| a.available_on(self.platform))
        {
            self.perform_by(key, action);
            return;
        }
        if self.modal.is_some() {
            self.on_modal_key(key, code, mods);
            return;
        }

        let context = self.focus_context();
        if self.help_open {
            if self.closes_again(key) {
                self.close_again();
                return;
            }
            match (code, mods) {
                (KeyCode::Esc | KeyCode::Enter, _)
                | (KeyCode::Char('?' | 'q'), KeyModifiers::NONE) => self.help_open = false,
                _ => {
                    self.help_lines.key(code, mods);
                }
            }
            return;
        }
        if self.video_open() {
            self.on_video_key(code, mods);
            return;
        }
        if self.images.viewer_open() {
            self.on_viewer_key(code, mods);
            return;
        }

        // With no popup open, Esc discards an active recording of the open chat
        // before doing anything else. A take that is already Saving is left to finish.
        if code == KeyCode::Esc && mods == KeyModifiers::NONE && self.discard_active_recording() {
            self.show_toast("The recording was discarded");
            return;
        }

        // Ctrl-C never quits (too easy to hit); it clears the draft instead.
        if (code, mods) == (KeyCode::Char('c'), KeyModifiers::CONTROL) {
            if !self.clear_draft() {
                if Action::Quit.available_on(self.platform) {
                    let quit = self
                        .keymap
                        .label_in(Context::Global, Action::Quit)
                        .or_else(|| self.keymap.label_for(Action::Quit))
                        .unwrap_or("Ctrl-Q");
                    self.show_toast(format!("Press {quit} to quit"));
                }
            } else {
                self.cancel_pending_jump();
            }
            return;
        }

        if self.focus == Pane::Composer && self.complete_key(code, mods) {
            self.cancel_pending_jump();
            return;
        }
        let width = self.composer_view.width;
        // Up goes on from the start of what is selected, and no farther than that if it is in
        // the first row.
        if self.focus == Pane::Composer
            && (code, mods) == (KeyCode::Up, KeyModifiers::NONE)
            && (self.leave_selected(false) || !self.composer.on_first_row(width))
        {
            self.cancel_pending_jump();
            self.composer.up(width);
            self.sync_completion();
            return;
        }
        if self.focus == Pane::Composer && self.attach_key(code, mods) {
            self.cancel_pending_jump();
            return;
        }
        if let Some(mut action) = self.bound_key(key) {
            // The key bar's `↵` is Enter, but where Enter would send from the message box
            // it does what the phone keyboard's Enter does there: a line break, unless
            // "Enter on phones" says send. Everything before this step (a popup, a
            // completion, ...) took it as Enter.
            if from == KeyFrom::BarEnter
                && context == Context::Composer
                && action == Action::Send
                && !self.phone_enter_sends()
            {
                action = Action::Newline;
            }
            if action == Action::Send && self.is_still_down(key) {
                return;
            }
            self.perform_by(key, action);
            return;
        }
        match self.focus {
            Pane::Composer => self.edit_composer(code, mods),
            Pane::Sidebar => {
                let outcome = self.sidebar.filter.handle_key(code, mods, EditKeys::FULL);
                if !matches!(outcome, EditOutcome::Ignored) {
                    self.cancel_pending_jump();
                }
                if outcome.changed() {
                    self.sidebar.filter_active = true;
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            // Unbound keys do nothing here; they are never typed into the draft.
            Pane::Timeline => {}
        }
    }

    /// Types into whatever has the focus: the room filter or the composer.
    pub(crate) fn type_char(&mut self, c: char) {
        match self.focus {
            Pane::Sidebar => {
                self.cancel_pending_jump();
                let mut buf = [0u8; 4];
                if self
                    .sidebar
                    .filter
                    .insert(c.encode_utf8(&mut buf))
                    .changed()
                {
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            Pane::Composer => {
                self.cancel_pending_jump();
                self.composer.insert(c.encode_utf8(&mut [0; 4]));
            }
            Pane::Timeline => {}
        }
    }

    fn edit_composer(&mut self, code: KeyCode, mods: KeyModifiers) {
        let width = self.composer_view.width;
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        let all = self.composer.text().len();
        if self.key_on_selected(code, mods) {
            self.cancel_pending_jump();
            if self.composer.text().len() == all {
                self.sync_completion();
            } else {
                self.allow_text_edit_reopen_completion();
            }
            return;
        }
        // Each key below inserts at the cursor or deletes, never both: the text changed
        // just when its length did. (No copy of it a key; tests compare the text too.)
        let before_len = self.composer.text().len();
        #[cfg(debug_assertions)]
        let before = self.composer.text().to_owned();
        let before_cursor = self.composer.cursor();
        let mut handled = true;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char(c) if !ctrl && !alt => self.type_char(c),
            KeyCode::Char('b') if alt => self.composer.word_left(),
            KeyCode::Char('f') if alt => self.composer.word_right(),
            KeyCode::Char('w') if ctrl => self.composer.delete_word_left(),
            KeyCode::Char('a') if ctrl => self.composer.home(width),
            KeyCode::Char('e') if ctrl => self.composer.end(width),
            KeyCode::Backspace if ctrl || alt => self.composer.delete_word_left(),
            KeyCode::Backspace => self.composer.backspace(),
            KeyCode::Delete => self.composer.delete(),
            KeyCode::Left if ctrl => self.composer.word_left(),
            KeyCode::Right if ctrl => self.composer.word_right(),
            KeyCode::Left => self.composer.left(),
            KeyCode::Right => self.composer.right(),
            KeyCode::Down => self.composer.down(width),
            KeyCode::Home => self.composer.home(width),
            KeyCode::End => self.composer.end(width),
            _ => handled = false,
        }
        if handled {
            self.cancel_pending_jump();
        }
        let changed = self.composer.text().len() != before_len;
        #[cfg(debug_assertions)]
        debug_assert_eq!(changed, self.composer.text() != before);
        if changed {
            self.adjust_marks_for_cursor_edit(before_cursor, before_len);
            self.allow_text_edit_reopen_completion();
        } else {
            self.sync_completion();
        }
    }

    /// Whether `(code, mods)` is a plain typing or navigation key the app itself uses
    /// (excluding unbound system keys like `Insert`, `PrintScreen`, `Pause`, `KeypadBegin`
    /// and function keys).
    fn is_plain_app_key(code: KeyCode, mods: KeyModifiers) -> bool {
        if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        matches!(
            code,
            KeyCode::Char(_)
                | KeyCode::Enter
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Esc
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
        )
    }

    /// Whether `(code, mods)` is a Ctrl/Alt editing chord handled by [`Self::edit_composer`].
    pub(super) fn is_composer_chord(code: KeyCode, mods: KeyModifiers) -> bool {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('b' | 'f') => alt && !ctrl,
            KeyCode::Char('w' | 'a' | 'e') | KeyCode::Left | KeyCode::Right => ctrl && !alt,
            KeyCode::Backspace => ctrl || alt,
            _ => false,
        }
    }

    /// Whether `(code, mods)` is a Ctrl/Alt editing chord handled by
    /// [`crate::lineedit::LineEdit::handle_key`].
    pub(super) fn is_line_edit_chord(code: KeyCode, mods: KeyModifiers) -> bool {
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('b' | 'f') => alt && !ctrl,
            KeyCode::Char('w' | 'a' | 'e' | 'u' | 'k') | KeyCode::Left | KeyCode::Right => {
                ctrl && !alt
            }
            KeyCode::Backspace => ctrl || alt,
            _ => false,
        }
    }

    pub(super) fn on_paste(&mut self, raw: &str) {
        self.dirty = true;
        // Single-pass newline normalization into a zeroized buffer so pasted passwords,
        // passphrases, and recovery keys never leave unzeroized copies on the heap.
        let mut text = zeroize::Zeroizing::new(String::with_capacity(raw.len()));
        let mut chars = raw.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                text.push('\n');
            } else {
                text.push(ch);
            }
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        match &mut self.modal {
            Some(Modal::Login(form)) => {
                if let Some(code) = &mut form.code {
                    if let Some(digits) = code.digits_mut() {
                        digits.edit(|field| field.paste(first_line));
                    }
                } else if form.busy.is_none()
                    && let Some(field) = form.field_mut()
                    && field.paste(first_line).changed()
                {
                    form.clear_attempt_error();
                }
                return;
            }
            // Its key went to its field before this (`paste_secret`), or is at work.
            Some(Modal::Recovery(_)) => return,
            Some(Modal::Emoji(picker)) => {
                if picker.query.paste(first_line).changed() {
                    picker.refilter();
                }
                return;
            }
            Some(Modal::Settings(menu)) => {
                if let Some(typed) = &mut menu.editing {
                    typed.paste(first_line);
                }
                return;
            }
            Some(Modal::Verify(popup)) => return popup.still_typed(),
            Some(Modal::Palette(palette)) => {
                if palette.query.paste(first_line).changed() {
                    palette.on_query_changed();
                }
                return;
            }
            Some(Modal::Search(_)) => return self.search_paste(first_line),
            Some(Modal::GlobalSearch(_)) => return self.global_search_paste(first_line),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => {
                return self.on_manage_paste(&text, first_line);
            }
            // A paste is not an answer to a menu or quick-react pill.
            Some(Modal::Menu(_) | Modal::QuickReact(_)) => return,
            Some(Modal::Keybinds(_)) => return,
            Some(Modal::IgnoredUsers(_)) => return self.on_ignored_users_paste(first_line),
            Some(Modal::Report(_)) => return self.on_report_paste(first_line),
            Some(Modal::ReasonConfirm(_)) => return self.on_reason_confirm_paste(first_line),
            Some(Modal::PollForm(_)) => return self.on_poll_form_paste(first_line),
            Some(Modal::PollVote(_)) => return,
            Some(Modal::Stickers(_)) => return self.on_stickers_paste(first_line),
            Some(Modal::Threads(_)) => return self.on_threads_paste(first_line),
            Some(Modal::Keywords(_)) => return self.on_keywords_paste(first_line),
            Some(Modal::Saved(_)) => return self.on_saved_paste(first_line),
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                return self.on_devices_paste(&text, first_line);
            }
            Some(
                Modal::Pinned(_)
                | Modal::Details(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Collect(_)
                | Modal::Gallery(_)
                | Modal::Toast(_),
            ) => {
                return;
            }
            Some(Modal::UserInfo(_)) => return self.on_user_info_paste(first_line),
            Some(Modal::OwnProfile(_)) => return self.on_own_profile_paste(&text, first_line),
            None => {}
        }
        // The picture viewer and the help cover the composer: nothing is pasted
        // (or attached) where it cannot be seen.
        if self.help_open || self.images.viewer_open() || self.video_open() {
            return;
        }
        self.cancel_pending_jump();
        // Files dropped on the terminal arrive as a paste of their paths.
        if self.attach_pasted(&text, first_line) {
            return;
        }
        match self.focus {
            Pane::Sidebar => {
                if self.sidebar.filter.paste(first_line).changed() {
                    self.sidebar.filter_active = true;
                    self.sidebar.filter_opened = false;
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
            }
            Pane::Timeline | Pane::Composer => {
                self.set_focus(Pane::Composer);
                self.insert_composer_text(&text);
                self.allow_text_edit_reopen_completion();
            }
        }
    }
}

/// Away from the terminal window this long, the sync is seen to when it comes back
/// (`MatrixCmd::NudgeSyncAfterFocus`: started again if no answer came for longer than a
/// long poll).
const AWAY_NUDGE: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests;
