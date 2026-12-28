//! The app's side of the sessions popup, the key backup popup and "try again" on a
//! message that could not be decrypted: actions, keys and worker events.

use super::App;
use crate::devices::{
    Click, ExportForm, ImportForm, KeysStage, Rename, SessionStage, SessionsPopup, SignOut,
    check_passphrase, key_file_path, label, no_recovery_key_reason, wants_recovery_key,
};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::{EditKeys, LineEdit};
use crate::matrix::{
    DeviceTrust, DevicesCmd, DevicesEvent, MatrixCmd, Retried, SessionTrust, SignOutOutcome,
    VerifyCmd,
};
use crate::modal::{Modal, RecoveryForm};
use crate::model::{ItemRef, MsgKind};
use crate::verify::{Standing, VerifyPopup, keys_missing};

/// A pasted recovery key as its field, which has one line, takes it. Copied from where it
/// was wrapped it comes in several, and the space between its groups means nothing: they
/// are put together. One that came on a single line stays as it is. The copy is wiped, and
/// its buffer never grows (that would leave part of the key behind).
fn key_on_one_line(raw: &str) -> zeroize::Zeroizing<String> {
    let lines = || {
        raw.split(['\n', '\r'])
            .filter(|line| !line.trim().is_empty())
    };
    let wrapped = lines().nth(1).is_some();
    let mut key = zeroize::Zeroizing::new(String::with_capacity(raw.len()));
    for line in lines() {
        if !key.is_empty() {
            key.push(' ');
        }
        key.push_str(if wrapped { line.trim() } else { line });
    }
    key
}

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
                        if rename.name.handle_key(code, mods, EditKeys::FULL).changed() {
                            rename.error = None;
                        }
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
                        if let Some(password) = &mut sign_out.password
                            && password.handle_key(code, mods, EditKeys::FULL).changed()
                        {
                            sign_out.error = None;
                        }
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
                let typed = |field: Option<&mut LineEdit>| {
                    field
                        .is_some_and(|field| field.handle_key(code, mods, EditKeys::FULL).changed())
                };
                #[warn(clippy::wildcard_enum_match_arm)]
                match &mut popup.stage {
                    KeysStage::Export(form) => {
                        if typed(form.field_mut(slot)) {
                            form.error = None;
                        }
                    }
                    KeysStage::Import(form) => {
                        if typed(form.field_mut(slot)) {
                            form.error = None;
                        }
                    }
                    KeysStage::Status
                    | KeysStage::SetUp(_)
                    | KeysStage::Key(_)
                    | KeysStage::Catch(_) => {}
                }
                None
            }
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }

    /// A click into one of the text fields of the two popups (`rel_col`: where in its
    /// value; `None` on its label).
    pub(super) fn click_devices_field(&mut self, slot: usize, rel_col: Option<usize>) {
        if let Some(digits) = self.qr_login_mut().and_then(|qr| qr.digits_mut()) {
            if let Some(col) = rel_col {
                digits.field.place(col, false);
            }
            return;
        }
        match &mut self.modal {
            Some(Modal::Sessions(popup)) => match &mut popup.stage {
                SessionStage::Rename(rename) if rename.request.is_none() => {
                    if let Some(col) = rel_col {
                        rename.name.place(col, false);
                    }
                }
                SessionStage::SignOut(sign_out) if sign_out.typing() => {
                    if let Some(password) = &mut sign_out.password
                        && let Some(col) = rel_col
                    {
                        password.place(col, true);
                    }
                }
                SessionStage::Grant(grant) => {
                    if let Some(digits) = grant.digits_mut()
                        && let Some(col) = rel_col
                    {
                        digits.field.place(col, false);
                    }
                }
                SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => {}
            },
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Export(form)
                    if form.request.is_none() && self.fs_queries.export_stat.is_none() =>
                {
                    if let Some(field) = form.field_mut(slot) {
                        if let Some(col) = rel_col {
                            field.place(col, slot > 0);
                        }
                        form.focus = slot;
                    }
                }
                KeysStage::Import(form)
                    if form.request.is_none() && self.fs_queries.import_stat.is_none() =>
                {
                    if let Some(field) = form.field_mut(slot) {
                        if let Some(col) = rel_col {
                            field.place(col, slot > 0);
                        }
                        form.focus = slot;
                    }
                }
                KeysStage::SetUp(form) => {
                    if let Some(password) = form.password_mut()
                        && let Some(col) = rel_col
                    {
                        password.place(col, true);
                    }
                }
                KeysStage::Catch(form) => {
                    if let Some(field) = form.field_mut()
                        && let Some(col) = rel_col
                    {
                        field.place(col, false);
                    }
                }
                KeysStage::Key(shown) => {
                    if let Some(save) = &mut shown.save
                        && save.request.is_none()
                    {
                        if let Some(col) = rel_col {
                            save.path.place(col, false);
                        }
                        save.focus = 0;
                    }
                }
                KeysStage::Status | KeysStage::Export(_) | KeysStage::Import(_) => {}
            },
            _ => {}
        }
    }

    /// A paste into the secret field that has the focus, if one has: a password, a
    /// passphrase, the recovery key, in whichever popup. It goes in as it came (its
    /// first line that is not empty, with every space; of a recovery key all lines, see
    /// [`key_on_one_line`]), not by the way of other pastes, which trim and copy. True if
    /// it was taken; the caller then wipes its copy of the text.
    pub(super) fn paste_secret(&mut self, raw: &str) -> bool {
        let mut recovery_key = false;
        let field = match &mut self.modal {
            Some(Modal::Login(form)) if form.busy.is_none() => {
                form.field_mut().filter(|field| field.is_secret())
            }
            Some(Modal::Recovery(form)) if !form.busy => {
                recovery_key = true;
                Some(&mut form.key)
            }
            Some(Modal::Verify(popup)) if popup.field_focused && popup.has_field(&self.verify) => {
                popup.password.as_mut()
            }
            Some(Modal::Sessions(popup)) => match &mut popup.stage {
                SessionStage::SignOut(sign_out) if sign_out.typing() => sign_out.password.as_mut(),
                SessionStage::List
                | SessionStage::Rename(_)
                | SessionStage::SignOut(_)
                | SessionStage::Grant(_) => None,
            },
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Export(form)
                    if form.request.is_none()
                        && self.fs_queries.export_stat.is_none()
                        && form.focus > 0 =>
                {
                    let slot = form.focus;
                    form.field_mut(slot)
                }
                KeysStage::Import(form)
                    if form.request.is_none()
                        && self.fs_queries.import_stat.is_none()
                        && form.focus == 1 =>
                {
                    Some(&mut form.passphrase)
                }
                KeysStage::SetUp(form) => form.password_mut(),
                KeysStage::Catch(form) => {
                    recovery_key = true;
                    form.field_mut()
                }
                KeysStage::Status
                | KeysStage::Export(_)
                | KeysStage::Import(_)
                | KeysStage::Key(_) => None,
            },
            _ => None,
        };
        let Some(field) = field.filter(|field| field.is_secret()) else {
            return false;
        };
        let outcome = if recovery_key {
            field.paste(&key_on_one_line(raw))
        } else {
            // One copied with an empty line before it is what was meant, not nothing.
            field.paste(raw.trim_start_matches(['\n', '\r']))
        };
        // What was said of the last try goes, as with typing: not where nothing was put in.
        if outcome.changed() {
            match &mut self.modal {
                Some(Modal::Login(form)) => form.clear_attempt_error(),
                Some(Modal::Sessions(popup)) => {
                    if let SessionStage::SignOut(sign_out) = &mut popup.stage {
                        sign_out.error = None;
                    }
                }
                Some(Modal::Keys(popup)) => match &mut popup.stage {
                    KeysStage::Export(form) => form.error = None,
                    KeysStage::Import(form) => form.error = None,
                    KeysStage::SetUp(form) => {
                        if let crate::recovery::SetUpStep::Password { rejected, .. } =
                            &mut form.step
                        {
                            *rejected = false;
                        }
                    }
                    KeysStage::Catch(form) => form.typed(),
                    KeysStage::Status | KeysStage::Key(_) => {}
                },
                _ => {}
            }
        }
        self.dirty = true;
        true
    }

    /// A paste into one of the two popups that is not a secret (those go through
    /// [`App::paste_secret`]). A file dropped on the terminal arrives as a paste of
    /// its path: in the import form's file field that names the key file.
    pub(super) fn on_devices_paste(&mut self, text: &str, first_line: &str) {
        match &mut self.modal {
            Some(Modal::Sessions(popup)) => match &mut popup.stage {
                SessionStage::Rename(rename) if rename.request.is_none() => {
                    if rename.name.paste(first_line).changed() {
                        rename.error = None;
                    }
                }
                SessionStage::Grant(grant) => {
                    if let Some(digits) = grant.digits_mut() {
                        digits.edit(|field| field.paste(first_line));
                    }
                }
                SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => {}
            },
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Export(form)
                    if form.request.is_none()
                        && self.fs_queries.export_stat.is_none()
                        && form.focus == 0 =>
                {
                    form.path.paste(first_line);
                    form.error = None;
                }
                KeysStage::Import(form)
                    if form.request.is_none()
                        && self.fs_queries.import_stat.is_none()
                        && form.focus == 0 =>
                {
                    if !self.platform.is_browser() && crate::upload::looks_like_dropped_paths(text)
                    {
                        let snapshot = form.path.as_str().to_owned();
                        form.error = None;
                        let id = self.fs_queries.alloc_id();
                        self.fs_queries.drop_single_file = Some(super::fs_query::PendingDropFile {
                            id,
                            started_at: crate::time::Instant::now(),
                            modal_gen: self.modal_gen,
                            target: super::fs_query::DropFileTarget::KeysImport,
                            focus: 0,
                            field_snapshot: snapshot,
                        });
                        self.dispatch_fs_query(super::fs_query::FsQuery {
                            id,
                            kind: super::fs_query::FsQueryKind::DropSingleFile {
                                target: super::fs_query::DropFileTarget::KeysImport,
                                full_text: text.to_owned(),
                                first_line: first_line.to_owned(),
                            },
                        });
                    } else {
                        form.path.paste(first_line);
                        form.error = None;
                    }
                }
                KeysStage::Key(shown) => {
                    if let Some(save) = &mut shown.save
                        && save.request.is_none()
                        && save.focus == 0
                    {
                        save.path.paste(first_line);
                        save.error = None;
                    }
                }
                KeysStage::Status
                | KeysStage::Export(_)
                | KeysStage::Import(_)
                | KeysStage::SetUp(_)
                | KeysStage::Catch(_) => {}
            },
            _ => {}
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
            }
            Ok(None) | Err(_) => {
                form.path.paste(first_line);
            }
        }
        form.error = None;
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
pub(super) mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use crate::action::Action;
    use crate::app::{App, OsRequest};
    use crate::config::Config;
    use crate::devices::{Click, KeysStage, SessionStage};
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::matrix::{
        BackupStatus, BackupUpload, DeviceTrust, DevicesCmd, DevicesEvent, Identity, MatrixCmd,
        MatrixEvent, MatrixHandle, OwnKeys, RecoveryStatus, Retried, RoomCategory, RoomSummary,
        Security, ServerBackup, Session, SessionList, SessionTrust, SignOutOutcome, VerifyCmd,
    };
    use crate::modal::{Modal, Setting};
    use crate::model::{ItemRef, Message, MsgKind, UtdWhy};
    use crate::ui;
    use crate::ui::hit::HitId;
    use crate::verify::VerifyPopup;

    mod catching;

    const ROOM: &str = "!room:example.org";
    /// The message that could not be decrypted.
    const EVENT: &str = "$ev2:example.org";
    /// Midday, so that the date is the same in (nearly) every time zone.
    const SEEN: u64 = 1_699_963_200_000;

    pub(in crate::app) fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    pub(in crate::app) fn click(col: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    pub(in crate::app) fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    pub(in crate::app) fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    pub(in crate::app) fn find(text: &str, needle: &str) -> (u16, u16) {
        for (row, line) in text.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                let col = crate::text::width(&line[..byte]);
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{text}");
    }

    pub(in crate::app) fn toast(app: &App) -> &str {
        app.toast
            .as_ref()
            .map(|(text, _)| text.as_str())
            .unwrap_or("")
    }

    pub(in crate::app) fn security(
        device: DeviceTrust,
        backup: BackupStatus,
        recovery: RecoveryStatus,
    ) -> Security {
        Security {
            device,
            identity: Identity::Present,
            replaced: false,
            signing_keys: device == DeviceTrust::Verified,
            master_key: device == DeviceTrust::Verified,
            other_devices: true,
            devices: 3,
            recovery,
            backup,
            own_keys: OwnKeys::There,
        }
    }

    pub(in crate::app) fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>)
    {
        let (handle, commands) = MatrixHandle::for_test();
        let config = Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        )));
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            encrypted: false,
            id: ROOM.into(),
            name: "Rats".into(),
            category: RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM.into(),
            generation: app.generation,
            messages: vec![
                Message {
                    id: "e1".into(),
                    item: Some(ItemRef::Event("$ev1:example.org".into())),
                    sender: "bob".into(),
                    sender_id: Some("@bob:example.org".into()),
                    body: "hello from bob".into(),
                    day: "Today".into(),
                    time: "12:00".into(),
                    ..Message::default()
                },
                Message {
                    id: "e2".into(),
                    item: Some(ItemRef::Event("$ev2:example.org".into())),
                    sender: "bob".into(),
                    sender_id: Some("@bob:example.org".into()),
                    kind: MsgKind::Undecryptable,
                    // (Without the reason it keeps its words, whatever this device is.)
                    body: UtdWhy::HistoryNeedsVerification.text().into(),
                    day: "Today".into(),
                    time: "12:01".into(),
                    ..Message::default()
                },
            ],
            reached_start: false,
            detached: None,
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        (app, terminal, commands)
    }

    /// The messages of [`connected`] once more, the second one not decrypted because of `why`.
    fn locked(app: &App, why: UtdWhy) -> MatrixEvent {
        let mut messages = app.messages().to_vec();
        messages[1].utd = Some(why);
        messages[1].body = why.text().to_owned();
        MatrixEvent::Timeline {
            room_id: ROOM.into(),
            generation: app.generation,
            messages,
            reached_start: false,
            detached: None,
        }
    }

    pub(in crate::app) fn drain(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
        let mut out = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            out.push(cmd);
        }
        out
    }

    fn session(id: &str, name: Option<&str>, current: bool, trust: SessionTrust) -> Session {
        Session {
            device_id: id.into(),
            name: name.map(str::to_owned),
            last_seen: Some(SEEN),
            last_ip: Some("192.0.2.7".into()),
            current,
            trust,
        }
    }

    pub(in crate::app) fn sessions() -> SessionList {
        let mut old = session("OLDDEVICE", None, false, SessionTrust::NoKeys);
        old.last_seen = None;
        old.last_ip = None;
        SessionList {
            sessions: vec![
                session(
                    "THISDEVICE",
                    Some("matrix-rat on laptop"),
                    true,
                    SessionTrust::Verified,
                ),
                session(
                    "PHONEDEVICE",
                    Some("Element Android"),
                    false,
                    SessionTrust::Unverified,
                ),
                old,
            ],
            vouched: true,
        }
    }

    pub(in crate::app) fn devices(event: DevicesEvent) -> MatrixEvent {
        MatrixEvent::Devices(event)
    }

    /// News for the popup that is open.
    pub(in crate::app) fn listed(app: &App, list: Result<SessionList, String>) -> MatrixEvent {
        devices(DevicesEvent::List {
            watch: app.devices.watch.unwrap_or(0),
            list,
        })
    }

    fn backed(app: &App, server: ServerBackup, upload: BackupUpload) -> MatrixEvent {
        devices(DevicesEvent::Backup {
            watch: app.devices.watch.unwrap_or(0),
            server,
            upload,
        })
    }

    fn present(keys: u64) -> ServerBackup {
        ServerBackup::Present {
            keys,
            version: "7".into(),
        }
    }

    fn retried(event_id: &str, result: Result<Retried, String>) -> MatrixEvent {
        MatrixEvent::DecryptionRetried {
            room_id: ROOM.into(),
            event_id: event_id.into(),
            result,
        }
    }

    /// The sessions popup, open and filled.
    fn with_sessions() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, terminal, mut commands) = connected();
        drain(&mut commands);
        app.perform(Action::Setting(Setting::Sessions));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [
                MatrixCmd::Devices(DevicesCmd::Watch(Some(_))),
                MatrixCmd::Devices(DevicesCmd::GrantSupport { .. })
            ]
        ));
        app.on_matrix(listed(&app, Ok(sessions())));
        (app, terminal, commands)
    }

    /// The store has this device as verified, and the server has lost its keys.
    #[test]
    fn this_session_is_not_called_verified_while_the_server_lacks_its_keys() {
        let (mut app, mut terminal, mut commands) = with_sessions();
        let this = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
            let text = screen(app, terminal);
            let (_, row) = find(&text, "matrix-rat on laptop");
            text.lines().nth(row.into()).unwrap().to_owned()
        };
        assert!(!this(&mut app, &mut terminal).contains("no encryption keys"));
        let mut status = security(
            DeviceTrust::Verified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        );
        status.own_keys = OwnKeys::Gone;
        app.on_matrix(MatrixEvent::Security(status));
        let row = this(&mut app, &mut terminal);
        assert!(row.contains("no encryption keys"), "{row}");
        let text = screen(&mut app, &mut terminal);
        find(&text, "Others cannot encrypt for this device");
        // It cannot vouch for another one either: the app says why, and asks nobody.
        drain(&mut commands);
        app.verify_session("PHONEDEVICE".to_owned(), false, SessionTrust::Unverified);
        let text = screen(&mut app, &mut terminal);
        find(&text, "Your server has lost this device's keys");
        assert!(drain(&mut commands).is_empty());
        app.modal = None;
        app.perform(Action::Setting(Setting::Sessions));
        app.on_matrix(listed(&app, Ok(sessions())));
        status.own_keys = OwnKeys::There;
        app.on_matrix(MatrixEvent::Security(status));
        assert!(!this(&mut app, &mut terminal).contains("no encryption keys"));
    }

    fn sign_out_stage(app: &App) -> &crate::devices::SignOut {
        match &app.modal {
            Some(Modal::Sessions(popup)) => match &popup.stage {
                SessionStage::SignOut(sign_out) => sign_out,
                other => panic!("not signing out: {other:?}"),
            },
            other => panic!("no sessions popup: {other:?}"),
        }
    }

    fn in_list(app: &App) -> bool {
        matches!(&app.modal, Some(Modal::Sessions(popup)) if matches!(popup.stage, SessionStage::List))
    }

    fn on_status(app: &App) -> bool {
        matches!(&app.modal, Some(Modal::Keys(popup)) if matches!(popup.stage, KeysStage::Status))
    }

    #[test]
    fn sessions_open_from_the_settings_list_live_and_stop_watching_when_closed() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::F(2)));
        drain(&mut commands);
        // On a screen tall enough for the whole list of settings: the row is clicked.
        let mut tall = Terminal::new(TestBackend::new(100, 60)).unwrap();
        let mut text = screen(&mut app, &mut tall);
        find(&text, "Enter to view");
        // Should the list outgrow even that screen: down until the row is in sight.
        for _ in 0..40 {
            if text.contains("Sessions") {
                break;
            }
            app.on_event(key(KeyCode::Down));
            text = screen(&mut app, &mut tall);
        }
        let (col, row) = find(&text, "Sessions");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Sessions(_))));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [
                MatrixCmd::Devices(DevicesCmd::Watch(Some(_))),
                MatrixCmd::Devices(DevicesCmd::GrantSupport { .. })
            ]
        ));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Loading…");

        app.on_matrix(listed(&app, Ok(sessions())));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_popup", text);
        find(&text, "2 sessions are not verified.");
        find(&text, "· this device");
        find(&text, "no encryption keys");
        // Addresses only when asked for.
        assert!(!text.contains("192.0.2.7"));
        app.on_event(key(KeyCode::Char('a')));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_popup_addresses", text);
        find(&text, "last seen from 192.0.2.7");
        find(&text, "the server gives no address");
        let (col, row) = find(&text, " Hide addresses ");
        app.on_event(click(col + 1, row));
        assert!(!screen(&mut app, &mut terminal).contains("192.0.2.7"));

        // The list changes while it is open: the selection stays on its session.
        app.on_event(key(KeyCode::Down));
        let mut fewer = sessions();
        fewer.sessions.remove(2);
        fewer.sessions[1].trust = SessionTrust::Verified;
        fewer.vouched = false;
        app.on_matrix(listed(&app, Ok(fewer)));
        let text = screen(&mut app, &mut terminal);
        find(&text, "The server shows all of them as verified.");
        find(&text, "This device is not verified, so it cannot check");
        assert!(!text.contains("sessions are verified."), "{text}");
        find(&text, "› Element Android (PHONEDEVICE)");
        // A click selects.
        let (col, row) = find(&text, "matrix-rat on laptop");
        app.on_event(click(col, row));
        find(&screen(&mut app, &mut terminal), "› matrix-rat on laptop");

        // An error instead of a list is shown as such.
        app.on_matrix(listed(
            &app,
            Err("Could not load the sessions: offline".into()),
        ));
        find(
            &screen(&mut app, &mut terminal),
            "Could not load the sessions: offline",
        );

        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_tick();
        app.on_tick();
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Devices(DevicesCmd::Watch(None))]
        ));
        // Opened again, nothing old is shown.
        app.perform(Action::Setting(Setting::Sessions));
        find(&screen(&mut app, &mut terminal), "Loading…");
    }

    /// Found on a phone (41 columns): names cut to one letter, the fourth button to "Sho",
    /// and the reason beside the grey button to its first word.
    #[test]
    fn on_a_phone_a_session_has_its_name_and_every_button_shows_whole() {
        for (columns, rows, key_bar) in [(41, 45, true), (41, 23, true), (36, 24, false)] {
            let (mut app, _, mut commands) = with_sessions();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(key_bar);
            app.devices.grant_support = Some(crate::matrix::GrantSupport::NeedsBrowserLogin);
            let mut phone = Terminal::new(TestBackend::new(columns, rows)).unwrap();
            let text = screen(&mut app, &mut phone);
            for whole in [
                "› matrix-rat on",
                " · this device",
                "  Element Android (PHONEDEV",
                "    verified",
                "    not verified",
                "2023-11-1",
                " Rename ",
                " Verify ",
                " Sign out ",
                " Show addresses ",
                " Add a device with a QR code ",
                " needs a login by the browser",
            ] {
                assert!(
                    text.contains(whole),
                    "{columns}x{rows}: {whole:?} not in\n{text}"
                );
            }
            // The row below the name belongs to its session, and every button to itself.
            let (col, row) = find(&text, "    not verified");
            app.on_event(click(col + 5, row));
            let text = screen(&mut app, &mut phone);
            find(&text, "› Element Android");
            let (col, row) = find(&text, " Show addresses ");
            app.on_event(click(col + 1, row));
            let text = screen(&mut app, &mut phone);
            find(&text, "› Element Android");
            find(&text, "    last seen from 192.0.2.7");
            let (col, row) = find(&text, " Hide addresses ");
            app.on_event(click(col + 1, row));
            // The last one is reached, whole.
            app.on_event(key(KeyCode::End));
            let text = screen(&mut app, &mut phone);
            find(&text, "› OLDDEVICE");
            find(&text, "    no encryption keys");
            find(&text, "never seen");
            drain(&mut commands);
        }
    }

    /// Found on a phone held sideways: the window had three rows, all for the buttons, and
    /// "Sign out" was for a session nobody saw.
    #[test]
    fn however_short_the_window_the_selected_session_is_in_it() {
        let mut shortest = usize::MAX;
        for columns in [24, 30, 36, 41, 60, 80, 110] {
            for addresses in [false, true] {
                let (mut app, _, _commands) = with_sessions();
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
                app.devices.grant_support = Some(crate::matrix::GrantSupport::NeedsBrowserLogin);
                let mut tall = Terminal::new(TestBackend::new(columns, 60)).unwrap();
                if addresses {
                    app.on_event(key(KeyCode::Char('a')));
                }
                for (choose, chosen) in [(KeyCode::End, "› OLDDEVICE"), (KeyCode::Home, "› m")]
                {
                    app.on_event(key(choose));
                    find(&screen(&mut app, &mut tall), chosen);
                    // Each time from the tall window, as a phone is turned.
                    for rows in 6..45 {
                        let mut short = Terminal::new(TestBackend::new(columns, rows)).unwrap();
                        let text = screen(&mut app, &mut short);
                        if !text.contains(" Rename ") {
                            continue;
                        }
                        assert!(
                            text.contains(chosen),
                            "{columns}x{rows}: {chosen} not in\n{text}"
                        );
                        let window = text
                            .lines()
                            .skip_while(|line| !line.contains(" Sessions "))
                            .position(|line| line.contains(" Rename "))
                            .unwrap();
                        shortest = shortest.min(window);
                        screen(&mut app, &mut tall);
                    }
                }
            }
        }
        assert!(shortest <= 3, "no short window was among them: {shortest}");
    }

    /// The dialogs of the same window: the field and the buttons have the rows, and who is
    /// signed out is read.
    #[test]
    fn however_short_a_dialog_its_field_and_buttons_show() {
        let mut shortest = usize::MAX;
        let (mut app, _, mut commands) = with_sessions();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.on_event(key(KeyCode::Down));
        for (stage, title) in [
            ("rename", " Rename session "),
            ("sign out", " Sign out a session "),
            ("password", " Sign out a session "),
        ] {
            match stage {
                "rename" => app.on_event(key(KeyCode::Char('r'))),
                "sign out" => app.on_event(key(KeyCode::Delete)),
                _ => {
                    let request = ask_to_sign_out(&mut app, &mut commands);
                    app.on_matrix(devices(DevicesEvent::SignedOut {
                        request,
                        outcome: SignOutOutcome::NeedsPassword,
                    }));
                }
            }
            for columns in [36, 41, 60, 80, 110] {
                for rows in 6..40 {
                    let mut short = Terminal::new(TestBackend::new(columns, rows)).unwrap();
                    let text = screen(&mut app, &mut short);
                    if !text.contains(title) {
                        continue;
                    }
                    let window: Vec<&str> = text
                        .lines()
                        .skip_while(|line| !line.contains(title))
                        .collect();
                    let field = (stage == "password").then_some("Password");
                    for whole in ["Element", " Cancel "].into_iter().chain(field) {
                        assert!(
                            window.iter().any(|line| line.contains(whole)),
                            "{stage}, {columns}x{rows}: {whole:?} not in\n{text}"
                        );
                    }
                    let buttons = window.iter().position(|line| line.contains(" Cancel "));
                    shortest = shortest.min(buttons.unwrap());
                }
            }
            app.on_event(key(KeyCode::Esc));
        }
        assert!(shortest <= 3, "no short window was among them: {shortest}");
    }

    /// In the shortest window two sessions and their buttons have the rows; the button for a
    /// new session waits for more. An error is read there too.
    #[test]
    fn the_shortest_window_has_two_sessions_and_an_error_is_read_in_it() {
        let (mut app, _, _commands) = with_sessions();
        app.set_platform(crate::platform::Platform::Browser);
        app.devices.grant_support = Some(crate::matrix::GrantSupport::NeedsBrowserLogin);
        let (mut two, mut with_add) = (0, 0);
        for rows in 6..30 {
            let mut short = Terminal::new(TestBackend::new(110, rows)).unwrap();
            let text = screen(&mut app, &mut short);
            if !text.contains(" Rename ") {
                continue;
            }
            for whole in ["› matrix-rat on laptop", "Element Android", " Sign out "] {
                assert!(
                    text.contains(whole),
                    "{rows} rows: {whole:?} not in\n{text}"
                );
            }
            // The grey button never without its reason.
            let add = text.contains(" Add a device with a QR code ");
            assert_eq!(add, text.contains("needs a login by the browser"), "{text}");
            two += usize::from(!add);
            with_add += usize::from(add);
        }
        assert!(two > 0 && with_add > 0, "{two} without, {with_add} with");
        app.on_matrix(listed(&app, Err("Could not load the sessions: no".into())));
        for rows in 6..30 {
            let mut short = Terminal::new(TestBackend::new(110, rows)).unwrap();
            let text = screen(&mut app, &mut short);
            assert!(
                !text.contains(" Rename ") || text.contains("Could not load the sessions: no"),
                "{rows} rows:\n{text}"
            );
        }
    }

    /// Where the button needs no reason and has the row to itself (cut on the narrowest
    /// screen), nothing is kept free below it for one.
    #[test]
    fn on_the_narrowest_screen_no_row_is_kept_for_a_reason_there_is_not() {
        for columns in [30, 80] {
            let (mut app, _, _commands) = with_sessions();
            app.verify.security = None;
            app.devices.grant_asked = None;
            app.devices.grant_support = Some(crate::matrix::GrantSupport::Offered);
            assert!(app.grant_refusal().is_none());
            let mut narrow = Terminal::new(TestBackend::new(columns, 45)).unwrap();
            let text = screen(&mut app, &mut narrow);
            let (_, row) = find(&text, " Add a device");
            let next = text.lines().nth(row as usize + 1).unwrap_or_default();
            assert!(next.contains('─'), "{columns} columns:\n{text}");
        }
    }

    #[test]
    fn a_session_is_renamed_and_failures_and_late_answers_are_handled() {
        let (mut app, mut terminal, mut commands) = with_sessions();
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char('r')));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_rename", text);
        find(&text, "Element Android");
        // An empty name is not sent.
        for _ in 0.."Element Android".len() {
            app.on_event(key(KeyCode::Backspace));
        }
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        find(&screen(&mut app, &mut terminal), "Enter a name.");
        type_text(&mut app, "Phone");
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let [
            MatrixCmd::Devices(DevicesCmd::Rename {
                request,
                device_id,
                name,
            }),
        ] = sent.as_slice()
        else {
            panic!("{sent:?}");
        };
        assert_eq!(
            (device_id.as_str(), name.as_str()),
            ("PHONEDEVICE", "Phone")
        );
        find(&screen(&mut app, &mut terminal), "Renaming…");
        // Nothing is sent twice while it runs.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        // An answer to some other request changes nothing here.
        app.on_matrix(devices(DevicesEvent::Renamed {
            request: request + 7,
            result: Err("late".into()),
        }));
        find(&screen(&mut app, &mut terminal), "Renaming…");
        app.on_matrix(devices(DevicesEvent::Renamed {
            request: *request,
            result: Err("Could not rename the session: no".into()),
        }));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Could not rename the session: no");
        // Try again: this time it works.
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let [MatrixCmd::Devices(DevicesCmd::Rename { request, .. })] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        app.on_matrix(devices(DevicesEvent::Renamed {
            request: *request,
            result: Ok(()),
        }));
        assert!(in_list(&app));
        assert_eq!(toast(&app), "Session renamed");
        // This device can be renamed too.
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Char('r')));
        find(&screen(&mut app, &mut terminal), "matrix-rat on laptop");
        app.on_event(key(KeyCode::Esc));
        assert!(in_list(&app));
    }

    #[test]
    fn signing_out_asks_first_then_for_the_password_and_never_resends_it() {
        let (mut app, mut terminal, mut commands) = with_sessions();
        // Never this device.
        app.on_event(key(KeyCode::Delete));
        assert!(in_list(&app));
        assert!(toast(&app).contains("Use Log out"), "{}", toast(&app));
        assert!(drain(&mut commands).is_empty());

        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Delete));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_sign_out_confirm", text);
        find(&text, "Sign out Element Android (PHONEDEVICE)?");
        find(&text, "can no longer be read by anyone.");
        // Enter alone says no.
        app.on_event(key(KeyCode::Enter));
        assert!(in_list(&app));
        assert!(drain(&mut commands).is_empty());

        app.on_event(key(KeyCode::Delete));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let [
            MatrixCmd::Devices(DevicesCmd::SignOut {
                request,
                device_id,
                password: None,
            }),
        ] = sent.as_slice()
        else {
            panic!("{sent:?}");
        };
        assert_eq!(device_id, "PHONEDEVICE");
        find(&screen(&mut app, &mut terminal), "Asking the server…");
        // Nothing more is sent while the server is asked.
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());

        app.on_matrix(devices(DevicesEvent::SignedOut {
            request: *request,
            outcome: SignOutOutcome::NeedsPassword,
        }));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_sign_out_password", text);
        find(&text, "(PHONEDEVICE): the server asks for your");
        // No password, nothing sent.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        type_text(&mut app, "hunter2");
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("hunter2"));
        assert!(!format!("{:?}", app.modal).contains("hunter2"));
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let [
            MatrixCmd::Devices(DevicesCmd::SignOut {
                request,
                device_id,
                password: Some(password),
            }),
        ] = sent.as_slice()
        else {
            panic!("{sent:?}");
        };
        assert_eq!(
            (device_id.as_str(), password.as_str()),
            ("PHONEDEVICE", "hunter2")
        );
        assert!(!format!("{sent:?}").contains("hunter2"));
        // The popup no longer has it.
        assert!(sign_out_stage(&app).password.as_ref().unwrap().is_empty());

        // Wrong: said so, the field is back and empty, and nothing was tried again.
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request: *request,
            outcome: SignOutOutcome::WrongPassword,
        }));
        assert!(drain(&mut commands).is_empty());
        let text = screen(&mut app, &mut terminal);
        find(&text, "The server did not accept that password.");
        assert!(sign_out_stage(&app).password.as_ref().unwrap().is_empty());
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());

        type_text(&mut app, "right");
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let [MatrixCmd::Devices(DevicesCmd::SignOut { request, .. })] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request: *request,
            outcome: SignOutOutcome::Done,
        }));
        assert!(in_list(&app));
        assert_eq!(toast(&app), "Signed out Element Android (PHONEDEVICE)");
    }

    /// Selects the phone and confirms signing it out; returns the request's number.
    fn ask_to_sign_out(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Delete));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        match drain(commands).as_slice() {
            [MatrixCmd::Devices(DevicesCmd::SignOut { request, .. })] => *request,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn signing_out_without_a_password_stage_points_to_the_web_and_fakes_nothing() {
        let (mut app, mut terminal, mut commands) = with_sessions();
        let request = ask_to_sign_out(&mut app, &mut commands);
        let url = "https://account.example.org/account/?action=org.matrix.device_delete&device_id=PHONEDEVICE";
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::Web {
                url: Some(url.into()),
            },
        }));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_sign_out_web", text);
        find(&text, "This server takes no password for this");
        find(&text, "https://account.example.org/account/");
        // The page opens only when chosen; Enter alone goes back.
        let _ = app.take_opened();
        let (col, row) = find(&text, " Open in browser ");
        app.on_event(click(col + 1, row));
        assert_eq!(app.take_opened(), [url.to_owned()]);
        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Enter));
        assert!(in_list(&app));
        assert!(app.take_opened().is_empty());

        // No page either: a plain explanation, and nothing to press but Back.
        let request = ask_to_sign_out(&mut app, &mut commands);
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::Web { url: None },
        }));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_sign_out_no_web", text);
        find(&text, "Nothing was changed.");
        assert!(!text.contains("Open in browser"));
        assert!(!text.contains("Password"));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert!(in_list(&app));
        assert!(drain(&mut commands).is_empty());

        // A failure is shown, and asking again is possible.
        let request = ask_to_sign_out(&mut app, &mut commands);
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::Failed("Could not sign the session out: offline".into()),
        }));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Could not sign the session out: offline");
        find(&text, " Sign out ");
    }

    #[test]
    fn answers_for_a_sign_out_that_was_left_are_told_but_change_nothing() {
        let (mut app, _terminal, mut commands) = with_sessions();
        let request = ask_to_sign_out(&mut app, &mut commands);
        // Left while the server is asked.
        app.on_event(key(KeyCode::Esc));
        assert!(in_list(&app));
        // The server asking for a password opens nothing.
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::NeedsPassword,
        }));
        assert!(in_list(&app));
        assert_eq!(toast(&app), "");
        // Another sign-out is being confirmed: the old answer does not answer it.
        app.on_event(key(KeyCode::Delete));
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::WrongPassword,
        }));
        assert!(sign_out_stage(&app).password.is_none());
        assert!(toast(&app).contains("password was not accepted"));
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::Done,
        }));
        assert!(sign_out_stage(&app).request.is_none());
        assert_eq!(toast(&app), "The session was signed out");
        // With the popup closed altogether.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::Failed("Could not sign the session out: no".into()),
        }));
        assert_eq!(toast(&app), "Could not sign the session out: no");
        assert!(app.modal.is_none());
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn another_session_is_verified_only_where_that_can_work() {
        let (mut app, _terminal, mut commands) = with_sessions();
        // Without keys there is nothing to verify.
        app.on_event(key(KeyCode::End));
        app.on_event(key(KeyCode::Char('v')));
        assert!(toast(&app).contains("no encryption keys"));
        assert!(in_list(&app));
        // This device is verified, that one is not: ask it.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Char('v')));
        let sent = drain(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Verification(VerifyCmd::RequestDevice { device_id })]
                    if device_id == "PHONEDEVICE"
            ),
            "{sent:?}"
        );
        assert!(app.modal.is_none());

        // Both verified: they may verify each other again. That is how a session that
        // lacks the signing keys gets them.
        let (mut app, _terminal, mut commands) = with_sessions();
        let mut list = sessions();
        list.sessions[1].trust = SessionTrust::Verified;
        app.on_matrix(listed(&app, Ok(list)));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char('v')));
        let sent = drain(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Verification(VerifyCmd::RequestDevice { device_id })]
                    if device_id == "PHONEDEVICE"
            ),
            "{sent:?}"
        );
        assert!(app.modal.is_none());
        app.perform(Action::Setting(Setting::Sessions));
        drain(&mut commands);
        let mut list = sessions();
        list.sessions[1].trust = SessionTrust::Verified;
        app.on_matrix(listed(&app, Ok(list)));
        app.on_event(key(KeyCode::Down));
        // This device is not verified: a verified one can vouch for it...
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::NotSetUp,
        )));
        app.on_event(key(KeyCode::Char('v')));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Verification(VerifyCmd::RequestDevice { .. })]
        ));
        // ...an unverified one cannot.
        app.perform(Action::Setting(Setting::Sessions));
        drain(&mut commands);
        app.on_matrix(listed(&app, Ok(sessions())));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char('v')));
        assert!(
            toast(&app).contains("not verified itself"),
            "{}",
            toast(&app)
        );
        assert!(drain(&mut commands).is_empty());
        // On this device's own row: the usual way to verify this device.
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Char('v')));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Verification(VerifyCmd::Request)]
        ));

        // Verified, but without the signing keys: it cannot vouch for an unverified
        // session, and a verified one can give it the keys.
        let (mut app, _terminal, mut commands) = with_sessions();
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: false,
            master_key: false,
            ..security(
                DeviceTrust::Verified,
                BackupStatus::Inactive,
                RecoveryStatus::NotSetUp,
            )
        }));
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Char('v')));
        assert!(
            toast(&app).contains("lacks your signing keys"),
            "{}",
            toast(&app)
        );
        assert!(drain(&mut commands).is_empty());
        let mut list = sessions();
        list.sessions[1].trust = SessionTrust::Verified;
        app.on_matrix(listed(&app, Ok(list)));
        app.on_event(key(KeyCode::Char('v')));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Verification(VerifyCmd::RequestDevice { .. })]
        ));
    }

    #[test]
    fn key_backup_status_and_the_recovery_key() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::F(2)));
        drain(&mut commands);
        // The row is below the edge of a window this low: up from the first row
        // wraps to the last ones and the menu scrolls to them.
        app.on_event(key(KeyCode::Up));
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Key backup");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Keys(_))));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Devices(DevicesCmd::Watch(Some(_)))]
        ));
        app.on_matrix(backed(&app, present(1234), BackupUpload::Idle));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("keys_popup_ok", text);
        find(
            &text,
            "The server has a key backup (version 7): 1234 message keys.",
        );
        find(&text, "No keys are waiting to be uploaded.");
        // Nothing to unlock: the key is not asked for.
        app.on_event(key(KeyCode::Char('k')));
        assert!(on_status(&app));
        assert!(
            toast(&app).starts_with("Nothing to unlock"),
            "{}",
            toast(&app)
        );

        // A device that still needs the key: say so, and take it.
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::NeedsKey,
        )));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("keys_popup_needs_key", text);
        find(
            &text,
            "This device cannot read the backup: enter your recovery",
        );
        let (col, row) = find(&text, " Enter recovery key ");
        app.on_event(click(col + 1, row));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        type_text(&mut app, "EsTj 1234");
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        assert!(
            matches!(sent.as_slice(), [MatrixCmd::Recover { key }] if key.as_str() == "EsTj 1234"),
            "{sent:?}"
        );
        app.on_tick();
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Devices(DevicesCmd::Watch(None))]
        ));

        // No backup and no recovery: what to do is said, nothing is offered.
        app.on_matrix(MatrixEvent::RecoverResult(Err("no".into())));
        app.on_event(key(KeyCode::Esc));
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Inactive,
            RecoveryStatus::NotSetUp,
        )));
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Unknown));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("keys_popup_nothing", text);
        find(&text, "There is no key backup on the server");
        // Enter is "Close" until the focus is moved.
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        app.perform(Action::Setting(Setting::KeyBackup));
        // The first button sets recovery up instead.
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert!(set_up_form(&mut app).is_some());
        app.on_event(key(KeyCode::Esc));
        assert!(on_status(&app));
        app.on_event(key(KeyCode::Char('k')));
        assert!(toast(&app).contains("no recovery key"), "{}", toast(&app));
    }

    // ----- setting up recovery, a new key, the key page, the hint -----------------------

    /// What a made-up recovery key looks like.
    const RECOVERY_KEY: &str = "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC";

    /// A recovery key that was wrapped where it was copied from comes in several lines:
    /// all of it is the key, wherever one is asked for. What is not one keeps to its first
    /// line.
    #[test]
    fn a_recovery_key_pasted_over_several_lines_is_put_together() {
        let (one, two) = RECOVERY_KEY.split_at(30);
        let (one, two) = (one.trim(), two.trim());
        let wrapped = [
            format!("{one}\n{two}"),
            format!("  {one}\r\n  {two}\r\n"),
            format!("{one}\r{two}"),
            format!("\n{RECOVERY_KEY}\n"),
            format!(" \r\n\r\n{one}\n\n\t{two}\n \n"),
        ];
        let mut wrong = Vec::new();
        for (at, text) in wrapped.iter().enumerate() {
            let (mut app, _terminal, mut commands) = connected();
            drain(&mut commands);
            app.modal = Some(Modal::Recovery(crate::modal::RecoveryForm::default()));
            app.on_event(InputEvent::Paste(text.clone()));
            app.on_event(key(KeyCode::Enter));
            let sent = drain(&mut commands);
            if !matches!(sent.as_slice(), [MatrixCmd::Recover { key }] if key.as_str() == RECOVERY_KEY)
            {
                wrong.push(("the recovery key", at));
            }

            let form = crate::catching::CatchForm::open(Some(crate::matrix::Catching::Off));
            app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
                stage: KeysStage::Catch(form),
                focus: None,
            })));
            app.on_event(InputEvent::Paste(text.clone()));
            app.on_event(key(KeyCode::Enter));
            let sent = drain(&mut commands);
            if !matches!(
                sent.as_slice(),
                [MatrixCmd::Devices(DevicesCmd::Catch {
                    command: crate::matrix::CatchCmd::On { key, .. },
                    ..
                })] if key.as_str() == RECOVERY_KEY
            ) {
                wrong.push(("the key to catch messages with", at));
            }
        }
        assert!(wrong.is_empty(), "not the whole key: {wrong:?}");
    }

    fn set_up_form(app: &mut App) -> Option<&mut crate::recovery::SetUpForm> {
        match &mut app.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::SetUp(form) => Some(form),
                _ => None,
            },
            _ => None,
        }
    }

    fn shown_key(app: &mut App) -> Option<&mut crate::recovery::ShownKey> {
        match &mut app.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Key(shown) => Some(shown),
                _ => None,
            },
            _ => None,
        }
    }

    /// The guard time is over (rather than waited for).
    fn arm(app: &mut App) {
        if let Some(form) = set_up_form(app) {
            form.armed_at = None;
        }
        if let Some(shown) = shown_key(app) {
            shown.shown_at = crate::time::Instant::now()
                .checked_sub(crate::recovery::KEY_GUARD)
                .unwrap();
        }
    }

    /// Says yes to a new key, on the page that asks and on the one that asks again.
    fn new_key(app: &mut App) {
        for step in ["Ask", "Sure"] {
            let form = set_up_form(app).expect("the question");
            assert!(format!("{form:?}").contains(step), "{form:?}");
            arm(app);
            app.on_event(key(KeyCode::Tab));
            app.on_event(key(KeyCode::Enter));
        }
    }

    fn recovery(request: u64, outcome: crate::matrix::RecoveryOutcome) -> MatrixEvent {
        devices(DevicesEvent::Recovery { request, outcome })
    }

    fn done(reset_left: bool) -> crate::matrix::RecoveryOutcome {
        crate::matrix::RecoveryOutcome::Done {
            key: crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned()),
            old_key_left: reset_left,
        }
    }

    /// An account without recovery and without a backup, on a verified device that has
    /// all of its signing keys (it made them).
    fn without_recovery() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, _, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Inactive,
            RecoveryStatus::NotSetUp,
        )));
        drain(&mut commands);
        // The smallest screen popups are made for.
        let terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        (app, terminal, commands)
    }

    /// The request a set-up (or new key) step sent, if it sent one.
    fn sent_recovery(commands: &mut UnboundedReceiver<MatrixCmd>) -> Option<(u64, Option<String>)> {
        drain(commands)
            .into_iter()
            .find_map(|command| match command {
                MatrixCmd::Devices(DevicesCmd::SetUpRecovery { request, password }) => Some((
                    request,
                    password.map(|password| password.as_str().to_owned()),
                )),
                MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { request, .. }) => {
                    Some((request, None))
                }
                _ => None,
            })
    }

    #[test]
    fn recovery_is_set_up_from_the_key_backup_popup_with_the_password_when_asked() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Unknown));
        drain(&mut commands);
        let text = screen(&mut app, &mut terminal);
        find(&text, " Set up recovery… ");
        find(&text, "s set up recovery");
        app.on_event(key(KeyCode::Char('s')));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("recovery_set_up_ask", text);
        find(&text, "and gives you a recovery key");
        // Enter on "Set up".
        app.on_event(key(KeyCode::Enter));
        let (request, password) = sent_recovery(&mut commands).expect("set up asked for");
        assert_eq!(password, None);
        find(
            &screen(&mut app, &mut terminal),
            "Setting up key backup and recovery…",
        );
        // Under way: Enter does nothing more, and nothing else can be set up.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent_recovery(&mut commands), None);
        assert_eq!(
            app.palette_context().recovery_set_up_refused,
            Some("under way")
        );
        // The server wants the password.
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::NeedsPassword { rejected: false },
        ));
        arm(&mut app);
        let text = screen(&mut app, &mut terminal);
        find(&text, "asks for your account password");
        type_text(&mut app, "hunter2");
        assert!(!screen(&mut app, &mut terminal).contains("hunter2"));
        app.on_event(key(KeyCode::Enter));
        let (request, password) = sent_recovery(&mut commands).expect("set up again");
        assert_eq!(password.as_deref(), Some("hunter2"));
        // Not that one: asked again, and nothing is left of what was typed.
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::NeedsPassword { rejected: true },
        ));
        arm(&mut app);
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("recovery_set_up_password", text);
        find(&text, "That password was not accepted.");
        assert_eq!(
            set_up_form(&mut app).unwrap().password().unwrap().as_str(),
            ""
        );
        type_text(&mut app, "right one");
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up once more");
        // Done: the key, in its groups, on a page of its own.
        app.on_matrix(recovery(request, done(false)));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("recovery_key_shown", text);
        find(&text, "EsTx Test Key1 2345 6789");
        find(&text, " I've saved it ");
        assert!(!text.contains("Esc"), "{text}");
        assert!(app.devices.recovery_request.is_none());
    }

    #[test]
    fn the_recovery_key_stays_until_the_user_says_it_is_saved() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        screen(&mut app, &mut terminal);
        // Neither Esc, nor quitting, nor another popup, nor a click beside it.
        app.on_event(key(KeyCode::Esc));
        assert!(shown_key(&mut app).is_some());
        assert_eq!(toast(&app), super::super::recovery::SAVE_FIRST);
        app.perform(Action::Quit);
        assert!(!app.should_quit);
        app.on_event(key(KeyCode::F(2)));
        app.perform(Action::Setting(Setting::Sessions));
        assert!(shown_key(&mut app).is_some());
        app.on_event(click(0, 0));
        assert!(shown_key(&mut app).is_some());
        // "I've saved it" right as the key appeared: a key or a tap meant for what was
        // there before does not throw it away.
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, " I've saved it ");
        app.on_event(click(col + 1, row));
        assert!(shown_key(&mut app).is_some());
        // Copy: the key, as it is, to the clipboard.
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(
            app.pending_copy.take().as_deref().map(String::as_str),
            Some(RECOVERY_KEY)
        );
        find(&screen(&mut app, &mut terminal), "Copied.");
        // Nothing of the key in the app's own description of itself.
        let state = format!("{app:?}");
        for part in ["EsTx", "Key1", "zABC"] {
            assert!(!state.contains(part), "{part} in the app's Debug output");
        }
        arm(&mut app);
        // (The note moved the button.)
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, " I've saved it ");
        app.on_event(click(col + 1, row));
        assert!(on_status(&app));
        assert!(
            toast(&app).starts_with("Recovery is set up."),
            "{}",
            toast(&app)
        );
        // The key is gone with its page.
        assert!(app.devices.pending_key.is_none());
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("EsTx"), "{text}");
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.perform(Action::Quit);
        assert!(app.should_quit);
    }

    #[test]
    fn the_recovery_key_is_saved_to_a_file_the_user_names_or_downloaded_in_the_browser() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        app.on_event(key(KeyCode::Char('s')));
        // The download folder and a name with the date are offered.
        let field = &mut shown_key(&mut app).unwrap().save.as_mut().unwrap().path;
        let path = field.as_str().to_owned();
        assert!(path.contains("matrix-rat-recovery-key-"), "{path}");
        assert!(path.ends_with(".txt"), "{path}");
        // (One that is the same on every machine and every day, for the picture.)
        *field = crate::lineedit::LineEdit::from("~/Downloads/recovery-key.txt");
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("recovery_key_save", text);
        // Esc steps back to the key; the key stays.
        app.on_event(key(KeyCode::Esc));
        assert!(shown_key(&mut app).unwrap().save.is_none());
        app.on_event(key(KeyCode::Char('s')));
        let field = &mut shown_key(&mut app).unwrap().save.as_mut().unwrap().path;
        *field = crate::lineedit::LineEdit::from("/somewhere/safe/my key.txt");
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let save = sent.iter().find_map(|command| match command {
            MatrixCmd::Devices(DevicesCmd::SaveRecoveryKey {
                request,
                dir,
                name,
                text,
            }) => Some((
                *request,
                dir.clone(),
                name.clone(),
                text.as_str().to_owned(),
            )),
            _ => None,
        });
        let (request, dir, name, file) = save.expect("the key file asked for");
        assert_eq!(dir, std::path::PathBuf::from("/somewhere/safe"));
        assert_eq!(name, "my key.txt");
        assert!(file.contains(RECOVERY_KEY), "{file}");
        assert!(file.contains("@alice:example.org"), "{file}");
        find(&screen(&mut app, &mut terminal), "Saving…");
        // Written (under another name: that one was taken).
        app.on_matrix(devices(DevicesEvent::RecoveryKeySaved {
            request,
            result: Ok("/somewhere/safe/my key (1).txt".into()),
        }));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Saved to /somewhere/safe/my key (1).txt.");
        // What is left to do has the focus, and still waits for the guard time.
        assert_eq!(shown_key(&mut app).unwrap().focused(), Click::KeySaved);
        // A failure says why and keeps the field.
        app.on_event(key(KeyCode::Char('s')));
        app.on_event(key(KeyCode::Enter));
        let request = app.devices.next_request;
        app.on_matrix(devices(DevicesEvent::RecoveryKeySaved {
            request,
            result: Err("Could not save the file: read-only".into()),
        }));
        find(&screen(&mut app, &mut terminal), "read-only");
        assert!(shown_key(&mut app).unwrap().save.is_some());

        // The browser downloads it.
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        app.take_os_requests();
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, " Save as .txt… ");
        app.on_event(click(col + 1, row));
        let download = app
            .take_os_requests()
            .into_iter()
            .find_map(|request| match request {
                // As a secret: its text is wiped once the browser has it.
                crate::app::OsRequest::DownloadSecret { name, text } => Some((name, text)),
                _ => None,
            });
        let (name, text) = download.expect("a download");
        assert!(name.starts_with("matrix-rat-recovery-key-"), "{name}");
        assert!(text.contains(RECOVERY_KEY));
        assert!(shown_key(&mut app).unwrap().save.is_none());
        find(&screen(&mut app, &mut terminal), "Downloaded as");
    }

    /// Whoever saves the recovery key needs its file most where the session ends just then,
    /// before the browser had its turn.
    #[test]
    fn a_recovery_key_being_saved_as_the_session_ends_is_saved() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        app.take_os_requests();
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, " Save as .txt… ");
        app.on_event(click(col + 1, row));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let saves = app.take_os_requests().into_iter().any(|asked| {
            matches!(asked, crate::app::OsRequest::DownloadSecret { text, .. }
                if text.contains(RECOVERY_KEY))
        });
        assert!(saves);
    }

    #[test]
    fn setting_up_and_a_new_key_are_greyed_with_the_reason() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        // A backup made by another app without recovery: not replaced from here.
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_matrix(backed(&app, present(12), BackupUpload::Unknown));
        let text = screen(&mut app, &mut terminal);
        find(&text, "does not replace it");
        app.on_event(key(KeyCode::Char('s')));
        assert!(on_status(&app));
        assert!(
            toast(&app).contains("does not replace it"),
            "{}",
            toast(&app)
        );
        assert_eq!(sent_recovery(&mut commands), None);
        let context = app.palette_context();
        assert_eq!(
            context.recovery_set_up_refused,
            Some("a backup from another app is there")
        );
        assert_eq!(
            context.recovery_reset_refused,
            Some("recovery is not set up")
        );
        // Set up, on a device that is not verified: no new key from here.
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::Ready,
        )));
        assert_eq!(
            app.palette_context().recovery_reset_refused,
            Some("this device is not verified")
        );
        app.perform(Action::Devices(Click::ResetRecoveryKey));
        assert!(on_status(&app));
        assert!(
            toast(&app).starts_with("This device is not verified"),
            "{}",
            toast(&app)
        );
        // The entries in the command palette say the same.
        let palette = crate::palette::Palette::open(app.palette_context());
        let entry = |click| {
            palette
                .entries
                .iter()
                .find(|entry| {
                    entry.target == crate::palette::Target::Action(Action::Devices(click))
                })
                .expect("the entry")
        };
        let reset = entry(Click::ResetRecoveryKey);
        assert_eq!(reset.title, "Reset recovery key…");
        assert!(!reset.enabled);
        assert_eq!(reset.hint.as_deref(), Some("this device is not verified"));
        let set_up = entry(Click::SetUpRecovery);
        assert!(!set_up.enabled);
        assert_eq!(set_up.hint.as_deref(), Some("set up already"));
        // Not known yet: nothing is offered.
        app.verify.security = None;
        assert_eq!(
            app.palette_context().recovery_set_up_refused,
            Some("status not known yet")
        );
    }

    #[test]
    fn a_new_recovery_key_is_made_on_a_verified_device_and_shown_in_the_same_popup() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        let mut terminal_small = Terminal::new(TestBackend::new(80, 24)).unwrap();
        app.perform(Action::Setting(Setting::KeyBackup));
        let text = screen(&mut app, &mut terminal);
        find(&text, " Reset recovery key… ");
        app.on_event(key(KeyCode::Char('r')));
        let text = screen(&mut app, &mut terminal_small);
        insta::assert_snapshot!("recovery_reset_ask", text);
        find(&text, "key stops working, on every device");
        new_key(&mut app);
        let (request, password) = sent_recovery(&mut commands).expect("a new key asked for");
        assert_eq!(password, None);
        find(
            &screen(&mut app, &mut terminal),
            "Making a new recovery key…",
        );
        // The old copies could not all be taken off: said on the key page and after.
        app.on_matrix(recovery(request, done(true)));
        let text = screen(&mut app, &mut terminal_small);
        find(&text, "Your new recovery key");
        find(&text, "the old key may still open them");
        arm(&mut app);
        shown_key(&mut app).unwrap().focus = 2;
        app.on_event(key(KeyCode::Enter));
        assert!(on_status(&app));
        assert!(
            toast(&app).contains("old one may still open"),
            "{}",
            toast(&app)
        );
    }

    /// The letters of the status page are shortcuts, and one of them asks for a new recovery
    /// key: a word that was meant for something else, and its Enter, replace no key, however
    /// slowly they are typed.
    #[test]
    fn a_word_and_an_enter_in_the_key_window_replace_no_recovery_key() {
        let words = ('a'..='z').map(String::from).chain(
            ["remember", "for", "error", "her"]
                .into_iter()
                .map(str::to_owned),
        );
        for word in words {
            for slowly in [false, true] {
                let (mut app, _terminal, mut commands) = with_recovery();
                app.perform(Action::Setting(Setting::KeyBackup));
                assert!(on_status(&app));
                for _ in 0..3 {
                    for code in word.chars().map(KeyCode::Char).chain([KeyCode::Enter]) {
                        if slowly {
                            arm(&mut app);
                        }
                        app.on_event(key(code));
                    }
                }
                let sent = drain(&mut commands);
                assert!(
                    !sent.iter().any(|command| matches!(
                        command,
                        MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { .. })
                    )),
                    "{word}, slowly: {slowly}: {sent:?}"
                );
            }
        }
    }

    /// A key that is there is replaced after two questions only. The second says what is lost,
    /// an Enter alone keeps the old key at both, and no answer counts in the first moment.
    #[test]
    fn a_new_recovery_key_is_asked_for_twice() {
        let (mut app, mut terminal, mut commands) = with_recovery();
        let focused = |app: &mut App| set_up_form(app).and_then(|form| form.focused());
        app.perform(Action::Devices(Click::ResetRecoveryKey));
        assert_eq!(focused(&mut app), Some(Click::Cancel));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        let text = screen(&mut app, &mut terminal);
        find(&text, "takes the place of the one you have");
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        let mut small = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let text = screen(&mut app, &mut small);
        insta::assert_snapshot!("recovery_reset_sure", text);
        find(&text, "The recovery key you have now stops working");
        // At once, on the yes: not yet. Later, without a move: the old key is kept.
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(focused(&mut app), Some(Click::Confirm));
        app.on_event(key(KeyCode::BackTab));
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(on_status(&app));
        assert_eq!(sent_recovery(&mut commands), None);

        // Both answered with yes. Where it did not work, an Enter goes back.
        app.perform(Action::Devices(Click::ResetRecoveryKey));
        new_key(&mut app);
        let (request, _) = sent_recovery(&mut commands).expect("a new key asked for");
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::Failed("timed out".into()),
        ));
        arm(&mut app);
        assert_eq!(focused(&mut app), Some(Click::Cancel));
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::Enter));
        assert!(sent_recovery(&mut commands).is_some(), "tried again");

        // The first key needs one yes, at once.
        let (mut app, _terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        assert!(sent_recovery(&mut commands).is_some());
    }

    /// Nor does a click on yes count in the first moment, on either of the two pages.
    #[test]
    fn a_click_on_yes_to_a_new_recovery_key_counts_after_the_first_moment() {
        let (mut app, _terminal, mut commands) = with_recovery();
        app.perform(Action::Devices(Click::ResetRecoveryKey));
        for step in ["Ask", "Sure"] {
            for armed in [false, true] {
                let form = set_up_form(&mut app).expect("the question");
                assert!(form.reset && format!("{form:?}").contains(step), "{form:?}");
                assert_eq!(sent_recovery(&mut commands), None, "{step}");
                if armed {
                    arm(&mut app);
                }
                app.perform(Action::Devices(Click::Confirm));
            }
        }
        assert!(sent_recovery(&mut commands).is_some());
    }

    #[test]
    fn a_failed_set_up_says_why_and_can_be_tried_again() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::Failed("Could not set up recovery: timed out".into()),
        ));
        let text = screen(&mut app, &mut terminal);
        find(&text, "timed out");
        find(&text, " Try again ");
        // Right as the answer came: Enter does not count yet.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent_recovery(&mut commands), None);
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("tried again");
        // A server with an account service: its page, opened on request.
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::Web {
                url: Some(
                    "https://account.example.org/?action=org.matrix.cross_signing_reset".into(),
                ),
            },
        ));
        arm(&mut app);
        let text = screen(&mut app, &mut terminal);
        find(&text, "Approve your new encryption identity");
        app.take_os_requests();
        app.on_event(key(KeyCode::Enter));
        assert!(app.take_os_requests().iter().any(|request| matches!(
            request,
            crate::app::OsRequest::Open(url) if url.starts_with("https://account.example.org/")
        )));
        // A backup turned up meanwhile: nothing was changed, and the way back is all.
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("tried again");
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::BackupExists,
        ));
        arm(&mut app);
        let text = screen(&mut app, &mut terminal);
        find(&text, "Nothing was changed.");
        app.on_event(key(KeyCode::Enter));
        assert!(on_status(&app));
    }

    #[test]
    fn the_hint_after_login_shows_once_and_not_now_puts_it_away() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.on_tick();
        assert!(app.modal.is_none());
        // The worker found neither recovery nor a backup, and no earlier answer.
        app.on_matrix(devices(DevicesEvent::RecoveryHint));
        // Not over another popup: it waits.
        app.on_event(key(KeyCode::F(2)));
        app.on_tick();
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        app.on_event(key(KeyCode::Esc));
        // Nor while the user is typing.
        app.on_tick();
        assert!(app.modal.is_none());
        app.verify.last_key = None;
        app.on_tick();
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("recovery_hint", text);
        find(&text, "Your account has no key backup.");
        find(&text, " Not now ");
        // An Enter meant for the chat, right as it came, does not set anything up.
        app.on_event(key(KeyCode::Enter));
        assert!(set_up_form(&mut app).is_some());
        assert_eq!(sent_recovery(&mut commands), None);
        // Not now: put away for this login, and not shown again.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        let sent = drain(&mut commands);
        assert!(
            sent.iter().any(|command| matches!(
                command,
                MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint)
            )),
            "{sent:?}"
        );
        app.on_tick();
        assert!(app.modal.is_none());

        // Taken up: it goes too, and leads to the set-up.
        let (mut app, _terminal, mut commands) = without_recovery();
        app.on_matrix(devices(DevicesEvent::RecoveryHint));
        app.on_tick();
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        assert!(
            sent.iter().any(|command| matches!(
                command,
                MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint)
            ))
        );
        assert!(sent.iter().any(|command| matches!(
            command,
            MatrixCmd::Devices(DevicesCmd::SetUpRecovery { password: None, .. })
        )));

        // Recovery set up elsewhere meanwhile: no hint.
        let (mut app, _terminal, _commands) = without_recovery();
        app.on_matrix(devices(DevicesEvent::RecoveryHint));
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        )));
        app.on_tick();
        assert!(app.modal.is_none());
    }

    /// Recovery set up and ready, on a verified device: a new key can be made here.
    fn with_recovery() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, terminal, mut commands) = without_recovery();
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        )));
        drain(&mut commands);
        (app, terminal, commands)
    }

    /// C3-12: asked to confirm a logout, the settings say what it loses beyond the
    /// row's hint: messages not sent yet, and, where key backup is not on, what lets
    /// encrypted messages read here open again.
    #[test]
    fn a_logout_to_confirm_says_what_it_loses() {
        let (mut app, mut terminal, _commands) = with_recovery();
        app.modal = Some(Modal::Settings(crate::modal::SettingsMenu::select_on(
            Setting::Logout,
            false,
            app.platform,
        )));
        let arm = |app: &mut App, armed: bool| {
            app.set_window_asks(armed.then_some(crate::app::question::About::Logout));
        };
        // Backed up, nothing waiting: the hint as ever.
        arm(&mut app, true);
        app.on_matrix(MatrixEvent::Queued {
            request: None,
            queued: crate::matrix::Queued::Nothing,
            drafts: Vec::new(),
        });
        assert_eq!(app.logout_losses(), None);
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Ends this session"), "{text}");

        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Inactive,
            RecoveryStatus::NotSetUp,
        )));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Key backup is not on"), "{text}");
        // Not before Log out is chosen once.
        arm(&mut app, false);
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("Key backup is not on"), "{text}");
        arm(&mut app, true);

        let room = app.rooms.iter_mut().find(|room| room.id == ROOM).unwrap();
        room.messages.push(Message {
            state: crate::model::SendState::Failed,
            ..Message::default()
        });
        let text = screen(&mut app, &mut terminal);
        assert!(
            text.contains("Some messages are not sent yet, and key backup is"),
            "{text}"
        );
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        )));
        let text = screen(&mut app, &mut terminal);
        assert!(
            text.contains("Some messages are not sent yet: logging out drops"),
            "{text}"
        );
        // Stores set aside at earlier logins of the account go with a logout: said too.
        app.on_matrix(MatrixEvent::EarlierStores(2));
        assert!(
            app.logout_losses()
                .is_some_and(|text| text.contains("also deletes the 2 stores kept here")),
            "{:?}",
            app.logout_losses()
        );
        app.rooms
            .iter_mut()
            .for_each(|room| room.messages.retain(|message| !message.failed_any()));
        app.on_matrix(MatrixEvent::EarlierStores(1));
        let text = screen(&mut app, &mut terminal);
        assert!(
            text.contains("Logging out also deletes the store kept"),
            "{text}"
        );
        // A session's end forgets the count.
        app.reset_session();
        assert_eq!(app.earlier_stores, 0);
    }

    fn key_confirmed(sent: &[MatrixCmd]) -> bool {
        sent.iter()
            .any(|command| matches!(command, MatrixCmd::Devices(DevicesCmd::KeyConfirmed)))
    }

    /// The app ended before "I've saved it" (C3-4): at the next start the worker says
    /// so, and the app offers a new key, "I have it" or later. Only "I have it" and a
    /// new key said to be saved stop the next start from asking.
    #[test]
    fn a_key_never_said_to_be_saved_is_offered_anew() {
        let (mut app, mut terminal, mut commands) = with_recovery();
        app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
        app.verify.last_key = None;
        app.on_tick();
        let text = screen(&mut app, &mut terminal);
        find(
            &text,
            "matrix-rat closed before you said your recovery key was saved",
        );
        find(&text, " Make a new key ");
        find(&text, " I have it ");
        find(&text, " Later ");
        // An Enter right as it came does nothing.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent_recovery(&mut commands), None);
        // Later: closed, nothing remembered, and not again in this session.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(!key_confirmed(&drain(&mut commands)));
        app.on_tick();
        assert!(app.modal.is_none());
        // Until then the status page does not say that the key unlocks anything.
        let unsaved = "! Recovery is set up, but you have not said";
        let ready = "✓ Recovery is set up: your recovery key";
        app.perform(Action::Setting(Setting::KeyBackup));
        let text = screen(&mut app, &mut terminal);
        find(&text, unsaved);
        find(&text, "Reset recovery key…");
        assert!(!text.contains(ready), "{text}");

        // I have it: no start asks again.
        let (mut app, mut terminal, mut commands) = with_recovery();
        app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
        app.verify.last_key = None;
        app.on_tick();
        arm(&mut app);
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(key_confirmed(&drain(&mut commands)));
        app.perform(Action::Setting(Setting::KeyBackup));
        find(&screen(&mut app, &mut terminal), ready);

        // A new key: made, shown, and once said to be saved, no start asks again.
        let (mut app, mut terminal, mut commands) = with_recovery();
        app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
        app.verify.last_key = None;
        app.on_tick();
        // An Enter alone is "Later" here.
        assert_eq!(
            set_up_form(&mut app).and_then(|form| form.focused()),
            Some(Click::Cancel)
        );
        new_key(&mut app);
        let sent = drain(&mut commands);
        let request = sent
            .iter()
            .find_map(|command| match command {
                MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { request, .. }) => Some(*request),
                _ => None,
            })
            .expect("a new key asked for");
        assert!(!key_confirmed(&sent));
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::Done {
                key: crate::matrix::RecoveryKey::new(
                    "EsTx Abcd Efgh Ijkl Mnop Qrst Uvwx Yzab Cdef Ghij Klmn Opqr".to_owned(),
                ),
                old_key_left: false,
            },
        ));
        assert!(shown_key(&mut app).is_some());
        arm(&mut app);
        app.devices_click(Click::KeySaved);
        assert!(shown_key(&mut app).is_none());
        assert!(key_confirmed(&drain(&mut commands)));
        app.modal = None;
        app.perform(Action::Setting(Setting::KeyBackup));
        find(&screen(&mut app, &mut terminal), ready);

        // Where no new key can be made here (an unverified device), it is not offered.
        let (mut app, _terminal, _commands) = without_recovery();
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Enabled,
            RecoveryStatus::Ready,
        )));
        app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
        app.verify.last_key = None;
        app.on_tick();
        assert!(app.modal.is_none());
    }

    #[test]
    fn a_recovery_key_on_screen_is_shown_again_after_the_login_is_renewed() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        // The server ended the login (the device stays): the form takes the key's place.
        app.on_matrix(MatrixEvent::NeedReauth {
            target: crate::matrix::ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:example.org".into(),
                device_id: "DEV1".into(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            reason: "Your session expired.".into(),
        });
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        app.on_tick();
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        // Logged in again: the key comes back, still waiting for "I've saved it".
        app.modal = None;
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        app.on_tick();
        assert!(shown_key(&mut app).is_some());
        find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
        // A login that ends for good takes it along.
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(app.devices.pending_key.is_none());
        assert!(shown_key(&mut app).is_none());
    }

    #[test]
    fn a_recovery_key_that_comes_behind_another_popup_is_shown_when_it_closes() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        // Esc while it is under way: back, and the request goes on.
        app.on_event(key(KeyCode::Esc));
        assert!(on_status(&app));
        find(
            &screen(&mut app, &mut terminal),
            "Under way: the recovery key is shown",
        );
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::F(2)));
        app.on_matrix(recovery(request, done(false)));
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        assert!(
            toast(&app).starts_with("Your recovery key is ready"),
            "{}",
            toast(&app)
        );
        assert!(format!("{:?}", app.devices).contains("pending_key: true"));
        app.on_tick();
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        app.on_event(key(KeyCode::Esc));
        app.on_tick();
        assert!(shown_key(&mut app).is_some());
        assert!(app.devices.pending_key.is_none());
        find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
    }

    /// The key on screen, from a set-up just done.
    fn key_on_screen() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_matrix(recovery(request, done(false)));
        assert!(shown_key(&mut app).is_some());
        (app, terminal, commands)
    }

    #[test]
    fn a_copy_of_the_key_that_failed_no_longer_says_copied() {
        let (mut app, mut terminal, _commands) = key_on_screen();
        app.on_event(key(KeyCode::Char('c')));
        assert!(app.take_pending_copy().is_some());
        find(&screen(&mut app, &mut terminal), "Copied.");
        // The browser could not put it on the clipboard after all.
        app.on_copy_failed();
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("Copied."), "{text}");
        find(&text, "could not be copied");
        find(&text, "Save it as a .txt file");
        assert_eq!(toast(&app), "Could not copy");
        assert!(shown_key(&mut app).is_some());
    }

    #[test]
    fn a_copy_of_the_key_not_sent_yet_goes_with_the_session() {
        let (mut app, _terminal, _commands) = key_on_screen();
        app.on_event(key(KeyCode::Char('c')));
        assert!(app.pending_copy.is_some());
        // (Wiped as it is dropped: `Zeroizing`.)
        app.reset_session();
        assert!(app.take_pending_copy().is_none());
    }

    /// A tap on the browser's Reload pill (an update is offered): what the app asked.
    fn click_reload(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Vec<OsRequest> {
        // (A toast takes the place of the offer on the status line.)
        app.toast = None;
        screen(app, terminal);
        let pill = app
            .hits
            .rect_of(HitId::UpdateReload)
            .expect("the Reload pill");
        app.take_os_requests();
        app.clicks_apart();
        app.on_event(click(pill.x, pill.y));
        app.take_os_requests()
    }

    #[test]
    fn quitting_while_recovery_is_set_up_asks_once_more() {
        use crate::recovery::LEAVE_AGAIN;
        let (mut app, _terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        sent_recovery(&mut commands).expect("set up asked for");
        // The first Quit waits, and says what a second one does.
        app.perform(Action::Quit);
        assert!(!app.should_quit);
        assert_eq!(
            toast(&app),
            "Recovery is being set up. Quit again to leave anyway: its key would not be \
             shown."
        );
        assert!(app.recovery_at_stake());
        // A second one too late is a first one again.
        let (how, at) = app.devices.leave_asked.expect("asked");
        app.devices.leave_asked = Some((how, at.checked_sub(LEAVE_AGAIN).unwrap()));
        app.toast = None;
        app.perform(Action::Quit);
        assert!(!app.should_quit);
        assert!(toast(&app).contains("Quit again"), "{}", toast(&app));
        // Soon after: the app ends, and the browser would not ask on closing either.
        app.perform(Action::Quit);
        assert!(app.should_quit);
        assert!(!app.recovery_at_stake());
    }

    #[test]
    fn reloading_while_a_new_key_is_made_asks_once_more() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.set_platform(crate::platform::Platform::Browser);
        app.set_update_banner(crate::app::UpdateBanner::Offer);
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_event(key(KeyCode::Char('r')));
        new_key(&mut app);
        sent_recovery(&mut commands).expect("a new key asked for");
        let asked = click_reload(&mut app, &mut terminal);
        assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
        assert_eq!(
            toast(&app),
            "A new recovery key is being made. Reload again to leave anyway: it would not be \
             shown."
        );
        assert!(app.recovery_at_stake());
        assert_eq!(
            app.reload_loses(),
            crate::app::ReloadLoses {
                recovery_key: true,
                ..Default::default()
            }
        );
        // The second one of a double click is no answer.
        app.toast = None;
        screen(&mut app, &mut terminal);
        let pill = app.hits.rect_of(HitId::UpdateReload).unwrap();
        app.click_right_after();
        app.on_event(click(pill.x, pill.y));
        let asked = app.take_os_requests();
        assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
        // The second: the page loads again, and the browser does not ask a third time.
        assert_eq!(
            click_reload(&mut app, &mut terminal),
            vec![OsRequest::ApplyUpdate]
        );
        assert!(!app.recovery_at_stake() && !app.reload_held());
    }

    #[test]
    fn once_the_answer_came_quitting_and_reloading_go_ahead_at_once() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.perform(Action::Quit);
        assert!(!app.should_quit);
        app.on_matrix(recovery(
            request,
            crate::matrix::RecoveryOutcome::Failed("Could not set up recovery".into()),
        ));
        assert!(!app.recovery_at_stake());
        app.perform(Action::Quit);
        assert!(app.should_quit);
        app.set_platform(crate::platform::Platform::Browser);
        app.set_update_banner(crate::app::UpdateBanner::Offer);
        assert_eq!(
            click_reload(&mut app, &mut terminal),
            vec![OsRequest::ApplyUpdate]
        );
    }

    #[test]
    fn the_browser_reloads_only_once_the_recovery_key_is_saved() {
        let (mut app, mut terminal, _commands) = key_on_screen();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_update_banner(crate::app::UpdateBanner::Offer);
        let asked = click_reload(&mut app, &mut terminal);
        assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
        assert_eq!(toast(&app), super::super::recovery::SAVE_FIRST);
        assert!(shown_key(&mut app).is_some());
        // Nor while it waits behind another popup to be shown.
        let shown = app.take_shown_recovery_key();
        app.devices.pending_key = shown;
        app.modal = None;
        app.perform(Action::Setting(Setting::Sessions));
        let asked = click_reload(&mut app, &mut terminal);
        assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
        assert_eq!(toast(&app), super::super::recovery::SAVE_FIRST);
        // Saved: the page loads again.
        app.devices.pending_key = None;
        app.modal = None;
        assert_eq!(
            click_reload(&mut app, &mut terminal),
            vec![OsRequest::ApplyUpdate]
        );
    }

    #[test]
    fn a_recovery_answer_to_another_request_changes_nothing() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        for outcome in [
            done(false),
            crate::matrix::RecoveryOutcome::NeedsPassword { rejected: false },
            crate::matrix::RecoveryOutcome::Failed("Could not set up recovery".into()),
        ] {
            app.on_matrix(recovery(request + 1, outcome));
            assert!(shown_key(&mut app).is_none());
            assert!(app.devices.pending_key.is_none());
            assert_eq!(set_up_form(&mut app).unwrap().request, Some(request));
            assert_eq!(app.devices.recovery_request, Some(request));
            assert_eq!(toast(&app), "");
        }
        find(
            &screen(&mut app, &mut terminal),
            "Setting up key backup and recovery…",
        );
        app.on_matrix(recovery(request, done(false)));
        assert!(shown_key(&mut app).is_some());
    }

    #[test]
    fn a_recovery_key_that_comes_with_nothing_open_is_shown_at_once() {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        // Back, and the popup closed, while it is under way.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_matrix(recovery(request, done(false)));
        assert!(shown_key(&mut app).is_some());
        assert!(app.devices.pending_key.is_none());
        assert!(!toast(&app).starts_with("Your recovery key is ready"));
        find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
    }

    /// The key page has shortcuts of its own (`c`, `s`): it does not open over a message that is
    /// being written. Whoever wants to leave meanwhile is shown it at once.
    #[test]
    fn a_recovery_key_that_comes_over_a_draft_waits_until_it_is_sent() {
        for leaves in [false, true] {
            let (mut app, mut terminal, mut commands) = without_recovery();
            app.perform(Action::Devices(Click::SetUpRecovery));
            app.on_event(key(KeyCode::Enter));
            let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
            app.on_event(key(KeyCode::Esc));
            app.on_event(key(KeyCode::Esc));
            assert!(app.modal.is_none());
            app.perform(Action::Focus(crate::app::Pane::Composer));
            for c in "see you".chars() {
                app.on_event(key(KeyCode::Char(c)));
            }
            app.after_a_pause();
            app.on_matrix(recovery(request, done(false)));
            app.on_tick();
            assert!(app.modal.is_none(), "{:?}", app.modal);
            find(
                &screen(&mut app, &mut terminal),
                "shown once your text is sent or cleared",
            );
            if leaves {
                app.perform(Action::Quit);
                assert!(!app.should_quit);
                assert_eq!(toast(&app), super::super::recovery::SAVE_FIRST);
            } else {
                app.on_event(key(KeyCode::Enter));
                assert!(app.composer.is_empty());
                app.on_tick();
            }
            assert!(shown_key(&mut app).is_some(), "leaves: {leaves}");
            assert!(app.devices.pending_key.is_none());
            find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
        }
    }

    /// On a phone (41×23 with the touch key bar, 36×24 with it and without), every
    /// button of the steps of recovery shows whole, and a tap on it reaches it: the
    /// words give way where the screen is short.
    #[test]
    fn every_recovery_button_shows_whole_on_a_phone() {
        use crate::devices::KeysPopup;
        use crate::recovery::{SetUpForm, SetUpStep, ShownKey};

        #[derive(Clone, Copy, Debug)]
        enum Stage {
            /// The hint after login, on an account without an identity yet.
            Hint,
            /// Approval on the account's web page.
            Web,
            /// A new key: the question, and the one that asks again.
            Reset,
            Sure,
            /// The status page, with "Reset recovery key…", its widest button.
            Status,
            Key,
        }
        for (width, height, key_bar) in [(41, 23, true), (36, 24, false), (36, 24, true)] {
            for stage in [
                Stage::Hint,
                Stage::Web,
                Stage::Reset,
                Stage::Sure,
                Stage::Status,
                Stage::Key,
            ] {
                let (mut app, _, _commands) = without_recovery();
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(key_bar);
                let mut security = app.verify.security.unwrap();
                let (keys_stage, buttons): (KeysStage, Vec<(&str, Click)>) = match stage {
                    Stage::Hint => {
                        security.identity = Identity::Missing;
                        let form = SetUpForm::new(false, true);
                        let buttons = form.buttons();
                        (KeysStage::SetUp(form), buttons)
                    }
                    Stage::Web => {
                        let mut form = SetUpForm::new(false, false);
                        form.step = SetUpStep::Web {
                            url: Some(
                                "https://account.example.org/account/?action=org.matrix.\
                                 cross_signing_reset"
                                    .into(),
                            ),
                        };
                        let buttons = form.buttons();
                        (KeysStage::SetUp(form), buttons)
                    }
                    Stage::Reset | Stage::Sure => {
                        let mut form = SetUpForm::new(true, false);
                        if matches!(stage, Stage::Sure) {
                            form.show(SetUpStep::Sure);
                        }
                        let buttons = form.buttons();
                        (KeysStage::SetUp(form), buttons)
                    }
                    Stage::Status => {
                        security.recovery = RecoveryStatus::Ready;
                        let labels = [
                            " Reset recovery key… ",
                            " Catch messages… ",
                            " Export keys… ",
                            " Import keys… ",
                            " Close ",
                        ];
                        let clicks = crate::devices::status_buttons(Some(security));
                        assert_eq!(clicks[0], Click::ResetRecoveryKey);
                        (KeysStage::Status, labels.into_iter().zip(clicks).collect())
                    }
                    Stage::Key => {
                        let key = crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned());
                        (
                            KeysStage::Key(ShownKey::new(key, false, false)),
                            vec![
                                (" Copy ", Click::CopyKey),
                                (" Save as .txt… ", Click::SaveKey),
                                (" I've saved it ", Click::KeySaved),
                            ],
                        )
                    }
                };
                app.verify.security = Some(security);
                app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                    stage: keys_stage,
                    focus: None,
                })));
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
                let buffer = terminal.backend().buffer().clone();
                let at = format!("{stage:?} at {width}x{height}, key bar {key_bar}");
                for (label, click) in buttons {
                    let id = HitId::Do(Action::Devices(click));
                    let rect = app
                        .hits
                        .rect_of(id)
                        .unwrap_or_else(|| panic!("no {label:?}: {at}"));
                    assert_eq!(rect.height, 1, "{label:?}: {at}");
                    assert_eq!(
                        rect.width as usize,
                        crate::text::width(label),
                        "{label:?} cut: {at}"
                    );
                    let drawn: String = (rect.x..rect.right())
                        .map(|x| buffer[(x, rect.y)].symbol())
                        .collect();
                    assert_eq!(drawn, label, "{at}");
                    assert_eq!(app.hits.at(rect.x, rect.y), Some(id), "{label:?}: {at}");
                }
            }
        }
    }

    /// While the key's file gets its name, in a window of any size: the key stands there
    /// whole with what has the focus, before what became of the file and before the tip. A
    /// window with too few rows says that the key is cut.
    #[test]
    fn the_recovery_key_has_the_first_claim_on_a_low_window() {
        use crate::recovery::{SaveForm, ShownKey};

        let screen = |(width, height): (u16, u16), focus: Option<usize>, error: Option<&str>| {
            let mut app = App::demo();
            let key = crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned());
            let mut shown = ShownKey::new(key, false, false);
            shown.save = focus.map(|focus| SaveForm {
                path: crate::lineedit::LineEdit::from("key.txt"),
                focus,
                request: None,
                error: error.map(str::to_owned),
            });
            app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
                stage: KeysStage::Key(shown),
                focus: None,
            })));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
            let inside = app.hits.rect_of(HitId::Overlay).unwrap();
            let buffer = terminal.backend().buffer();
            let cells = (inside.y + 1..inside.bottom() - 1)
                .flat_map(|y| (inside.x + 1..inside.right() - 1).map(move |x| (x, y)));
            let text: String = cells.map(|at| buffer[at].symbol()).collect();
            let words: Vec<&str> = text.split_whitespace().collect();
            (words.join(" "), app)
        };
        let shows = |app: &App, click| {
            let id = HitId::Do(Action::Devices(click));
            app.hits.rect_of(id).is_some()
        };
        for width in 22..=100 {
            let inside = usize::from(width.min(72)) - 6;
            let parts = crate::recovery::key_rows(RECOVERY_KEY, inside - 2).len();
            for height in 6..=20 {
                for focus in [
                    None,
                    Some(0),
                    Some(SaveForm::CONFIRM),
                    Some(SaveForm::CANCEL),
                ] {
                    for error in [None, Some("No such folder.")] {
                        let (text, app) = screen((width, height), focus, error);
                        let at = format!("{width}x{height}, {focus:?}, {error:?}: {text}");
                        match focus {
                            None => assert!(shows(&app, Click::KeySaved), "{at}"),
                            Some(0) => assert!(app.text_focus_rect().is_some(), "{at}"),
                            Some(SaveForm::CONFIRM) => assert!(shows(&app, Click::Confirm), "{at}"),
                            Some(_) => assert!(shows(&app, Click::Cancel), "{at}"),
                        }
                        // Below the margin, inside the frame. "Copy" has the focus and "I've
                        // saved it" is the way out: beside each other where that is wide enough.
                        let rows = usize::from(height) - 3;
                        let two = focus.is_none() && inside < 23;
                        if rows >= parts + 1 + usize::from(two) {
                            assert!(text.contains(RECOVERY_KEY), "{at}");
                        }
                        if !text.contains(RECOVERY_KEY) {
                            let start = text.find(&RECOVERY_KEY[..4]).expect(&at);
                            let (part, _) = text[start..].split_once('…').expect(&at);
                            assert!(RECOVERY_KEY.starts_with(part), "{at}");
                        }
                        if error.is_some() && focus.is_some() && rows >= parts + 2 {
                            assert!(text.contains("No such"), "{at}");
                        }
                    }
                }
            }
        }
        // With the file's name and both buttons.
        for size in [(100, 6), (41, 7)] {
            let (text, app) = screen(size, Some(0), None);
            assert!(text.contains(RECOVERY_KEY), "{size:?}: {text}");
            assert!(shows(&app, Click::Confirm) && shows(&app, Click::Cancel));
            assert!(app.text_focus_rect().is_some());
            assert!(!text.contains("Only you"), "{size:?}: {text}");
        }
        // The tip comes with the first row that nothing else needs.
        assert!(screen((41, 8), Some(0), None).0.contains("Only you"));
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-app-devices-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn export_form(app: &mut App) -> &mut crate::devices::ExportForm {
        match &mut app.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Export(form) => form,
                other => panic!("not exporting: {other:?}"),
            },
            other => panic!("no keys popup: {other:?}"),
        }
    }

    fn import_form(app: &mut App) -> &mut crate::devices::ImportForm {
        match &mut app.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Import(form) => form,
                other => panic!("not importing: {other:?}"),
            },
            other => panic!("no keys popup: {other:?}"),
        }
    }

    /// Fills both passphrase fields and presses Enter in the last one.
    fn retype(app: &mut App, first: &str, second: &str) {
        let form = export_form(app);
        form.passphrase.set(first);
        form.again.set(second);
        form.focus = 2;
        app.on_event(key(KeyCode::Enter));
    }

    #[test]
    fn keys_are_exported_only_with_a_good_passphrase_to_a_new_file() {
        let dir = scratch("export");
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        // From the palette's entry, straight to the form.
        app.perform(Action::Devices(Click::Export));
        drain(&mut commands);
        // The name offered carries the day.
        let offered = export_form(&mut app).path.as_str().to_owned();
        assert!(
            offered.contains("matrix-rat-keys-20") && offered.ends_with(".txt"),
            "{offered}"
        );
        export_form(&mut app)
            .path
            .set("~/Downloads/matrix-rat-keys-2026-11-14.txt");
        insta::assert_snapshot!("keys_export_form", screen(&mut app, &mut terminal));

        let target = dir.join("keys.txt");
        export_form(&mut app).path.set(target.to_str().unwrap());
        // No passphrase, a short one, two different ones: nothing is sent.
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Enter));
        find(&screen(&mut app, &mut terminal), "Enter a passphrase");
        assert!(drain(&mut commands).is_empty());
        export_form(&mut app).focus = 1;
        type_text(&mut app, "short");
        app.on_event(key(KeyCode::Enter));
        type_text(&mut app, "short");
        app.on_event(key(KeyCode::Enter));
        find(&screen(&mut app, &mut terminal), "too short");
        assert!(drain(&mut commands).is_empty());
        retype(&mut app, "correct horse", "correct hors");
        let text = screen(&mut app, &mut terminal);
        find(&text, "The two passphrases differ.");
        assert!(!text.contains("correct hors"));
        assert!(!format!("{:?}", app.modal).contains("correct hors"));
        assert!(drain(&mut commands).is_empty());
        // A file that is there is never overwritten.
        std::fs::write(&target, b"mine").unwrap();
        retype(&mut app, "correct horse", "correct horse");
        find(&screen(&mut app, &mut terminal), "exists already");
        assert!(drain(&mut commands).is_empty());
        assert_eq!(std::fs::read(&target).unwrap(), b"mine");
        std::fs::remove_file(&target).unwrap();
        // No file name.
        export_form(&mut app).path.set("  ");
        retype(&mut app, "correct horse", "correct horse");
        find(
            &screen(&mut app, &mut terminal),
            "Enter the name of the file",
        );
        assert!(drain(&mut commands).is_empty());

        export_form(&mut app).path.set(target.to_str().unwrap());
        retype(&mut app, "correct horse", "correct horse");
        let sent = drain(&mut commands);
        let [
            MatrixCmd::Devices(DevicesCmd::ExportKeys {
                request,
                path,
                passphrase,
            }),
        ] = sent.as_slice()
        else {
            panic!("{sent:?}");
        };
        assert_eq!((path, passphrase.as_str()), (&target, "correct horse"));
        assert!(!format!("{sent:?}").contains("correct horse"));
        assert!(!format!("{sent:?}").contains("keys.txt"));
        // The form has let go of both copies.
        let form = export_form(&mut app);
        assert!(form.passphrase.is_empty() && form.again.is_empty());
        find(&screen(&mut app, &mut terminal), "Exporting…");
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());

        // A failure comes back into the form.
        app.on_matrix(devices(DevicesEvent::Exported {
            request: *request,
            result: Err("Could not create the file: read-only".into()),
        }));
        find(
            &screen(&mut app, &mut terminal),
            "Could not create the file: read-only",
        );
        retype(&mut app, "correct horse", "correct horse");
        let sent = drain(&mut commands);
        let [MatrixCmd::Devices(DevicesCmd::ExportKeys { request, .. })] = sent.as_slice() else {
            panic!("{sent:?}");
        };
        app.on_matrix(devices(DevicesEvent::Exported {
            request: *request,
            result: Ok((42, target.clone())),
        }));
        assert!(on_status(&app));
        assert!(
            toast(&app).starts_with("Exported 42 keys to ") && toast(&app).contains("keys.txt"),
            "{}",
            toast(&app)
        );

        // Left while it runs: the outcome is still told.
        app.on_event(key(KeyCode::Char('e')));
        export_form(&mut app).path.set(target.to_str().unwrap());
        retype(&mut app, "correct horse", "correct horse");
        let request = match drain(&mut commands).as_slice() {
            [MatrixCmd::Devices(DevicesCmd::ExportKeys { request, .. })] => *request,
            other => panic!("{other:?}"),
        };
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_matrix(devices(DevicesEvent::Exported {
            request,
            result: Err("This device has no message keys to export yet".into()),
        }));
        assert_eq!(
            toast(&app),
            "Key export failed: This device has no message keys to export yet"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keys_are_imported_from_a_typed_or_dropped_file() {
        let dir = scratch("import");
        let file = dir.join("element-keys.txt");
        std::fs::write(&file, b"-----BEGIN MEGOLM SESSION DATA-----").unwrap();
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        app.perform(Action::Setting(Setting::KeyBackup));
        app.on_event(key(KeyCode::Char('i')));
        drain(&mut commands);
        insta::assert_snapshot!("keys_import_form", screen(&mut app, &mut terminal));
        // Nothing typed; a file that is not there; no passphrase.
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Enter));
        find(
            &screen(&mut app, &mut terminal),
            "Enter the key file to read",
        );
        import_form(&mut app)
            .path
            .set(dir.join("nothing.txt").to_str().unwrap());
        import_form(&mut app).focus = 1;
        app.on_event(key(KeyCode::Enter));
        find(&screen(&mut app, &mut terminal), "There is no such file.");
        // Dropped on the window: the path arrives as a paste.
        app.on_event(InputEvent::Paste(format!("'{}'\n", file.display())));
        assert!(
            import_form(&mut app)
                .path
                .as_str()
                .ends_with("element-keys.txt")
        );
        assert_eq!(import_form(&mut app).focus, 1);
        app.on_event(key(KeyCode::Enter));
        find(&screen(&mut app, &mut terminal), "Enter the passphrase");
        assert!(drain(&mut commands).is_empty());
        // A paste that is no file is text for the field it lands in.
        app.on_event(InputEvent::Paste("open sesame".into()));
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("open sesame"));
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        let [
            MatrixCmd::Devices(DevicesCmd::ImportKeys {
                request,
                path,
                passphrase,
            }),
        ] = sent.as_slice()
        else {
            panic!("{sent:?}");
        };
        assert_eq!((path, passphrase.as_str()), (&file, "open sesame"));
        assert!(import_form(&mut app).passphrase.is_empty());
        find(&screen(&mut app, &mut terminal), "Importing…");

        app.on_matrix(devices(DevicesEvent::Imported {
            request: *request,
            result: Err("Wrong passphrase (or the file is damaged). Nothing was imported.".into()),
        }));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Wrong passphrase");
        assert_eq!(import_form(&mut app).focus, 1);
        type_text(&mut app, "open sesame!");
        app.on_event(key(KeyCode::Enter));
        let request = match drain(&mut commands).as_slice() {
            [MatrixCmd::Devices(DevicesCmd::ImportKeys { request, .. })] => *request,
            other => panic!("{other:?}"),
        };
        // An answer to an earlier request is not this one's.
        app.on_matrix(devices(DevicesEvent::Imported {
            request: request - 1,
            result: Ok((0, 0)),
        }));
        assert_eq!(toast(&app), "That file holds no keys");
        assert!(import_form(&mut app).request.is_some());
        app.on_matrix(devices(DevicesEvent::Imported {
            request,
            result: Ok((3, 10)),
        }));
        assert!(on_status(&app));
        assert!(
            toast(&app).starts_with("Imported 3 of 10 keys."),
            "{}",
            toast(&app)
        );
        app.on_matrix(devices(DevicesEvent::Imported {
            request,
            result: Ok((0, 10)),
        }));
        assert!(toast(&app).starts_with("Nothing new"), "{}", toast(&app));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_undecryptable_message_says_why_and_can_be_tried_again() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::NeedsKey,
        )));
        app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
        drain(&mut commands);
        let text = screen(&mut app, &mut terminal);
        find(
            &text,
            "Unable to decrypt: sent before this device was logged in.",
        );
        // The newest message is the one that could not be decrypted.
        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("undecryptable_menu", text);
        let (col, row) = find(&text, "Try decrypting again");
        app.on_event(click(col, row));
        let sent = drain(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::RetryDecryption { room_id, event_id }]
                    if room_id == ROOM && event_id == EVENT
            ),
            "{sent:?}"
        );
        assert_eq!(toast(&app), "Looking for the key again…");
        // An answer about some other message is not this one's: no reason is named,
        // and this one stays waited for.
        app.on_matrix(retried("$other:example.org", Ok(Retried::StillLocked)));
        assert_eq!(toast(&app), "Still no key for that message");
        // Still nothing: what would help is said.
        app.on_matrix(retried(EVENT, Ok(Retried::StillLocked)));
        assert!(
            toast(&app).contains("Verify this device"),
            "{}",
            toast(&app)
        );
        assert!(app.devices.retried.is_empty());
        // By key; this time it works.
        app.on_event(key(KeyCode::Char('d')));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::RetryDecryption { .. }]
        ));
        app.on_matrix(retried(EVENT, Ok(Retried::Decrypted)));
        assert_eq!(toast(&app), "Decrypted");
        app.on_matrix(retried(
            EVENT,
            Err("this message is no longer loaded".into()),
        ));
        assert_eq!(
            toast(&app),
            "Could not try again: this message is no longer loaded"
        );
        // Gone from the timeline is not called a success.
        app.on_matrix(retried(EVENT, Ok(Retried::Gone)));
        assert!(toast(&app).starts_with("That message is no longer shown here"));
        // What is remembered of retries stays small.
        for n in 0..100 {
            app.devices.retried.insert(format!("$e{n}"), UtdWhy::NoKey);
            app.on_event(key(KeyCode::Char('d')));
        }
        assert!(app.devices.retried.len() <= crate::devices::DevicesState::RETRIES + 1);
        drain(&mut commands);

        // A readable message has nothing to try, in the menu or by key.
        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        assert!(!screen(&mut app, &mut terminal).contains("Try decrypting again"));
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Char('d')));
        assert!(drain(&mut commands).is_empty());
        assert_eq!(toast(&app), "This message is not waiting for a key");
    }

    /// A device that made the account's encryption identity itself is verified by that, and no
    /// other device can open the key backup for it: only the recovery key does.
    #[test]
    fn an_old_message_asks_a_verified_device_for_the_recovery_key_and_leads_there() {
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        let status = |device, recovery| {
            MatrixEvent::Security(security(device, BackupStatus::Inactive, recovery))
        };
        let old = "Unable to decrypt: sent before this device was logged in.";
        let shown = |app: &App| app.messages()[1].body.clone();
        app.on_matrix(status(DeviceTrust::Unverified, RecoveryStatus::NeedsKey));
        app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
        assert_eq!(shown(&app), format!("{old} Verify this device to read it"));
        app.on_matrix(status(DeviceTrust::Verified, RecoveryStatus::NeedsKey));
        let recovery_key = format!("{old} Enter your recovery key to read it");
        assert_eq!(shown(&app), recovery_key);
        find(&screen(&mut app, &mut terminal), "recovery key");
        // The worker sends the messages again, with the reason the SDK found once.
        app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
        assert_eq!(shown(&app), recovery_key);
        app.perform(Action::SelectOlder);
        app.perform(Action::MessageDetails);
        let details = screen(&mut app, &mut terminal);
        assert!(!details.contains("Verify this"), "{details}");
        app.on_event(key(KeyCode::Esc));
        // Trying again says the same.
        app.on_event(key(KeyCode::Char('d')));
        drain(&mut commands);
        app.on_matrix(retried(EVENT, Ok(Retried::StillLocked)));
        assert!(
            toast(&app).contains("Enter your recovery key"),
            "{}",
            toast(&app)
        );
        // And its menu leads there.
        app.perform(Action::ContextMenu);
        let (col, row) = find(&screen(&mut app, &mut terminal), "Enter recovery key…");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        app.on_event(key(KeyCode::Esc));
        // After a restart the SDK knows no reason any more.
        app.on_matrix(locked(&app, UtdWhy::NoKey));
        assert!(
            shown(&app).ends_with("Your recovery key may bring it"),
            "{}",
            shown(&app)
        );
        // With the backup open there is nothing left to enter.
        app.on_matrix(status(DeviceTrust::Verified, RecoveryStatus::Ready));
        assert_eq!(shown(&app), UtdWhy::NoKey.text());
        app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
        assert_eq!(shown(&app), UtdWhy::NoKey.text());
        app.perform(Action::ContextMenu);
        let menu = screen(&mut app, &mut terminal);
        find(&menu, "Try decrypting again");
        assert!(!menu.contains("Enter recovery key"), "{menu}");
        app.on_event(key(KeyCode::Esc));
        // Another identity took the place of the one made here: verifying helps again.
        app.on_matrix(status(DeviceTrust::Unverified, RecoveryStatus::NeedsKey));
        assert_eq!(shown(&app), format!("{old} Verify this device to read it"));
    }

    /// The labels in the menu of the message that could not be decrypted, which is the newest.
    /// The menu is closed again.
    fn menu_of_the_locked_one(app: &mut App) -> Vec<String> {
        app.timeline.selected = None;
        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        let Some(Modal::Menu(menu)) = &app.modal else {
            panic!("no menu: {:?}", app.modal);
        };
        let labels = menu.items.iter().map(|item| item.label.clone()).collect();
        app.on_event(key(KeyCode::Esc));
        labels
    }

    const TRY_AGAIN: &str = "Try decrypting again";
    const ENTER_KEY: &str = "Enter recovery key…";

    /// The recovery key verifies a device as another device does, and opens the backup: the
    /// message goes on asking for the one, and its menu leads to the other.
    #[test]
    fn a_device_that_is_not_verified_gets_to_the_recovery_key_from_an_unreadable_message() {
        for why in [
            UtdWhy::HistoryNeedsVerification,
            UtdWhy::NoKey,
            UtdWhy::WithheldUnverified,
        ] {
            let (mut app, mut terminal, mut commands) = connected();
            app.on_matrix(MatrixEvent::Security(security(
                DeviceTrust::Unverified,
                BackupStatus::Inactive,
                RecoveryStatus::NeedsKey,
            )));
            app.on_matrix(locked(&app, why));
            assert_eq!(app.messages()[1].body, why.text());
            let labels = menu_of_the_locked_one(&mut app);
            let at = labels.iter().position(|label| label == TRY_AGAIN);
            assert_eq!(
                at.and_then(|at| labels.get(at + 1)).map(String::as_str),
                Some(ENTER_KEY),
                "{why:?}: {labels:?}"
            );
            app.perform(Action::ContextMenu);
            let (col, row) = find(&screen(&mut app, &mut terminal), ENTER_KEY);
            drain(&mut commands);
            app.on_event(click(col, row));
            assert!(matches!(app.modal, Some(Modal::Recovery(_))), "{why:?}");
        }
    }

    #[test]
    fn the_recovery_key_is_not_offered_at_a_message_it_cannot_help_with() {
        let (mut app, _terminal, _commands) = connected();
        let status = |recovery| {
            let device = DeviceTrust::Unverified;
            MatrixEvent::Security(security(device, BackupStatus::Inactive, recovery))
        };
        // Without a recovery key there is none to enter, and none is asked for where that is
        // not known yet, or where everything is open already.
        for recovery in [
            RecoveryStatus::NotSetUp,
            RecoveryStatus::Unknown,
            RecoveryStatus::Ready,
        ] {
            app.on_matrix(status(recovery));
            app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
            let labels = menu_of_the_locked_one(&mut app);
            assert!(labels.iter().any(|label| label == TRY_AGAIN), "{labels:?}");
            assert!(
                !labels.iter().any(|label| label == ENTER_KEY),
                "{recovery:?}: {labels:?}"
            );
        }
        app.on_matrix(status(RecoveryStatus::NeedsKey));
        for why in [
            UtdWhy::SentBeforeJoin,
            UtdWhy::HistoryNoBackup,
            UtdWhy::Withheld,
            UtdWhy::SenderIdentityChanged,
            UtdWhy::SenderDeviceUnsigned,
            UtdWhy::SenderDeviceUnknown,
            UtdWhy::Unsupported,
            UtdWhy::Malformed,
        ] {
            app.on_matrix(locked(&app, why));
            let labels = menu_of_the_locked_one(&mut app);
            assert!(labels.iter().any(|label| label == TRY_AGAIN), "{labels:?}");
            assert!(
                !labels.iter().any(|label| label == ENTER_KEY),
                "{why:?}: {labels:?}"
            );
        }
    }

    /// Its window can be closed while a key is at work: another one is not asked for until the
    /// worker has said how it went, or can say it no more.
    #[test]
    fn the_recovery_key_is_not_offered_while_one_is_at_work() {
        let ends: [fn() -> MatrixEvent; 2] = [
            || MatrixEvent::RecoverResult(Err("bad key".into())),
            || MatrixEvent::SessionRestarting,
        ];
        for end in ends {
            let (mut app, _terminal, mut commands) = connected();
            app.on_matrix(MatrixEvent::Security(security(
                DeviceTrust::Unverified,
                BackupStatus::Inactive,
                RecoveryStatus::NeedsKey,
            )));
            app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
            let offered = |app: &mut App| {
                let labels = menu_of_the_locked_one(app);
                labels.iter().any(|label| label == ENTER_KEY)
            };
            assert!(offered(&mut app));
            app.open_modal(Modal::Recovery(crate::modal::RecoveryForm::default()));
            type_text(&mut app, "EsTx 1234");
            app.on_event(key(KeyCode::Enter));
            app.on_event(key(KeyCode::Esc));
            assert!(app.modal.is_none(), "{:?}", app.modal);
            drain(&mut commands);
            assert!(!offered(&mut app));
            app.on_matrix(end());
            assert!(offered(&mut app));
        }
    }

    #[test]
    fn news_for_a_popup_that_was_closed_is_dropped_also_when_it_was_reopened_at_once() {
        let (mut app, mut terminal, mut commands) = with_sessions();
        let first = app.devices.watch.unwrap();
        app.on_matrix(backed(&app, present(5), BackupUpload::Idle));
        // Closed and opened again before a tick could tell the worker.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Setting(Setting::KeyBackup));
        let second = app.devices.watch.unwrap();
        assert_ne!(first, second);
        let sent = drain(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Devices(DevicesCmd::Watch(Some(id)))] if *id == second
            ),
            "{sent:?}"
        );
        // Nothing of the first opening is left: neither the list nor the backup.
        assert!(app.devices.list.is_none());
        assert_eq!(app.devices.backup, ServerBackup::Unknown);
        assert_eq!(app.devices.upload, BackupUpload::Unknown);
        // The old watcher's last words arrive: not for this popup.
        app.on_matrix(devices(DevicesEvent::List {
            watch: first,
            list: Ok(sessions()),
        }));
        app.on_matrix(devices(DevicesEvent::Backup {
            watch: first,
            server: present(5),
            upload: BackupUpload::Idle,
        }));
        assert!(app.devices.list.is_none());
        assert_eq!(app.devices.backup, ServerBackup::Unknown);
        let text = screen(&mut app, &mut terminal);
        find(&text, "Could not ask the server");
        assert!(!text.contains("The server has a key backup"));
        // The new one's are.
        app.on_matrix(backed(&app, present(6), BackupUpload::Idle));
        find(
            &screen(&mut app, &mut terminal),
            "(version 7): 6 message keys.",
        );
        // A tick while it is open sends nothing; closed, one stop.
        app.on_tick();
        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        app.on_tick();
        app.on_tick();
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Devices(DevicesCmd::Watch(None))]
        ));
        // News after closing changes nothing either.
        app.on_matrix(devices(DevicesEvent::Backup {
            watch: second,
            server: ServerBackup::Missing,
            upload: BackupUpload::Unknown,
        }));
        assert_eq!(app.devices.backup, present(6));
    }

    #[test]
    fn nothing_is_called_verified_that_this_device_did_not_check() {
        let (mut app, mut terminal, _commands) = with_sessions();
        // Not verified itself: the server's word, as that, and no good news.
        let mut list = sessions();
        list.vouched = false;
        list.sessions[1].trust = SessionTrust::Verified;
        list.sessions.remove(2);
        app.on_matrix(listed(&app, Ok(list)));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("sessions_popup_unchecked", text);
        find(&text, "This device is not verified, so it cannot check");
        find(
            &text,
            "2 sessions are listed. The server shows all of them as verified.",
        );
        find(&text, "says verified");
        assert!(!text.contains("sessions are verified."), "{text}");
        // Each row gives the server's word as that.
        assert!(
            !text.replace("says verified", "").contains(" verified  "),
            "{text}"
        );
        // The list empty (whatever went wrong): no "all 0".
        for vouched in [true, false] {
            app.on_matrix(listed(
                &app,
                Ok(SessionList {
                    sessions: Vec::new(),
                    vouched,
                }),
            ));
            let text = screen(&mut app, &mut terminal);
            find(&text, "The server lists no sessions.");
            assert!(
                !text.contains("All 0") && !text.contains("are verified"),
                "{text}"
            );
        }
    }

    #[test]
    fn the_backup_is_only_called_backed_up_as_far_as_that_was_seen() {
        let (mut app, mut terminal, _commands) = connected();
        app.perform(Action::Setting(Setting::KeyBackup));
        // The server has not answered (yet, or at all): nothing good about its side.
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("keys_popup_unchecked", text);
        find(&text, "Could not ask the server");
        find(&text, "whether the");
        assert!(!text.contains("The server has"), "{text}");
        // It has one, and uploads are still running, then fail, then are through.
        app.on_matrix(backed(
            &app,
            present(10),
            BackupUpload::Uploading { done: 3, total: 40 },
        ));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Uploading keys: 3 of 40 are in the backup so far.");
        assert!(!text.contains("No keys are waiting"), "{text}");
        app.on_matrix(backed(&app, present(10), BackupUpload::Failed));
        find(
            &screen(&mut app, &mut terminal),
            "The last upload of keys failed.",
        );
        app.on_matrix(backed(&app, present(40), BackupUpload::Idle));
        find(
            &screen(&mut app, &mut terminal),
            "No keys are waiting to be uploaded.",
        );
        // Gone from the server while this device still counts on it.
        app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Idle));
        find(
            &screen(&mut app, &mut terminal),
            "This device still expects a backup",
        );
        // The settings row: red for what needs doing, not for what is in progress.
        app.on_event(key(KeyCode::Esc));
        let row_style = |app: &mut App, terminal: &mut Terminal<TestBackend>, value: &str| {
            app.on_event(key(KeyCode::F(2)));
            // From the first row up to the last: the menu scrolls down to it.
            app.on_event(key(KeyCode::Up));
            let text = screen(app, terminal);
            let (col, row) = find(&text, value);
            let style = terminal.backend().buffer()[(col, row)].style();
            app.on_event(key(KeyCode::Esc));
            style
        };
        let error = app.theme.style(crate::theme::Role::Error);
        for (backup, recovery, value, red) in [
            (
                BackupStatus::Enabling,
                RecoveryStatus::Ready,
                "turning on…",
                false,
            ),
            (
                BackupStatus::Downloading,
                RecoveryStatus::Ready,
                "downloading keys…",
                false,
            ),
            (
                BackupStatus::Inactive,
                RecoveryStatus::Ready,
                "not in use on this device",
                false,
            ),
            (BackupStatus::Enabled, RecoveryStatus::Ready, "on  ", false),
            (
                BackupStatus::Inactive,
                RecoveryStatus::NeedsKey,
                "this device needs the recovery key",
                true,
            ),
        ] {
            app.on_matrix(MatrixEvent::Security(security(
                DeviceTrust::Verified,
                backup,
                recovery,
            )));
            // The recovery prompt that opens by itself is not what is looked at here.
            if matches!(app.modal, Some(Modal::Recovery(_))) {
                app.on_event(key(KeyCode::Esc));
            }
            let style = row_style(&mut app, &mut terminal, value);
            assert_eq!(style.fg == error.fg, red, "{value}");
        }
    }

    #[test]
    fn secrets_are_pasted_as_they_are_and_only_into_their_fields() {
        let dir = scratch("paste");
        let file = dir.join("element-keys.txt");
        std::fs::write(&file, b"-----BEGIN MEGOLM SESSION DATA-----").unwrap();
        let (mut app, mut terminal, mut commands) = connected();
        drain(&mut commands);
        // A passphrase with spaces at both ends, pasted: every space counts, as when
        // it is typed. Only the first line is taken.
        app.perform(Action::Devices(Click::Export));
        drain(&mut commands);
        let target = dir.join("keys.txt");
        export_form(&mut app).path.set(target.to_str().unwrap());
        export_form(&mut app).focus = 1;
        app.on_event(InputEvent::Paste("  correct horse  \nnot this".into()));
        assert_eq!(
            export_form(&mut app).passphrase.as_str(),
            "  correct horse  "
        );
        app.on_event(key(KeyCode::Enter));
        // The repetition without the spaces is a different passphrase.
        app.on_event(InputEvent::Paste("correct horse".into()));
        app.on_event(key(KeyCode::Enter));
        find(
            &screen(&mut app, &mut terminal),
            "The two passphrases differ.",
        );
        assert_eq!(export_form(&mut app).focus, 2);
        assert!(drain(&mut commands).is_empty());
        // A paste clears the error it answers.
        export_form(&mut app).again.set("");
        app.on_event(InputEvent::Paste("  correct horse  ".into()));
        assert!(export_form(&mut app).error.is_none());
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Devices(DevicesCmd::ExportKeys { passphrase, .. })]
                    if passphrase.as_str() == "  correct horse  "
            ),
            "{sent:?}"
        );
        // The file field keeps the usual ways: trimmed, one line.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Char('e')));
        export_form(&mut app).path.set("");
        export_form(&mut app).focus = 0;
        app.on_event(InputEvent::Paste("  /tmp/x.txt  \n".into()));
        assert_eq!(export_form(&mut app).path.as_str(), "/tmp/x.txt");
        // Too short: back to the passphrase itself, not to its repetition.
        export_form(&mut app).path.set(target.to_str().unwrap());
        retype(&mut app, "short", "short");
        assert_eq!(export_form(&mut app).focus, 1);
        // A folder is not a file to write.
        export_form(&mut app).path.set(dir.to_str().unwrap());
        retype(&mut app, "correct horse", "correct horse");
        find(&screen(&mut app, &mut terminal), "That is a folder.");
        assert_eq!(export_form(&mut app).focus, 0);
        assert!(drain(&mut commands).is_empty());

        // Import: a file's path pasted into the passphrase field is a passphrase,
        // not a dropped file.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Char('i')));
        import_form(&mut app).focus = 1;
        let dropped = format!("{}", file.display());
        app.on_event(InputEvent::Paste(dropped.clone()));
        assert!(import_form(&mut app).path.is_empty());
        assert_eq!(import_form(&mut app).passphrase.as_str(), dropped);
        // A folder is not a key file.
        import_form(&mut app).path.set(dir.to_str().unwrap());
        app.on_event(key(KeyCode::Enter));
        find(&screen(&mut app, &mut terminal), "That is a folder.");
        assert!(drain(&mut commands).is_empty());

        // The account password, when signing a session out.
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Setting(Setting::Sessions));
        app.on_matrix(listed(&app, Ok(sessions())));
        drain(&mut commands);
        let request = ask_to_sign_out(&mut app, &mut commands);
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request,
            outcome: SignOutOutcome::NeedsPassword,
        }));
        // Nothing typed: said, not passed over.
        app.on_event(key(KeyCode::Enter));
        find(
            &screen(&mut app, &mut terminal),
            "Enter your account password.",
        );
        assert!(drain(&mut commands).is_empty());
        app.on_event(InputEvent::Paste(" pass word \r\n".into()));
        assert!(sign_out_stage(&app).error.is_none());
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Devices(DevicesCmd::SignOut { password: Some(password), .. })]
                    if password.as_str() == " pass word "
            ),
            "{sent:?}"
        );
        // The other secrets go the same way: the login password, the recovery key,
        // the password for setting up cross-signing.
        app.modal = Some(Modal::Recovery(crate::modal::RecoveryForm::default()));
        app.on_event(InputEvent::Paste(" EsTj 1234 ".into()));
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        assert!(
            matches!(sent.as_slice(), [MatrixCmd::Recover { key }] if key.as_str() == " EsTj 1234 "),
            "{sent:?}"
        );
        let mut set_up = VerifyPopup::set_up();
        set_up.password = Some(crate::lineedit::LineEdit::secret());
        set_up.field_focused = true;
        app.modal = Some(Modal::Verify(set_up));
        app.on_event(InputEvent::Paste(" pw ".into()));
        assert!(matches!(&app.modal, Some(Modal::Verify(popup))
                if popup.password.as_ref().is_some_and(|typed| typed.as_str() == " pw ")));
        let mut login = crate::modal::LoginForm::new(None);
        login.focus = 2;
        app.modal = Some(Modal::Login(login));
        app.on_event(InputEvent::Paste(" pw ".into()));
        // The user name next to it is not a secret and is trimmed as before.
        if let Some(Modal::Login(form)) = &mut app.modal {
            assert_eq!(form.password.as_str(), " pw ");
            form.focus = 1;
        }
        app.on_event(InputEvent::Paste(" alice ".into()));
        assert!(
            matches!(&app.modal, Some(Modal::Login(form)) if form.username.as_str() == "alice")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn logging_out_closes_the_popups_and_drops_late_news() {
        let (mut app, _terminal, mut commands) = with_sessions();
        assert_eq!(app.devices.sessions().len(), 3);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        assert!(app.devices.list.is_none());
        assert!(app.devices.watch.is_none());
        app.on_matrix(listed(&app, Ok(sessions())));
        app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Unknown));
        app.on_matrix(devices(DevicesEvent::SignedOut {
            request: 1,
            outcome: SignOutOutcome::Done,
        }));
        app.on_matrix(retried(EVENT, Ok(Retried::Decrypted)));
        assert!(app.devices.list.is_none());
        assert_eq!(app.devices.backup, ServerBackup::Unknown);
        assert_eq!(toast(&app), "");
        drain(&mut commands);
        // Without an account neither popup opens.
        app.perform(Action::Setting(Setting::Sessions));
        app.perform(Action::Devices(Click::Export));
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        assert!(drain(&mut commands).is_empty());
        // The demo has none either.
        let mut demo = App::new(&Config::default(), std::path::PathBuf::new(), None);
        demo.perform(Action::Setting(Setting::KeyBackup));
        assert!(demo.modal.is_none());
        assert!(toast(&demo).contains("demo"));
    }
}
