//! The app's side of the sessions popup, the key backup popup and "try again" on a
//! message that could not be decrypted: actions, keys and worker events.

use super::App;
use crate::devices::{
    Click, ExportForm, ImportForm, KeysStage, Rename, SessionStage, SessionsPopup, SignOut,
    check_passphrase, key_file_path, label, no_recovery_key_reason, wants_recovery_key,
};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::LineEdit;
use crate::matrix::{
    DeviceTrust, DevicesCmd, DevicesEvent, MatrixCmd, Retried, SessionTrust, SignOutOutcome,
    VerifyCmd,
};
use crate::modal::{Modal, RecoveryForm};
use crate::model::{ItemRef, MsgKind};
use crate::ui::hit::InputTarget;
use crate::verify::{Standing, VerifyPopup, keys_missing};

impl App {
    /// There is an account to ask; says so if not.
    fn devices_usable(&mut self) -> bool {
        if self.is_demo() {
            self.show_toast("The demo has no account to do this with.");
            return false;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; try again once reconnected.");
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

    // ----- sessions -------------------------------------------------------------------

    fn sessions_click(&mut self, click: Click) {
        let Some(Modal::Sessions(popup)) = &mut self.modal else {
            return;
        };
        let sessions = self.devices.sessions();
        let selected = popup.selected_session(sessions).cloned();
        // The list may have changed since the last draw: the place follows its session.
        popup.place.selected = popup.selected_index(sessions);
        let for_selected = matches!(click, Click::Rename | Click::SignOut | Click::Verify);
        if for_selected && matches!(popup.stage, SessionStage::List) && !popup.place.in_sight() {
            // Scrolled away from: which one it is for is shown first.
            popup.place.reveal = true;
            return;
        }
        match (&mut popup.stage, click) {
            (SessionStage::List, Click::Row(index)) => popup.select(sessions, index),
            (SessionStage::List, Click::Addresses) => {
                popup.show_addresses = !popup.show_addresses;
                // Fewer sessions fit then: the selected one stays in sight.
                popup.place.reveal = true;
            }
            (SessionStage::List, Click::Cancel) => self.modal = None,
            (SessionStage::List, Click::Rename) => {
                if let Some(session) = selected {
                    let mut name = LineEdit::new().with_max_bytes(SessionsPopup::NAME_MAX_BYTES);
                    name.set(
                        session
                            .name
                            .as_deref()
                            .map(crate::text::sanitize_line)
                            .unwrap_or_default(),
                    );
                    popup.stage = SessionStage::Rename(Rename {
                        device_id: session.device_id,
                        name,
                        request: None,
                        error: None,
                    });
                }
            }
            (SessionStage::List, Click::SignOut) => match selected {
                // Ending this session is logging out, with all that follows from it.
                Some(session) if session.current => self.show_toast(
                    "This is the session you are using. Use Log out (in the settings) for it.",
                ),
                Some(session) => {
                    popup.stage = SessionStage::SignOut(SignOut {
                        label: label(&session),
                        device_id: session.device_id,
                        request: None,
                        password: None,
                        web: None,
                        error: None,
                        on_confirm: false,
                    });
                }
                None => {}
            },
            (SessionStage::List, Click::Verify) => {
                if let Some(session) = selected {
                    self.verify_session(session.device_id, session.current, session.trust);
                }
            }
            (SessionStage::List, Click::AddDevice) => self.add_device(),
            (SessionStage::Grant(_), _) => self.grant_click(click),
            (SessionStage::Rename(_) | SessionStage::SignOut(_), Click::Cancel) => {
                // A request that is under way goes on; its outcome is told in a toast.
                popup.stage = SessionStage::List;
            }
            (SessionStage::Rename(_), Click::Confirm) => self.submit_rename(),
            (SessionStage::SignOut(_), Click::Confirm) => self.submit_sign_out(),
            (SessionStage::SignOut(sign_out), Click::OpenWeb) => {
                if let Some(Some(url)) = &sign_out.web {
                    let url = url.clone();
                    self.open_externally(url);
                    self.show_toast("Opened in your browser");
                }
            }
            _ => {}
        }
    }

    /// Starts a verification with one other session of the account, if that makes
    /// sense: one of the two has to be verified already. Two verified ones may verify
    /// each other again: that is how a session that lacks the signing keys gets them.
    fn verify_session(&mut self, device_id: String, current: bool, trust: SessionTrust) {
        // (Or it says what is wrong with this device, which can vouch for none then.)
        let standing = self.verify.security.unwrap_or_default().standing();
        if current || standing == Standing::OwnKeysGone {
            self.modal = None;
            return self.start_verification();
        }
        let own_verified = self
            .verify
            .security
            .is_some_and(|security| security.device == DeviceTrust::Verified);
        // Vouching for a session takes the self-signing key.
        let without_keys = self.verify.security.as_ref().is_some_and(keys_missing);
        match (own_verified, trust) {
            (_, SessionTrust::NoKeys) => self
                .show_toast("That session has no encryption keys, so there is nothing to verify."),
            (false, SessionTrust::Unverified) => self.show_toast(
                "This device is not verified itself, so it cannot vouch for another. Verify \
                 this device first.",
            ),
            (true, SessionTrust::Unverified) if without_keys => self.show_toast(
                "This device lacks your signing keys, so it cannot vouch for another. Get \
                 them first: Settings → Encryption.",
            ),
            _ if self.verify.active().is_some() => {
                self.verify.deferred = false;
                self.open_modal(Modal::Verify(VerifyPopup::flow()));
            }
            _ if !self.worker_live() => {
                self.show_toast(self.offline_or_demo_reason());
            }
            _ => {
                self.modal = None;
                self.verify.dismissed = None;
                self.send_matrix(MatrixCmd::Verification(VerifyCmd::RequestDevice {
                    device_id,
                }));
            }
        }
    }

    fn submit_rename(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let request = self.devices.next_request + 1;
        let Some(Modal::Sessions(popup)) = &mut self.modal else {
            return;
        };
        let SessionStage::Rename(rename) = &mut popup.stage else {
            return;
        };
        if rename.request.is_some() {
            return;
        }
        let name = rename.name.as_str().trim().to_owned();
        if name.is_empty() {
            rename.error = Some("Enter a name.".to_owned());
            return;
        }
        if !connected {
            rename.error = Some(offline_reason.to_owned());
            return;
        }
        rename.request = Some(request);
        rename.error = None;
        let device_id = rename.device_id.clone();
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::Rename {
            request,
            device_id,
            name,
        }));
    }

    /// Sends the request to sign a session out: the first time bare (the server then
    /// says what it wants), after that with the password that was typed. The password
    /// leaves the popup as it is sent.
    fn submit_sign_out(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let request = self.devices.next_request + 1;
        let Some(Modal::Sessions(popup)) = &mut self.modal else {
            return;
        };
        let SessionStage::SignOut(sign_out) = &mut popup.stage else {
            return;
        };
        if sign_out.request.is_some() || sign_out.web.is_some() {
            return;
        }
        if !connected {
            sign_out.error = Some(offline_reason.to_owned());
            return;
        }
        let password = match &mut sign_out.password {
            Some(typed) if typed.is_empty() => {
                sign_out.error = Some("Enter your account password.".to_owned());
                return;
            }
            Some(typed) => Some(typed.take_secret()),
            None => None,
        };
        sign_out.request = Some(request);
        sign_out.error = None;
        let device_id = sign_out.device_id.clone();
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::SignOut {
            request,
            device_id,
            password,
        }));
    }

    pub(super) fn on_sessions_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Sessions(popup)) = &mut self.modal else {
            return;
        };
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let click = match &mut popup.stage {
            SessionStage::List =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Char('r') if plain => Some(Click::Rename),
                    KeyCode::Char('v') if plain => Some(Click::Verify),
                    KeyCode::Char('a') if plain => Some(Click::Addresses),
                    KeyCode::Char('n') if plain => Some(Click::AddDevice),
                    KeyCode::Delete => Some(Click::SignOut),
                    _ => None,
                }
            }
            SessionStage::Rename(rename) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    _ if rename.request.is_some() => None,
                    KeyCode::Enter => Some(Click::Confirm),
                    _ => {
                        self.type_in(InputTarget::Devices(0), code, mods);
                        None
                    }
                }
            }
            SessionStage::SignOut(sign_out) => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    _ if sign_out.request.is_some() => None,
                    KeyCode::Enter if sign_out.typing() => Some(Click::Confirm),
                    _ if sign_out.typing() => {
                        self.type_in(InputTarget::Devices(0), code, mods);
                        None
                    }
                    KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                        sign_out.on_confirm = !sign_out.on_confirm;
                        None
                    }
                    // Enter says yes only after the focus was moved there.
                    KeyCode::Enter if sign_out.on_confirm => match &sign_out.web {
                        None => Some(Click::Confirm),
                        Some(Some(_)) => Some(Click::OpenWeb),
                        Some(None) => Some(Click::Cancel),
                    },
                    KeyCode::Enter => Some(Click::Cancel),
                    _ => None,
                }
            }
            SessionStage::Grant(_) => return self.on_grant_key(code, mods),
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }

    // ----- key backup, export and import ---------------------------------------------

    pub(super) fn keys_click(&mut self, click: Click) {
        let download_dir = (click == Click::Export).then(|| self.download_dir());
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        match (&mut popup.stage, click) {
            (KeysStage::Status, Click::Cancel) => {
                self.modal = None;
                self.bump_modal_gen();
                self.fs_queries.clear_keys();
            }
            (KeysStage::Status, Click::RecoveryKey) => {
                if wants_recovery_key(self.verify.security) {
                    self.open_modal(Modal::Recovery(RecoveryForm::default()));
                } else {
                    self.show_toast(no_recovery_key_reason(self.verify.security));
                }
            }
            (KeysStage::Status, Click::Export | Click::Import)
                if !self.platform.has_key_files() =>
            {
                self.show_toast(crate::platform::BROWSER_KEYS_UNAVAILABLE);
            }
            (KeysStage::Status, Click::Export) => {
                if self.fs_queries.default_export.is_some() {
                    return;
                }
                let download_dir = download_dir.unwrap_or_default();
                let date = crate::time::Zone::Local
                    .now()
                    .strftime("%Y-%m-%d")
                    .to_string();
                let id = self.fs_queries.alloc_id();
                self.fs_queries.default_export = Some(super::fs_query::PendingDefaultExport {
                    id,
                    started_at: crate::time::Instant::now(),
                    modal_gen: self.modal_gen,
                });
                self.dispatch_fs_query(super::fs_query::FsQuery {
                    id,
                    kind: super::fs_query::FsQueryKind::DefaultExportPath { download_dir, date },
                });
            }
            (KeysStage::Status, Click::Import) => {
                self.fs_queries.clear_keys();
                popup.stage = KeysStage::Import(ImportForm::new());
            }
            (KeysStage::Export(_) | KeysStage::Import(_), Click::Cancel) => {
                // What was typed goes with the form. A request that is under way goes
                // on; its outcome is told in a toast.
                self.fs_queries.clear_keys();
                popup.stage = KeysStage::Status;
            }
            (KeysStage::Export(_), Click::Confirm) => self.submit_export(),
            (KeysStage::Import(_), Click::Confirm) => self.submit_import(),
            (KeysStage::Status, Click::SetUpRecovery) => {
                self.fs_queries.clear_keys();
                self.recovery_start(false);
            }
            (KeysStage::Status, Click::ResetRecoveryKey) => {
                self.fs_queries.clear_keys();
                self.recovery_start(true);
            }
            (KeysStage::Status, Click::Catch) => {
                self.fs_queries.clear_keys();
                self.catch_open();
            }
            (KeysStage::SetUp(_) | KeysStage::Key(_), _) => self.recovery_click(click),
            (KeysStage::Catch(_), _) => self.catch_click(click),
            _ => {}
        }
    }

    pub(super) fn finish_default_export_path(&mut self, id: u64, path: &std::path::Path) {
        if self
            .fs_queries
            .default_export
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.default_export.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        if let Some(Modal::Keys(popup)) = &mut self.modal
            && matches!(popup.stage, KeysStage::Status)
        {
            popup.stage = KeysStage::Export(ExportForm::new(path));
            self.dirty = true;
        }
    }

    /// Checks what was typed and has the worker write the key file. The passphrase
    /// leaves the form as it is sent.
    fn submit_export(&mut self) {
        if self.fs_queries.export_stat.is_some() {
            return;
        }
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Export(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            form.error = Some("Enter the name of the file to write.".to_owned());
            form.focus = 0;
            return;
        };
        form.error = None;
        let id = self.fs_queries.alloc_id();
        self.fs_queries.export_stat = Some(super::fs_query::PendingKeysStat {
            id,
            started_at: crate::time::Instant::now(),
            modal_gen: self.modal_gen,
            path: path.clone(),
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::ExportStat { path },
        });
    }

    pub(super) fn finish_export_stat(&mut self, id: u64, is_dir: bool, exists: bool) {
        if self
            .fs_queries
            .export_stat
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.export_stat.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        let expected_path = pending.path;
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let request = self.devices.next_request + 1;
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Export(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            return;
        };
        if path != expected_path {
            return;
        }
        if is_dir {
            form.error = Some("That is a folder. Add the name of the file to write.".to_owned());
            form.focus = 0;
            self.dirty = true;
            return;
        }
        if let Err(problem) = check_passphrase(form.passphrase.as_str(), form.again.as_str()) {
            form.error = Some(problem.to_owned());
            // Back to the field that is wrong: the first one, unless only the
            // repetition differs.
            form.focus =
                if check_passphrase(form.passphrase.as_str(), form.passphrase.as_str()).is_err() {
                    1
                } else {
                    2
                };
            self.dirty = true;
            return;
        }
        // The worker refuses too; this saves typing the passphrase for nothing.
        if exists {
            form.error = Some(
                "A file with that name exists already. Nothing is overwritten: choose \
                 another name."
                    .to_owned(),
            );
            form.focus = 0;
            self.dirty = true;
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            self.dirty = true;
            return;
        }
        let passphrase = form.passphrase.take_secret();
        drop(form.again.take_secret());
        form.request = Some(request);
        form.error = None;
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::ExportKeys {
            request,
            path,
            passphrase,
        }));
        self.dirty = true;
    }

    fn submit_import(&mut self) {
        if self.fs_queries.import_stat.is_some() {
            return;
        }
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Import(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            form.error = Some("Enter the key file to read (or drop it here).".to_owned());
            form.focus = 0;
            return;
        };
        form.error = None;
        let id = self.fs_queries.alloc_id();
        self.fs_queries.import_stat = Some(super::fs_query::PendingKeysStat {
            id,
            started_at: crate::time::Instant::now(),
            modal_gen: self.modal_gen,
            path: path.clone(),
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::ImportStat { path },
        });
    }

    pub(super) fn finish_import_stat(
        &mut self,
        id: u64,
        outcome: super::fs_query::ImportStatOutcome,
    ) {
        if self
            .fs_queries
            .import_stat
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.import_stat.take() else {
            return;
        };
        if self.modal_gen != pending.modal_gen {
            return;
        }
        let expected_path = pending.path;
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let request = self.devices.next_request + 1;
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Import(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        let Some(path) = key_file_path(form.path.as_str(), &download_dir) else {
            return;
        };
        if path != expected_path {
            return;
        }
        match outcome {
            super::fs_query::ImportStatOutcome::File => {}
            super::fs_query::ImportStatOutcome::Dir => {
                form.error = Some("That is a folder. Name the key file in it.".to_owned());
                form.focus = 0;
                self.dirty = true;
                return;
            }
            super::fs_query::ImportStatOutcome::NotFile => {
                form.error = Some("That is not a file.".to_owned());
                form.focus = 0;
                self.dirty = true;
                return;
            }
            super::fs_query::ImportStatOutcome::Missing => {
                form.error = Some("There is no such file.".to_owned());
                form.focus = 0;
                self.dirty = true;
                return;
            }
        }
        if form.passphrase.is_empty() {
            form.error = Some("Enter the passphrase the file was exported with.".to_owned());
            form.focus = 1;
            self.dirty = true;
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            self.dirty = true;
            return;
        }
        let passphrase = form.passphrase.take_secret();
        form.request = Some(request);
        form.error = None;
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::ImportKeys {
            request,
            path,
            passphrase,
        }));
        self.dirty = true;
    }

    pub(super) fn on_keys_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // A form: where the focus is, how many places it has, and whether it is busy.
        let (focus, slots, fields, busy) = match &mut popup.stage {
            KeysStage::Status => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                let click = match code {
                    KeyCode::Enter => Some(popup.focused(self.verify.security)),
                    KeyCode::Tab | KeyCode::Right | KeyCode::Down => {
                        popup.step_for(1, self.platform);
                        None
                    }
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Up => {
                        popup.step_for(-1, self.platform);
                        None
                    }
                    KeyCode::Char('k') if plain => Some(Click::RecoveryKey),
                    KeyCode::Char('s') if plain => Some(Click::SetUpRecovery),
                    KeyCode::Char('r') if plain => Some(Click::ResetRecoveryKey),
                    KeyCode::Char('c') if plain => Some(Click::Catch),
                    KeyCode::Char('e') if plain => Some(Click::Export),
                    KeyCode::Char('i') if plain => Some(Click::Import),
                    _ => None,
                };
                if let Some(click) = click {
                    self.devices_click(click);
                }
                return;
            }
            KeysStage::SetUp(_) | KeysStage::Key(_) => {
                self.on_recovery_key(code, mods);
                return;
            }
            KeysStage::Catch(_) => {
                self.on_catch_key(code, mods);
                return;
            }
            KeysStage::Export(form) => (
                &mut form.focus,
                ExportForm::SLOTS,
                ExportForm::FIELDS,
                form.request.is_some() || self.fs_queries.export_stat.is_some(),
            ),
            KeysStage::Import(form) => (
                &mut form.focus,
                ImportForm::SLOTS,
                ImportForm::FIELDS,
                form.request.is_some() || self.fs_queries.import_stat.is_some(),
            ),
        };
        let step = |focus: &mut usize, delta: isize| {
            *focus = (*focus as isize + delta).rem_euclid(slots as isize) as usize;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        let click = match code {
            _ if busy => None,
            KeyCode::Tab | KeyCode::Down => {
                step(focus, 1);
                None
            }
            KeyCode::BackTab | KeyCode::Up => {
                step(focus, -1);
                None
            }
            KeyCode::Left | KeyCode::Right if *focus >= fields => {
                *focus = if *focus == fields { fields + 1 } else { fields };
                None
            }
            // Enter moves on through the fields; from the last one it sends.
            KeyCode::Enter if *focus + 1 < fields => {
                step(focus, 1);
                None
            }
            KeyCode::Enter if *focus == fields + 1 => Some(Click::Cancel),
            KeyCode::Enter => Some(Click::Confirm),
            _ => {
                let slot = *focus;
                self.type_in(InputTarget::Devices(slot), code, mods);
                None
            }
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }

    pub(super) fn finish_keys_import_drop(
        &mut self,
        focus: usize,
        field_snapshot: &str,
        first_line: &str,
        result: Result<Option<std::path::PathBuf>, &'static str>,
    ) {
        if self.fs_queries.import_stat.is_some() {
            return;
        }
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Import(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() || form.focus != focus || form.path.as_str() != field_snapshot {
            return;
        }
        match result {
            Ok(Some(file)) => {
                form.path.set(crate::files::display(&file));
                form.focus = 1;
                form.error = None;
            }
            Ok(None) | Err(_) => {
                self.edit_line(InputTarget::Devices(0), |field| field.paste(first_line));
            }
        }
    }

    // ----- worker events --------------------------------------------------------------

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

    fn on_signed_out(&mut self, request: u64, outcome: SignOutOutcome) {
        let waiting = match &mut self.modal {
            Some(Modal::Sessions(popup)) => match &popup.stage {
                SessionStage::SignOut(sign_out) if sign_out.request == Some(request) => {
                    let name = sign_out.label.clone();
                    Some((popup, name))
                }
                SessionStage::List
                | SessionStage::Rename(_)
                | SessionStage::SignOut(_)
                | SessionStage::Grant(_) => None,
            },
            _ => None,
        };
        let Some((popup, name)) = waiting else {
            // The popup was closed (or moved on) meanwhile: only what happened counts.
            match outcome {
                SignOutOutcome::Done => self.show_toast("The session was signed out"),
                SignOutOutcome::Failed(err) => self.show_toast(err),
                SignOutOutcome::WrongPassword => {
                    self.show_toast("Not signed out: the password was not accepted");
                }
                SignOutOutcome::NeedsPassword | SignOutOutcome::Web { .. } => {}
            }
            return;
        };
        let SessionStage::SignOut(sign_out) = &mut popup.stage else {
            return;
        };
        sign_out.request = None;
        sign_out.error = None;
        sign_out.on_confirm = false;
        match outcome {
            SignOutOutcome::Done => {
                popup.stage = SessionStage::List;
                self.show_toast(format!("Signed out {name}"));
            }
            SignOutOutcome::NeedsPassword => sign_out.password = Some(LineEdit::secret()),
            SignOutOutcome::WrongPassword => {
                sign_out.password = Some(LineEdit::secret());
                sign_out.error = Some(
                    "The server did not accept that password. The session is still signed in."
                        .to_owned(),
                );
            }
            SignOutOutcome::Web { url } => {
                sign_out.password = None;
                sign_out.web = Some(url);
            }
            SignOutOutcome::Failed(err) => sign_out.error = Some(err),
        }
    }

    // ----- messages that could not be decrypted ---------------------------------------

    /// "Try again" on the selected message: looks for its key once more.
    pub(super) fn retry_decryption(&mut self) {
        let Some(message) = self
            .timeline
            .selected
            .and_then(|index| self.messages().get(index))
        else {
            return;
        };
        if message.kind != MsgKind::Undecryptable {
            return self.show_toast("This message is not waiting for a key");
        }
        let (Some(ItemRef::Event(event_id)), Some(why)) = (&message.item, message.utd) else {
            return self.show_toast("There is nothing to try again here");
        };
        let event_id = event_id.clone();
        let Some(room_id) = self.room_id() else {
            return;
        };
        if self.is_demo() || self.logged_out {
            return self.show_toast("Not connected to an account");
        }
        if !self.worker_live() {
            return self.show_toast("Not connected; try again once reconnected");
        }
        // Answers name their message; a few may be under way at once.
        if self.devices.retried.len() >= crate::devices::DevicesState::RETRIES {
            self.devices.retried.clear();
        }
        self.devices.retried.insert(event_id.clone(), why);
        self.send_matrix(MatrixCmd::RetryDecryption { room_id, event_id });
        self.show_toast("Looking for the key again…");
    }

    pub(super) fn on_decryption_retried(
        &mut self,
        event_id: &str,
        result: Result<Retried, String>,
    ) {
        if self.user_id.is_none() || self.logged_out {
            return;
        }
        let why = self.devices.retried.remove(event_id);
        match (result, why) {
            (Ok(Retried::Decrypted), _) => self.show_toast("Decrypted"),
            (Ok(Retried::Gone), _) => self.show_toast(
                "That message is no longer shown here: it was decrypted into an edit or a \
                 reaction, or it scrolled out of what is loaded.",
            ),
            (Ok(Retried::StillLocked), Some(why)) => {
                let why = match &self.verify.security {
                    Some(security) => why.here(security),
                    None => why,
                };
                self.show_toast(why.advice());
            }
            (Ok(Retried::StillLocked), None) => self.show_toast("Still no key for that message"),
            (Err(err), _) => self.show_toast(format!("Could not try again: {err}")),
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
