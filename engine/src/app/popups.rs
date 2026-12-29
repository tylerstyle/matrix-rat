//! The one window over the chat (`Modal`): opening it, closing it by a step back, and which window
//! a key goes to. What each window does with the key stands in the file of its subject; what they
//! hold is in `modal.rs` and `modal/`, and they are drawn in `ui/modal.rs`. With them stands the
//! short wait before a search that is typed there is asked of the server.

use std::time::Duration;

use super::{App, begun, collect, recovery};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::lineedit::EditKeys;
use crate::matrix::MatrixCmd;
use crate::modal::{LoginForm, Modal, SettingKind};
use crate::time::Instant;

/// Shared 250 ms search debounce window used by directory & user lookups.
pub(crate) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);

/// Advances a search generation counter and clears any pending debounce timer,
/// returning `(next_generation, had_pending_debounce)`.
pub(crate) fn bump_search_gen(counter: &mut u64, debounce: &mut Option<Instant>) -> (u64, bool) {
    *counter = counter.wrapping_add(1);
    (*counter, debounce.take().is_some())
}

/// Converts a search debounce start timestamp into its deadline.
pub(crate) fn search_debounce_deadline(debounce: Option<Instant>) -> Option<Instant> {
    debounce.map(|at| at + SEARCH_DEBOUNCE)
}

/// Clears and returns `true` when a search debounce deadline has elapsed.
pub(crate) fn take_due_search_debounce(debounce: &mut Option<Instant>) -> bool {
    if debounce.is_some_and(|at| at.elapsed() >= SEARCH_DEBOUNCE) {
        *debounce = None;
        true
    } else {
        false
    }
}

impl App {
    /// Only one popup is shown at a time; the help overlay makes way too.
    pub(super) fn open_modal(&mut self, modal: Modal) {
        // The recovery key that is shown stays until the user says it is saved.
        if self.recovery_key_shown() {
            self.show_toast(recovery::SAVE_FIRST);
            return;
        }
        // Nor does another window take the place of a message that was begun. (Of the login
        // form's session it is kept: `keep_begun_chat`.)
        if self.message_written() && !matches!(modal, Modal::Login(_)) {
            self.show_toast(begun::CHAT_BEGUN);
            return;
        }
        if matches!(modal, Modal::Recovery(_)) {
            // However it opened: the popup that waited for a pause in the typing is
            // this one.
            self.recovery_due = false;
        } else {
            self.cancel_pending_jump();
        }
        self.composer.set_selection(None);
        self.help_open = false;
        self.bump_modal_gen();
        self.fs_queries.clear_modal();
        let has_logout = matches!(modal, Modal::Settings(_));
        self.modal = Some(modal);
        self.prune_pending_pastes();
        if has_logout {
            // Before the user is there: the answer takes a moment.
            self.ask_queued_anew();
        }
    }

    /// The window that is open from here on is another one, or none: what was asked in the one
    /// before, or is looked up for it, has nothing to do with it.
    pub(crate) fn bump_modal_gen(&mut self) {
        self.modal_gen = self.modal_gen.wrapping_add(1);
    }

    /// Single step-back/close path for popups, shared by `Esc`, a tap on the footer's
    /// `Esc` part (`HitId::PopupEscape`), and a backdrop tap (except where a stray tap is
    /// ignored). Steps back one level where a popup has a sub-state (e.g. Settings value
    /// editing, Keybinds capture/conflict, room-info/user-info sub-views, details source),
    /// and closes the popup otherwise. The login screen cannot be dismissed: it cancels a
    /// running login, and an idle re-authenticate form offers to log out instead (or takes
    /// the offer back).
    pub(super) fn close_modal(&mut self) {
        let had_modal = self.modal.is_some();
        match &mut self.modal {
            // Opening the saved session again cannot be stopped (the worker is not
            // waiting for a login then): what comes of it replaces the form. Nor can a
            // login that is being saved.
            Some(Modal::Login(form)) if form.cannot_stop() => {}
            Some(Modal::Login(form)) if form.code.is_some() => {
                self.qr_login_click(crate::devices::Click::Cancel);
            }
            Some(Modal::Login(form)) => {
                if form.busy.take().is_some() {
                    form.browser_url = None;
                    self.send_matrix(MatrixCmd::CancelLogin);
                } else {
                    self.login_escaped();
                }
            }
            // The key was meant for the window before it.
            Some(Modal::Toast(popup)) if popup.just_opened() => {}
            Some(Modal::Recovery(form)) => {
                // Closed while the key is at work, that goes on, and its end is told.
                let under_way = form.busy;
                self.modal = None;
                self.show_toast(if under_way {
                    "Still unlocking your encrypted history: you will be told how it went"
                } else {
                    "Encrypted history stays locked until you enter the key"
                });
                self.maybe_open_startup_target();
            }
            Some(Modal::Settings(menu)) if menu.editing.is_some() => {
                menu.editing = None;
            }
            Some(Modal::Keybinds(editor))
                if !matches!(editor.stage, crate::keymap::EditorStage::Browse) =>
            {
                editor.stage = crate::keymap::EditorStage::Browse;
                editor.feedback = None;
            }
            Some(
                Modal::Emoji(_)
                | Modal::QuickReact(_)
                | Modal::Settings(_)
                | Modal::Keybinds(_)
                | Modal::IgnoredUsers(_)
                | Modal::Report(_)
                | Modal::Pinned(_)
                | Modal::ReasonConfirm(_)
                | Modal::PollForm(_)
                | Modal::PollVote(_)
                | Modal::Stickers(_)
                | Modal::Threads(_)
                | Modal::Identities(_)
                | Modal::Doctor(_)
                | Modal::CrashNote(_)
                | Modal::Toast(_),
            ) => {
                self.modal = None;
            }
            Some(Modal::Collect(_)) => self.close_collect(),
            Some(Modal::Gallery(_)) => self.close_gallery(),
            Some(Modal::Palette(_)) => self.close_palette(),
            Some(Modal::Search(_)) => self.close_search(),
            Some(Modal::GlobalSearch(_)) => self.close_global_search(),
            Some(Modal::Verify(_)) => self.verify_escape(),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => self.manage_escape(),
            Some(Modal::UserInfo(_)) => self.escape_user_info(),
            Some(Modal::OwnProfile(_)) => self.escape_own_profile(),
            Some(Modal::Details(_)) => self.escape_details(),
            Some(Modal::Menu(_)) => self.modal = None,
            Some(Modal::Sessions(_) | Modal::Keys(_)) => {
                self.devices_click(crate::devices::Click::Cancel);
            }
            Some(Modal::Keywords(_)) => self.keywords_escape(),
            Some(Modal::Saved(_)) => self.saved_escape(),
            None => {}
        }
        if had_modal && self.modal.is_none() {
            self.bump_modal_gen();
            self.fs_queries.clear_modal();
        }
        self.prune_pending_pastes();
    }

    pub(super) fn on_modal_key(&mut self, key: KeyEvent, code: KeyCode, mods: KeyModifiers) {
        // Esc goes through the single `close_modal()` path for every popup (capturing
        // in Keybinds bypasses `on_modal_key` via `on_key`, and calls `close_modal()`
        // on plain Esc itself).
        if code == KeyCode::Esc {
            self.close_modal();
            return;
        }
        if self.closes_again(key) {
            self.close_again();
            return;
        }
        if let Some(to) = self.list_move(key) {
            self.move_in_list(to);
            return;
        }
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match self.modal.as_mut() {
            Some(Modal::Login(form)) if form.code.is_some() => self.on_qr_login_key(code, mods),
            Some(Modal::Login(form)) => {
                if form.busy.is_some() {
                    return;
                }
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Tab | KeyCode::Down => self.move_login_focus(LoginForm::next),
                    KeyCode::BackTab | KeyCode::Up => self.move_login_focus(LoginForm::previous),
                    KeyCode::Enter => match form.focus {
                        LoginForm::TRY_AGAIN_BUTTON => self.retry_restore(),
                        LoginForm::BROWSER_BUTTON => self.submit_login(true),
                        LoginForm::PASSWORD_BUTTON => self.submit_login(false),
                        LoginForm::CODE_BUTTON => self.start_qr_login(),
                        LoginForm::LOGOUT_BUTTON => self.logout_from_login(),
                        focus if !form.is_reauth() && focus + 1 < LoginForm::FIELDS => form.next(),
                        _ => {
                            let browser = !form.allows_password();
                            self.submit_login(browser);
                        }
                    },
                    _ => {
                        if let Some(field) = form.field_mut()
                            && field.handle_key(code, mods, EditKeys::FULL).changed()
                        {
                            form.clear_attempt_error();
                        }
                    }
                }
            }
            Some(Modal::Recovery(form)) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    _ if form.busy => {}
                    KeyCode::Enter => self.submit_recovery(),
                    _ => {
                        form.key.handle_key(code, mods, EditKeys::FULL);
                    }
                }
            }
            Some(Modal::Emoji(picker)) => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter => {
                        let keep_open = mods.contains(KeyModifiers::SHIFT);
                        let selected = picker.selected;
                        self.pick_emoji(selected, keep_open);
                    }
                    KeyCode::Tab if plain => self.toggle_selected_emoji_pack_global(),
                    KeyCode::Left if mods == KeyModifiers::ALT || mods == KeyModifiers::SHIFT => {
                        picker.step_category(-1);
                    }
                    KeyCode::Right if mods == KeyModifiers::ALT || mods == KeyModifiers::SHIFT => {
                        picker.step_category(1);
                    }
                    KeyCode::Left if plain => picker.step(-1),
                    KeyCode::Right if plain => picker.step(1),
                    _ => {
                        // Plain Left/Right step the emoji grid; word motion and
                        // line-edit shortcuts still edit the search query.
                        let keys = EditKeys {
                            arrows: false,
                            ..EditKeys::FULL
                        };
                        if picker.query.handle_key(code, mods, keys).changed() {
                            picker.refilter();
                        }
                    }
                }
            }
            Some(Modal::QuickReact(_)) => self.on_quick_react_key(code, mods),
            Some(Modal::Settings(menu)) if menu.editing.is_some() =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter => {
                        let text = menu.editing.take().unwrap_or_default();
                        if let SettingKind::Text(setting) = menu.current().kind() {
                            self.set_setting_text(setting, &text);
                        }
                    }
                    _ => {
                        if let Some(text) = &mut menu.editing {
                            text.handle_key(code, mods, EditKeys::FULL);
                        }
                    }
                }
            }
            Some(Modal::Settings(menu)) => {
                let setting = menu.current();
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ')
                        if !menu.selected_visible =>
                    {
                        menu.reveal = true;
                    }
                    KeyCode::Left => {
                        menu.reveal = true;
                        self.change_setting(setting, -1);
                    }
                    KeyCode::Right => {
                        menu.reveal = true;
                        self.change_setting(setting, 1);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        menu.reveal = true;
                        self.change_setting(setting, 0);
                    }
                    _ => {}
                }
            }
            Some(Modal::Verify(_)) => self.on_verify_key(code, mods),
            Some(Modal::Palette(_)) => self.on_palette_key(code, mods),
            Some(Modal::Search(_)) => self.on_search_key(code, mods),
            Some(Modal::GlobalSearch(_)) => self.on_global_search_key(code, mods),
            Some(Modal::New(_) | Modal::RoomInfo(_)) => self.on_manage_key(code, mods),
            Some(Modal::Menu(_)) => self.on_menu_key(code, mods),
            Some(Modal::Keybinds(_)) => self.on_keybinds_key(key, code, mods),
            Some(Modal::IgnoredUsers(_)) => self.on_ignored_users_key(code, mods),
            Some(Modal::Report(_)) => self.on_report_key(code, mods),
            Some(Modal::Pinned(_)) => self.on_pinned_key(code, mods),
            Some(Modal::ReasonConfirm(_)) => self.on_reason_confirm_key(code, mods),
            Some(Modal::Sessions(_)) => self.on_sessions_key(code, mods),
            Some(Modal::Keys(_)) => self.on_keys_key(code, mods),
            Some(Modal::UserInfo(_)) => self.on_user_info_key(code, mods),
            Some(Modal::OwnProfile(_)) => self.on_own_profile_key(code, mods),
            Some(Modal::PollForm(_)) => self.on_poll_form_key(code, mods),
            Some(Modal::PollVote(_)) => self.on_poll_vote_key(code, mods),
            Some(Modal::Stickers(_)) => self.on_stickers_key(code, mods),
            Some(Modal::Details(_)) => self.on_details_key(code, mods),
            Some(Modal::Threads(_)) => self.on_threads_key(code, mods),
            Some(Modal::Keywords(_)) => self.on_keywords_key(code, mods),
            Some(Modal::Identities(_)) => self.on_identities_key(key.kind, code, mods),
            Some(Modal::Saved(_)) => self.on_saved_key(code, mods),
            Some(Modal::Doctor(_)) => self.on_doctor_key(code, mods),
            Some(Modal::CrashNote(_)) => self.on_crash_note_key(code, mods),
            Some(Modal::Collect(_)) => self.on_collect_key(code, mods),
            Some(Modal::Gallery(_)) => self.on_gallery_key(code, mods),
            Some(Modal::Toast(popup)) => match (code, mods) {
                (KeyCode::Enter, KeyModifiers::NONE) => self.close_modal(),
                // One that opened by itself can come between two words: what is typed
                // neither closes nor scrolls it.
                (KeyCode::Char(_), _) if popup.is_unasked() => {}
                (KeyCode::Char(' ' | 'q'), KeyModifiers::NONE) => self.close_modal(),
                _ => {
                    popup.lines.key(code, mods);
                }
            },
            None => {}
        }
    }

    /// The text of the open window, where that is all it scrolls.
    pub(super) fn modal_text(&mut self) -> Option<&mut crate::scroll::Text> {
        match &mut self.modal {
            Some(Modal::Details(popup)) => Some(&mut popup.lines),
            Some(Modal::Doctor(popup)) => Some(&mut popup.lines),
            Some(Modal::CrashNote(popup)) => Some(&mut popup.lines),
            Some(Modal::Collect(collect::Popup::CatchUp(popup))) => Some(&mut popup.lines),
            Some(Modal::Toast(popup)) => Some(&mut popup.lines),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
