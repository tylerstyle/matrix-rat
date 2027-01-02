//! The app's side of setting up key backup and recovery and of making a new recovery
//! key: the steps in the key backup popup, the key while it is shown, and the hint
//! after login.

use super::{App, OsRequest};
use crate::catching::CatchForm;
use crate::devices::{Click, KeysPopup, KeysStage, key_file_path, no_recovery_key_reason};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::LineEdit;
use crate::matrix::{DevicesCmd, MatrixCmd, RecoveryOutcome, RecoveryStatus};
use crate::modal::{Modal, RecoveryForm};
use crate::recovery::{
    KEY_BUTTONS, LEAVE_AGAIN, Refusal, SaveForm, SetUpForm, SetUpStep, ShownKey, key_file_name,
    key_file_text, reset_refusal, set_up_refusal,
};
use crate::ui::hit::InputTarget;

/// What the user is told on trying to leave the recovery key before saying it is saved.
pub(super) const SAVE_FIRST: &str =
    "Save your recovery key first, then choose “I've saved it”: it is not shown again.";

/// Under the key, once Copy was chosen.
const KEY_COPIED: &str = "Copied. Paste it where you keep it safe, then copy something else: \
                          clipboard managers keep what was copied.";

/// Under the key, when the copy did not reach the clipboard after all (the browser's
/// copy fails later, on plain http or when refused).
const KEY_NOT_COPIED: &str = "The key could not be copied. Save it as a .txt file, or write \
                              it down.";

/// The new key is there, but something is typed.
const KEY_WAITS_FOR_TEXT: &str =
    "Your recovery key is ready: it is shown once your text is sent or cleared.";

fn today() -> String {
    crate::time::Zone::Local
        .now()
        .strftime("%Y-%m-%d")
        .to_string()
}

impl App {
    /// Why recovery cannot be set up from here right now, if it cannot.
    pub(crate) fn recovery_set_up_refusal(&self) -> Option<Refusal> {
        if self.devices.recovery_request.is_some()
            || self.devices.pending_key.is_some()
            || self.devices.catch_request.is_some()
        {
            return Some(Refusal::Busy);
        }
        self.refusal_now(set_up_refusal(self.verify.security, &self.devices.backup))
    }

    /// Why a new recovery key cannot be made from here right now, if it cannot.
    pub(crate) fn recovery_reset_refusal(&self) -> Option<Refusal> {
        if self.devices.recovery_request.is_some()
            || self.devices.pending_key.is_some()
            || self.devices.catch_request.is_some()
        {
            return Some(Refusal::Busy);
        }
        self.refusal_now(reset_refusal(self.verify.security))
    }

    /// Without a connection, that is why nothing is known.
    fn refusal_now(&self, why: Option<Refusal>) -> Option<Refusal> {
        match why {
            Some(Refusal::Unknown) if self.connection_lost() => Some(Refusal::Unreached),
            why => why,
        }
    }

    /// Why the recovery key cannot be entered right now.
    pub(crate) fn no_recovery_key_reason(&self) -> &'static str {
        match no_recovery_key_reason(self.verify.security) {
            Some(why) => why,
            None if self.connection_lost() => Refusal::Unreached.long(),
            None => Refusal::Unknown.long(),
        }
    }

    /// A recovery key is on screen that the user has not said is saved: nothing may
    /// take its place.
    pub(super) fn recovery_key_shown(&self) -> bool {
        matches!(&self.modal, Some(Modal::Keys(popup)) if popup.shows_key())
    }

    /// Whether quitting, or loading the browser's page again, waits until the recovery key on
    /// screen, or waiting to be, is saved. A toast says so.
    pub(super) fn unsaved_key_holds(&mut self) -> bool {
        if self.recovery_key_shown() || self.devices.pending_key.is_some() {
            // It waited only for what is typed: whoever wants to leave is to see it now.
            if self.modal.is_none() && !self.help_open {
                self.show_pending_key();
            }
            self.show_toast(SAVE_FIRST);
            return true;
        }
        false
    }

    /// Whether loading the browser's page again waits, and why, in a toast: for a key that is not
    /// saved ([`Self::unsaved_key_holds`]), and once for one that is being made. A second try within
    /// [`LEAVE_AGAIN`] goes ahead then, so that a request that hangs never keeps the user in.
    /// (Quitting asks by itself: `app::quitting`.)
    pub(super) fn recovery_holds_leaving(&mut self) -> bool {
        if self.unsaved_key_holds() {
            return true;
        }
        if self.devices.recovery_request.is_none() || self.devices.leaving_anyway {
            return false;
        }
        let now = crate::time::Instant::now();
        let again = self
            .devices
            .leave_asked
            .is_some_and(|at| now.saturating_duration_since(at) < LEAVE_AGAIN);
        if again {
            self.devices.leave_asked = None;
            self.devices.leaving_anyway = true;
            return false;
        }
        self.devices.leave_asked = Some(now);
        let (what, it) = if self.devices.recovery_reset {
            ("A new recovery key is being made", "it")
        } else {
            ("Recovery is being set up", "its key")
        };
        self.show_toast(format!(
            "{what}. Reload again to leave anyway: {it} would not be shown."
        ));
        true
    }

    /// Whether leaving the page now would lose a recovery key: one is shown, waits to
    /// be, or is being made and the user has not chosen to leave anyway. For the
    /// browser's question when the page is closed.
    pub fn recovery_at_stake(&self) -> bool {
        self.recovery_key_shown()
            || self.devices.pending_key.is_some()
            || (self.devices.recovery_request.is_some() && !self.devices.leaving_anyway)
    }

    /// The recovery key that is shown, or waits to be, taken off the screen.
    pub(super) fn take_shown_recovery_key(&mut self) -> Option<ShownKey> {
        if let Some(Modal::Keys(popup)) = &mut self.modal
            && popup.shows_key()
            && let KeysStage::Key(mut shown) =
                std::mem::replace(&mut popup.stage, KeysStage::Status)
        {
            // What was being typed for its file goes; a write under way still finishes.
            shown.save = None;
            return Some(shown);
        }
        self.devices.pending_key.take()
    }

    /// From the status page: the first step of setting up recovery (or of a new key),
    /// or why not.
    pub(super) fn recovery_start(&mut self, reset: bool) {
        let refusal = if reset {
            self.recovery_reset_refusal()
        } else {
            self.recovery_set_up_refusal()
        };
        if let Some(why) = refusal {
            self.show_toast(why.long());
            return;
        }
        if let Some(Modal::Keys(popup)) = &mut self.modal {
            popup.stage = KeysStage::SetUp(SetUpForm::new(reset, false));
        }
    }

    /// A control of the set-up steps or of the key page.
    pub(super) fn recovery_click(&mut self, click: Click) {
        let connected = self.is_demo() || self.worker_live();
        let offline = self.offline_or_demo_notice();
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        match &mut popup.stage {
            KeysStage::SetUp(form) => match click {
                Click::Confirm if form.armed() => self.recovery_submit(),
                Click::Cancel => self.recovery_back(),
                // "I have it", on the offer of a new key: no start asks again.
                Click::KeySaved if form.unconfirmed && form.armed() && form.request.is_none() => {
                    if !connected {
                        self.show_toast(offline);
                        return;
                    }
                    self.modal = None;
                    self.devices.key_unsaved = false;
                    self.send_matrix(MatrixCmd::Devices(DevicesCmd::KeyConfirmed));
                    self.show_toast("Keep your recovery key safe.");
                }
                Click::OpenWeb if form.armed() => {
                    if let SetUpStep::Web { url: Some(url) } = &form.step {
                        let url = url.clone();
                        self.open_externally(url);
                        self.show_toast(crate::recovery::APPROVE_OPENED);
                    }
                }
                // Not on this page, or not yet (the guard time).
                Click::Row(_)
                | Click::Rename
                | Click::Verify
                | Click::SignOut
                | Click::Addresses
                | Click::Confirm
                | Click::OpenWeb
                | Click::RecoveryKey
                | Click::Export
                | Click::Import
                | Click::SetUpRecovery
                | Click::ResetRecoveryKey
                | Click::CopyKey
                | Click::SaveKey
                | Click::KeySaved
                | Click::Catch
                | Click::CatchOff
                | Click::AddDevice
                | Click::NewCode
                | Click::CopyAddress => {}
            },
            KeysStage::Key(shown) => match click {
                Click::CopyKey if shown.save.is_none() => {
                    self.pending_copy = Some(shown.key().as_str().to_owned().into());
                    shown.note = Some(KEY_COPIED.to_owned());
                }
                Click::SaveKey if shown.save.is_none() => self.recovery_save_start(),
                Click::KeySaved if shown.save.is_none() => self.recovery_key_saved(),
                Click::Confirm if shown.save.is_some() => self.recovery_save_submit(),
                // What was being typed goes; a write under way finishes and says so.
                Click::Cancel if shown.save.is_some() => shown.save = None,
                Click::Cancel => self.show_toast(SAVE_FIRST),
                // Not on this page, or not while its file is being named.
                Click::Row(_)
                | Click::Rename
                | Click::Verify
                | Click::SignOut
                | Click::Addresses
                | Click::Confirm
                | Click::OpenWeb
                | Click::RecoveryKey
                | Click::Export
                | Click::Import
                | Click::SetUpRecovery
                | Click::ResetRecoveryKey
                | Click::CopyKey
                | Click::SaveKey
                | Click::KeySaved
                | Click::Catch
                | Click::CatchOff
                | Click::AddDevice
                | Click::NewCode
                | Click::CopyAddress => {}
            },
            KeysStage::Status
            | KeysStage::Export(_)
            | KeysStage::Import(_)
            | KeysStage::Catch(_) => {}
        }
    }

    /// Sends the step that is shown: set up (or a new key, once that was asked twice), with
    /// the password if it was asked for. The password leaves the form as it is sent.
    fn recovery_submit(&mut self) {
        if self.devices.recovery_request.is_some() {
            return;
        }
        let request = self.devices.next_request + 1;
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::SetUp(form) = &mut popup.stage else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        if matches!(form.step, SetUpStep::BackupExists) {
            return;
        }
        if !self.worker_live() {
            self.show_toast(self.offline_or_demo_notice());
            return;
        }
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::SetUp(form) = &mut popup.stage else {
            return;
        };
        // Nothing takes the place of a key before it is asked twice.
        if form.reset && matches!(form.step, SetUpStep::Ask) {
            form.show(SetUpStep::Sure);
            return;
        }
        let password = match &mut form.step {
            SetUpStep::Password { field, .. } if field.is_empty() => return,
            SetUpStep::Password { field, .. } => Some(field.take_secret()),
            SetUpStep::Ask
            | SetUpStep::Sure
            | SetUpStep::Web { .. }
            | SetUpStep::BackupExists
            | SetUpStep::LosesCaught
            | SetUpStep::Failed(_) => None,
        };
        let may_lose = matches!(form.step, SetUpStep::LosesCaught);
        let (reset, from_hint) = (form.reset, form.from_hint);
        form.request = Some(request);
        form.focus = 0;
        self.devices.next_request = request;
        self.devices.recovery_request = Some(request);
        self.devices.recovery_reset = reset;
        // Taking it up answers the hint as well.
        if from_hint {
            self.send_matrix(MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint));
        }
        let command = if reset {
            DevicesCmd::ResetRecoveryKey { request, may_lose }
        } else {
            DevicesCmd::SetUpRecovery { request, password }
        };
        self.send_matrix(MatrixCmd::Devices(command));
    }

    /// Cancel, Esc: back to the status page; from the hint, "Not now", which puts the
    /// hint away for good and closes the popup it opened. A request under way goes on:
    /// its key is shown when it comes.
    fn recovery_back(&mut self) {
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::SetUp(form) = &popup.stage else {
            return;
        };
        let (from_hint, busy) = (form.from_hint, form.request.is_some());
        // The offer of a new key closes as the hint does; it is made again at the next
        // start until the user says they have the key.
        if from_hint || form.unconfirmed {
            self.modal = None;
        } else {
            popup.stage = KeysStage::Status;
        }
        if busy {
            self.show_toast("Still under way: the recovery key is shown when it is ready.");
        } else if from_hint {
            if !self.is_demo() && !self.worker_live() {
                self.devices.pending_dismiss_hint = true;
            } else {
                self.send_matrix(MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint));
            }
        }
    }

    /// "Save as .txt": the browser downloads the file; the terminal asks where to
    /// write it, offering the download folder.
    fn recovery_save_start(&mut self) {
        let date = today();
        if self.platform.is_browser() {
            let user = self.user_id.clone().unwrap_or_default();
            let Some(Modal::Keys(popup)) = &mut self.modal else {
                return;
            };
            let KeysStage::Key(shown) = &mut popup.stage else {
                return;
            };
            let name = key_file_name(&date);
            let text = key_file_text(shown.key(), &user, &date);
            shown.note = Some(format!(
                "Downloaded as {name}. Keep the file somewhere safe and private."
            ));
            self.os_requests
                .push(OsRequest::DownloadSecret { name, text });
            return;
        }
        let path = self.download_dir().join(key_file_name(&date));
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Key(shown) = &mut popup.stage else {
            return;
        };
        shown.note = None;
        shown.save = Some(SaveForm {
            path: LineEdit::from(crate::files::display(&path)),
            focus: 0,
            request: None,
            error: None,
        });
    }

    /// Has the worker write the key file where the user said (a free name next to it
    /// if that one is taken: nothing is overwritten).
    fn recovery_save_submit(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let download_dir = self.download_dir();
        let user = self.user_id.clone().unwrap_or_default();
        let date = today();
        let request = self.devices.next_request + 1;
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Key(shown) = &mut popup.stage else {
            return;
        };
        let text = key_file_text(shown.key(), &user, &date);
        let Some(save) = &mut shown.save else {
            return;
        };
        if save.request.is_some() {
            return;
        }
        if !connected {
            save.error = Some(offline_reason.to_owned());
            return;
        }
        let place = key_file_path(save.path.as_str(), &download_dir).and_then(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some((path.parent()?.to_owned(), name))
        });
        let Some((dir, name)) = place else {
            save.error = Some("Enter the name of the file to write.".to_owned());
            save.focus = 0;
            return;
        };
        save.request = Some(request);
        save.error = None;
        self.devices.next_request = request;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::SaveRecoveryKey {
            request,
            dir,
            name,
            text,
        }));
    }

    /// "I've saved it": the key goes, back to the status page.
    fn recovery_key_saved(&mut self) {
        if !self.is_demo() && !self.worker_live() {
            self.show_toast(self.offline_or_demo_notice());
            return;
        }
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let KeysStage::Key(shown) = &popup.stage else {
            return;
        };
        if !shown.armed() {
            return;
        }
        let text = match (shown.reset, shown.old_key_left) {
            (false, _) => "Recovery is set up. Keep your recovery key safe.",
            (true, false) => "The new recovery key is in place; the old one no longer works.",
            (true, true) => {
                "The new recovery key is in place. The old one may still open your keys: \
                 make a new key again later to be sure."
            }
        };
        // While the key is at hand, one more thing can be turned on with it. Otherwise it
        // is wiped as the page goes.
        let key = shown.key().clone();
        let offer = self.catch_offer();
        if let Some(Modal::Keys(popup)) = &mut self.modal {
            popup.stage = if offer {
                KeysStage::Catch(CatchForm::offer(key))
            } else {
                KeysStage::Status
            };
            popup.focus = None;
        }
        self.show_toast(text);
        // No start offers a new key any more.
        self.devices.key_unsaved = false;
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::KeyConfirmed));
    }

    /// Keys on the set-up steps and on the key page.
    pub(super) fn on_recovery_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        let click = match &mut popup.stage {
            KeysStage::SetUp(form) => match code {
                _ if form.request.is_some() => None,
                KeyCode::Enter if form.typing() => Some(Click::Confirm),
                _ if form.typing() => {
                    self.type_in(InputTarget::Devices(0), code, mods);
                    None
                }
                KeyCode::Tab | KeyCode::Right | KeyCode::Down => {
                    form.step_focus(1);
                    None
                }
                KeyCode::BackTab | KeyCode::Left | KeyCode::Up => {
                    form.step_focus(-1);
                    None
                }
                KeyCode::Enter => form.focused(),
                // No character is a shortcut here: it was meant for what was there before the
                // offer opened, and so is the Enter after it.
                KeyCode::Char(_) => {
                    form.rearm();
                    None
                }
                _ => None,
            },
            KeysStage::Key(shown) => match &mut shown.save {
                Some(save) => match code {
                    _ if save.request.is_some() => None,
                    KeyCode::Tab | KeyCode::Down => {
                        save.focus = (save.focus + 1) % SaveForm::SLOTS;
                        None
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        save.focus = (save.focus + SaveForm::SLOTS - 1) % SaveForm::SLOTS;
                        None
                    }
                    KeyCode::Left | KeyCode::Right if save.focus > 0 => {
                        save.focus = if save.focus == SaveForm::CONFIRM {
                            SaveForm::CANCEL
                        } else {
                            SaveForm::CONFIRM
                        };
                        None
                    }
                    KeyCode::Enter if save.focus == SaveForm::CANCEL => Some(Click::Cancel),
                    KeyCode::Enter => Some(Click::Confirm),
                    _ if save.focus == 0 => {
                        self.type_in(InputTarget::Devices(0), code, mods);
                        None
                    }
                    _ => None,
                },
                None => match code {
                    KeyCode::Tab | KeyCode::Right | KeyCode::Down => {
                        shown.focus = (shown.focus + 1) % KEY_BUTTONS.len();
                        None
                    }
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Up => {
                        shown.focus = (shown.focus + KEY_BUTTONS.len() - 1) % KEY_BUTTONS.len();
                        None
                    }
                    KeyCode::Enter => Some(shown.focused()),
                    KeyCode::Char('c') if plain => Some(Click::CopyKey),
                    KeyCode::Char('s') if plain => Some(Click::SaveKey),
                    _ => None,
                },
            },
            KeysStage::Status
            | KeysStage::Export(_)
            | KeysStage::Import(_)
            | KeysStage::Catch(_) => None,
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }

    // ----- worker events --------------------------------------------------------------

    /// The set-up step waiting for `request`, if it is on screen.
    fn waiting_form(&mut self, request: u64) -> Option<&mut SetUpForm> {
        match &mut self.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::SetUp(form) if form.request == Some(request) => Some(form),
                KeysStage::Status
                | KeysStage::Export(_)
                | KeysStage::Import(_)
                | KeysStage::SetUp(_)
                | KeysStage::Key(_)
                | KeysStage::Catch(_) => None,
            },
            _ => None,
        }
    }

    /// The copy of the key did not reach the clipboard: the page under the key no longer
    /// says it did.
    pub(super) fn recovery_copy_failed(&mut self) {
        if let Some(Modal::Keys(popup)) = &mut self.modal
            && let KeysStage::Key(shown) = &mut popup.stage
            && shown.note.as_deref() == Some(KEY_COPIED)
        {
            shown.note = Some(KEY_NOT_COPIED.to_owned());
        }
    }

    pub(super) fn on_recovery(&mut self, request: u64, outcome: RecoveryOutcome) {
        // Not the one under way (of a session that ended, say).
        if self.devices.recovery_request != Some(request) {
            return;
        }
        self.devices.recovery_request = None;
        // Nothing is under way any more that leaving would lose.
        self.devices.leave_asked = None;
        self.devices.leaving_anyway = false;
        let reset = self.devices.recovery_reset;
        // (The words for a step that is no longer on screen say where to go on.)
        let (step, gone) = match outcome {
            RecoveryOutcome::Done { key, old_key_left } => {
                // Whatever became of the popup meanwhile: this is the one chance to see
                // the key.
                let shown = ShownKey::new(key, reset, old_key_left);
                let typed = self.something_typed();
                match &mut self.modal {
                    Some(Modal::Keys(popup)) => {
                        popup.stage = KeysStage::Key(shown);
                        popup.focus = None;
                    }
                    // Nothing open: shown at once.
                    None if !self.help_open && !typed => {
                        self.devices.pending_key = Some(shown);
                        self.show_pending_key();
                    }
                    // The tick shows it once nothing else is open and nothing is typed.
                    None if !self.help_open => {
                        self.devices.pending_key = Some(shown);
                        self.show_toast(KEY_WAITS_FOR_TEXT);
                    }
                    _ => {
                        self.devices.pending_key = Some(shown);
                        self.show_toast(
                            "Your recovery key is ready: it is shown once this popup is closed.",
                        );
                    }
                }
                return;
            }
            RecoveryOutcome::NeedsPassword { rejected } => (
                SetUpStep::Password {
                    field: LineEdit::secret(),
                    rejected,
                },
                "Setting up recovery needs your account password: start it again from Key \
                 backup and recovery."
                    .to_owned(),
            ),
            RecoveryOutcome::Web { url } => (
                SetUpStep::Web { url },
                "Setting up recovery needs your approval on your account's web page: start \
                 it again from Key backup and recovery."
                    .to_owned(),
            ),
            RecoveryOutcome::BackupExists => (
                SetUpStep::BackupExists,
                Refusal::OlderBackup.long().to_owned(),
            ),
            RecoveryOutcome::LosesCaught => (
                SetUpStep::LosesCaught,
                "No new recovery key was made: it needs an answer from you. Start it again \
                 from Key backup and recovery."
                    .to_owned(),
            ),
            RecoveryOutcome::Failed(err) => (SetUpStep::Failed(err.clone()), err),
        };
        match self.waiting_form(request) {
            Some(form) => {
                form.request = None;
                form.show(step);
            }
            None => self.show_toast(gone),
        }
    }

    pub(super) fn on_recovery_key_saved(
        &mut self,
        request: u64,
        result: Result<std::path::PathBuf, String>,
    ) {
        let page = match &mut self.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Key(shown)
                    if shown
                        .save
                        .as_ref()
                        .is_some_and(|save| save.request == Some(request)) =>
                {
                    Some(shown)
                }
                KeysStage::Status
                | KeysStage::Export(_)
                | KeysStage::Import(_)
                | KeysStage::SetUp(_)
                | KeysStage::Key(_)
                | KeysStage::Catch(_) => None,
            },
            _ => None,
        };
        let Some(shown) = page else {
            match result {
                Ok(path) => self.show_toast(format!(
                    "Recovery key saved to {}",
                    crate::files::display(&path)
                )),
                Err(err) => self.show_toast(err),
            }
            return;
        };
        match result {
            Ok(path) => {
                shown.save = None;
                shown.note = Some(format!(
                    "Saved to {}. Only you can read the file here: keep a copy somewhere \
                     away from this device.",
                    crate::files::display(&path)
                ));
                // What is left to do.
                shown.focus = KEY_BUTTONS.len() - 1;
            }
            Err(err) => {
                if let Some(save) = &mut shown.save {
                    save.request = None;
                    save.error = Some(err);
                    save.focus = 0;
                }
            }
        }
    }

    /// The key that waits to be shown, on the key backup popup.
    fn show_pending_key(&mut self) {
        let Some(shown) = self.devices.pending_key.take() else {
            return;
        };
        self.open_keys();
        match &mut self.modal {
            Some(Modal::Keys(popup)) => popup.stage = KeysStage::Key(shown),
            // Not opened after all: kept for the next tick.
            _ => self.devices.pending_key = Some(shown),
        }
        self.dirty = true;
    }

    /// Called a few times a second, and when the worker says this device needs the
    /// recovery key: opens the popup that asks for it, once a session. It waits until
    /// nothing is typed any more (what they type would go into its key field, and an Enter
    /// would send it as a key), and until nothing else is open, the help included: it
    /// never takes the place of the login form or of another popup (the emoji picker
    /// has a search field of its own). Its Unlock counts only after the guard time. A device
    /// on which the account's identity was replaced is not asked: the window for that is the
    /// way on.
    pub(super) fn recovery_prompt_tick(&mut self) {
        if self.recovery_due && self.verify.security.is_some_and(|now| now.replaced) {
            self.recovery_due = false;
        }
        if !self.recovery_due
            || self.recovery_prompted
            || self.logged_out
            || self.verify.typing()
            || self.something_typed()
            || self.modal.is_some()
            || self.help_open
        {
            return;
        }
        self.recovery_prompted = true;
        self.open_modal(Modal::Recovery(RecoveryForm::prompted()));
        self.dirty = true;
    }

    /// Called a few times a second: shows a recovery key that came while another popup
    /// was open or something was typed, and the hint to set up recovery, once nothing else is
    /// open and nothing is typed any more.
    pub(super) fn recovery_tick(&mut self) {
        if self.modal.is_some()
            || self.help_open
            || !self.worker_live()
            || self.logged_out
            || self.user_id.is_none()
            || self.something_typed()
        {
            return;
        }
        if self.devices.pending_key.is_some() {
            self.show_pending_key();
            return;
        }
        // A key made before that may be nobody's: a new one is offered, once a session,
        // where one can be made here (otherwise the next start asks again).
        if self.devices.key_unconfirmed
            && !self.verify.typing()
            && self.recovery_reset_refusal().is_none()
        {
            self.devices.key_unconfirmed = false;
            self.open_keys();
            if let Some(Modal::Keys(popup)) = &mut self.modal {
                **popup = KeysPopup {
                    stage: KeysStage::SetUp(SetUpForm::unconfirmed()),
                    focus: None,
                };
            }
            self.dirty = true;
            return;
        }
        let security = self.verify.security;
        if !self.devices.recovery_hint
            || self.verify.typing()
            || security.map(|security| security.recovery) != Some(RecoveryStatus::NotSetUp)
            || self.recovery_set_up_refusal().is_some()
        {
            return;
        }
        self.devices.recovery_hint = false;
        self.open_keys();
        if let Some(Modal::Keys(popup)) = &mut self.modal {
            **popup = KeysPopup {
                stage: KeysStage::SetUp(SetUpForm::new(false, true)),
                focus: None,
            };
        }
        self.dirty = true;
    }
}
