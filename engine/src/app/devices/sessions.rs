//! The window with the account's sessions: renaming one, signing one out (with the password, or
//! on the server's web page) and verifying one. Adding a device from there is in
//! `app/grant.rs`.

use crate::app::App;
use crate::devices::{Click, Rename, SessionStage, SessionsPopup, SignOut, label};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::LineEdit;
use crate::matrix::{DeviceTrust, DevicesCmd, MatrixCmd, SessionTrust, SignOutOutcome, VerifyCmd};
use crate::modal::Modal;
use crate::ui::hit::InputTarget;
use crate::verify::{Standing, VerifyPopup, keys_missing};

impl App {
    pub(super) fn sessions_click(&mut self, click: Click) {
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
                self.show_toast(self.offline_or_demo_notice());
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

    pub(in crate::app) fn on_sessions_key(&mut self, code: KeyCode, mods: KeyModifiers) {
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

    pub(super) fn on_signed_out(&mut self, request: u64, outcome: SignOutOutcome) {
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
}

#[cfg(test)]
mod tests;
