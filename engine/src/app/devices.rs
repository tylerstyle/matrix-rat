//! The app's side of the sessions popup, the key backup popup and "try again" on a
//! message that could not be decrypted: actions, keys and worker events.
//!
//! In here is what the two popups share: opening one, having the worker keep what it shows
//! current for as long as it is open, and handing on clicks and the worker's news.
//!
//! | File | Holds |
//! |---|---|
//! | `sessions.rs` | the list of sessions: rename, sign out, verify |
//! | `keys.rs` | the key backup popup's first page, and which page a click or key goes to |
//! | `key_files.rs` | keys to a file and from a file |
//! | `locked.rs` | "try again" on a message |
//!
//! What else is behind buttons of the two has files of its own beside this one: `recovery.rs`,
//! `catching.rs` and `grant.rs`.

mod key_files;
mod keys;
mod locked;
mod sessions;

use super::{App, NOT_CONNECTED_NOTICE};
use crate::devices::{Click, KeysStage, SessionStage};
use crate::matrix::{DevicesCmd, DevicesEvent, MatrixCmd};
use crate::modal::Modal;

impl App {
    /// There is an account to ask; says so if not.
    fn devices_usable(&mut self) -> bool {
        if self.is_demo() {
            self.show_toast("The demo has no account to do this with.");
            return false;
        }
        if !self.worker_live() {
            self.show_toast(NOT_CONNECTED_NOTICE);
            return false;
        }
        if self.logged_out || self.user_id.is_none() {
            self.show_toast("Log in first");
            return false;
        }
        true
    }

    pub(super) fn open_sessions(&mut self) {
        if !self.devices_usable() {
            return;
        }
        self.open_modal(Modal::Sessions(Box::default()));
        self.devices_watch_begin();
    }

    pub(super) fn open_keys(&mut self) {
        if !self.devices_usable() {
            return;
        }
        self.open_modal(Modal::Keys(Box::default()));
        self.devices_watch_begin();
    }

    fn open_keys_at(&mut self, click: Click) {
        self.open_keys();
        if matches!(self.modal, Some(Modal::Keys(_))) {
            self.devices_click(click);
        }
    }

    pub(super) fn open_key_export(&mut self) {
        self.open_keys_at(Click::Export);
    }

    pub(super) fn open_key_import(&mut self) {
        self.open_keys_at(Click::Import);
    }

    /// "Set up key backup and recovery…", "Reset recovery key…" from anywhere: the key
    /// backup popup, at that step where it can be taken (and why not where it cannot).
    pub(super) fn open_recovery_at(&mut self, click: Click) {
        self.open_keys_at(click);
    }

    /// One of the two popups opened: has the worker keep the list of sessions and
    /// the state of the backup current, under a new number. Whatever was known from
    /// an earlier opening is dropped, and so is news that still quotes its number
    /// (also when the popup was closed and opened again before the worker heard).
    pub(super) fn devices_watch_begin(&mut self) {
        self.devices.next_watch += 1;
        let watch = self.devices.next_watch;
        self.devices.watch = Some(watch);
        self.devices.list = None;
        self.devices.backup = Default::default();
        self.devices.upload = Default::default();
        self.devices.catching = None;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::Watch(Some(watch))));
        if matches!(self.modal, Some(Modal::Sessions(_))) {
            self.ask_grant_support();
        }
    }

    /// Called a few times a second: tells the worker to stop watching once neither
    /// popup is open (popups close in many places), and to stop adding a device.
    pub(super) fn devices_watch(&mut self) {
        let open = matches!(self.modal, Some(Modal::Sessions(_) | Modal::Keys(_)));
        if !open && self.devices.watch.take().is_some() {
            self.send_matrix(MatrixCmd::Devices(DevicesCmd::Watch(None)));
        }
        self.grant_watch();
    }

    /// A control of one of the two popups, clicked or chosen by key.
    pub(super) fn devices_click(&mut self, click: Click) {
        match &self.modal {
            Some(Modal::Sessions(_)) => self.sessions_click(click),
            Some(Modal::Keys(_)) => self.keys_click(click),
            _ => {}
        }
    }

    pub(super) fn on_devices_event(&mut self, event: DevicesEvent) {
        // News of a session that has ended.
        if self.user_id.is_none() || self.logged_out {
            return;
        }
        match event {
            // News for a popup that was closed (and maybe opened again) since.
            DevicesEvent::List { watch, .. }
            | DevicesEvent::Backup { watch, .. }
            | DevicesEvent::Catching { watch, .. }
                if self.devices.watch != Some(watch) => {}
            DevicesEvent::List { list, .. } => self.devices.list = Some(list),
            DevicesEvent::Backup { server, upload, .. } => {
                self.devices.backup = server;
                self.devices.upload = upload;
            }
            DevicesEvent::Catching { state, .. } => self.on_catching(state),
            DevicesEvent::Catch { request, outcome } => self.on_catch(request, outcome),
            DevicesEvent::CatchesAfterLogout { request, caught } => {
                // Of the question that was asked last. (Where that is over, nothing shows it.)
                if let Some(Modal::Settings(menu)) = &mut self.modal
                    && menu.logout_asked == Some(request)
                {
                    menu.logout_asked = None;
                    menu.logout_caught = caught;
                }
            }
            DevicesEvent::Fetching(news) => self.on_fetching(news),
            DevicesEvent::Renamed { request, result } => {
                let shown = match &mut self.modal {
                    Some(Modal::Sessions(popup)) => match &mut popup.stage {
                        SessionStage::Rename(rename) if rename.request == Some(request) => {
                            match &result {
                                Ok(()) => popup.stage = SessionStage::List,
                                Err(err) => {
                                    rename.request = None;
                                    rename.error = Some(err.clone());
                                }
                            }
                            true
                        }
                        SessionStage::List
                        | SessionStage::Rename(_)
                        | SessionStage::SignOut(_)
                        | SessionStage::Grant(_) => false,
                    },
                    _ => false,
                };
                match result {
                    Ok(()) => self.show_toast("Session renamed"),
                    Err(err) if !shown => self.show_toast(err),
                    Err(_) => {}
                }
            }
            DevicesEvent::SignedOut { request, outcome } => self.on_signed_out(request, outcome),
            DevicesEvent::Recovery { request, outcome } => self.on_recovery(request, outcome),
            DevicesEvent::RecoveryKeySaved { request, result } => {
                self.on_recovery_key_saved(request, result);
            }
            DevicesEvent::GrantSupport { request, support } => {
                self.on_grant_support(request, support);
            }
            DevicesEvent::Grant { request, step } => self.on_grant(request, step),
            DevicesEvent::RecoveryHint => self.devices.recovery_hint = true,
            DevicesEvent::KeyUnconfirmed => {
                self.devices.key_unconfirmed = true;
                self.devices.key_unsaved = true;
            }
            DevicesEvent::Exported { request, result } => {
                let shown = match &mut self.modal {
                    Some(Modal::Keys(popup)) => match &mut popup.stage {
                        KeysStage::Export(form) if form.request == Some(request) => {
                            match &result {
                                Ok(_) => popup.stage = KeysStage::Status,
                                Err(err) => {
                                    form.request = None;
                                    form.error = Some(err.clone());
                                    form.focus = 0;
                                }
                            }
                            true
                        }
                        KeysStage::Status
                        | KeysStage::Export(_)
                        | KeysStage::Import(_)
                        | KeysStage::SetUp(_)
                        | KeysStage::Key(_)
                        | KeysStage::Catch(_) => false,
                    },
                    _ => false,
                };
                match result {
                    Ok((count, path)) => self.show_toast(format!(
                        "Exported {count} {} to {}. Keep the file and its passphrase safe.",
                        if count == 1 { "key" } else { "keys" },
                        crate::files::display(&path)
                    )),
                    Err(err) if !shown => self.show_toast(format!("Key export failed: {err}")),
                    Err(_) => {}
                }
            }
            DevicesEvent::Imported { request, result } => {
                let shown = match &mut self.modal {
                    Some(Modal::Keys(popup)) => match &mut popup.stage {
                        KeysStage::Import(form) if form.request == Some(request) => {
                            match &result {
                                Ok(_) => popup.stage = KeysStage::Status,
                                Err(err) => {
                                    form.request = None;
                                    form.error = Some(err.clone());
                                    form.focus = 1;
                                }
                            }
                            true
                        }
                        KeysStage::Status
                        | KeysStage::Export(_)
                        | KeysStage::Import(_)
                        | KeysStage::SetUp(_)
                        | KeysStage::Key(_)
                        | KeysStage::Catch(_) => false,
                    },
                    _ => false,
                };
                match result {
                    Ok((_, 0)) => self.show_toast("That file holds no keys"),
                    Ok((0, total)) => self.show_toast(format!(
                        "Nothing new: this device already had all {total} keys of that file"
                    )),
                    Ok((imported, total)) => self.show_toast(format!(
                        "Imported {imported} of {total} keys. Messages they unlock show in \
                         a moment."
                    )),
                    Err(err) if !shown => self.show_toast(format!("Key import failed: {err}")),
                    Err(_) => {}
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
