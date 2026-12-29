//! The login screen: sending the form, going through its fields, logging in again to a session
//! that has ended or logging out of it there, and the question for the recovery key. A login by
//! QR code is in `qr_login.rs`, what a logout loses in `logout.rs`, setting up a recovery key in
//! `recovery.rs`.

use super::App;
use crate::app::question::{About, By, Pressed};
use crate::matrix::MatrixCmd;
use crate::modal::{LoginForm, Modal};

impl App {
    /// Whether the session has ended (logged out or waiting on the login/reauth form).
    pub fn is_logged_out(&self) -> bool {
        self.logged_out
    }

    /// The login screen is up: a login may be under way, also one Esc was just pressed
    /// for. At the end, the shell gives the worker longer: one that is being saved is
    /// finished first (`matrix::saving`).
    pub fn login_open(&self) -> bool {
        matches!(self.modal, Some(Modal::Login(_)))
    }

    pub(super) fn submit_login(&mut self, browser: bool) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() {
            return;
        }
        if browser && !form.allows_browser() {
            return;
        }
        if !browser && !form.allows_password() {
            return;
        }
        if !connected {
            return self.refuse(offline_reason);
        }
        form.clear_error();
        form.browser_url = None;
        // In the browser the page itself goes to the account service.
        let waiting = if self.platform.is_browser() {
            "Going to the login page…"
        } else {
            "Waiting for your browser…"
        };
        let command = if form.is_reauth() {
            if browser {
                form.busy = Some(waiting.to_owned());
                MatrixCmd::ReauthBrowser
            } else {
                form.busy = Some("Re-authenticating…".to_owned());
                MatrixCmd::ReauthPassword {
                    password: form.password.take_secret(),
                }
            }
        } else if browser {
            form.busy = Some(waiting.to_owned());
            MatrixCmd::LoginBrowser {
                homeserver: form.homeserver.as_str().to_owned(),
            }
        } else {
            form.busy = Some("Logging in…".to_owned());
            MatrixCmd::LoginPassword {
                homeserver: form.homeserver.as_str().to_owned(),
                username: form.username.as_str().to_owned(),
                password: form.password.take_secret(),
            }
        };
        self.send_matrix(command);
    }

    /// Whether the open window is the form to log in to a session again, and nothing is under
    /// way there: that one has a "Log out".
    pub(super) fn login_has_logout(&self) -> bool {
        matches!(&self.modal, Some(Modal::Login(form)) if form.is_reauth() && form.busy.is_none())
    }

    /// That form asks whether to log out, and says what is lost, though the button was not
    /// pressed. Not where that could not be done.
    fn login_asks_to_log_out(&mut self) {
        if self.login_has_logout()
            && self.worker_live()
            && let Some(here) = self.here()
        {
            self.asking.ask(About::LogoutAtLogin, here, By::Press);
            self.asking.stays = true;
        }
    }

    /// Esc on the login form: it asks whether to log out, or that is taken back. The focus
    /// stays: confirming is an act of its own (Tab to "Log out" and Enter, or a tap on it),
    /// never Enter right after Esc.
    pub(super) fn login_escaped(&mut self) {
        if self.question().is_some() {
            self.asking.withdraw();
        } else if self.login_has_logout() && !self.worker_live() {
            self.refuse(self.offline_or_demo_reason());
        } else {
            self.login_asks_to_log_out();
        }
    }

    /// Moves the focus of the login form: it asks whether to log out once the focus is on
    /// "Log out".
    pub(super) fn move_login_focus(&mut self, moves: impl FnOnce(&mut LoginForm)) {
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() {
            return;
        }
        let before = form.focus;
        moves(form);
        if form.focus != before && form.focus == LoginForm::LOGOUT_BUTTON {
            self.login_asks_to_log_out();
        }
    }

    /// "Log out" on the form to log in to a session again (Enter on it, a tap or a click),
    /// which asks first. The session goes, here only: its token no longer works, so the
    /// server cannot be told.
    pub(super) fn logout_from_login(&mut self) {
        if !self.login_has_logout() {
            return;
        }
        if !self.worker_live() {
            return self.refuse(self.offline_or_demo_reason());
        }
        let pressed = self.pressed(About::LogoutAtLogin);
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        match pressed {
            Pressed::Yes => {}
            Pressed::Asks => return form.focus_slot(LoginForm::LOGOUT_BUTTON),
            Pressed::Waits => return,
        }
        form.clear_error();
        form.busy = Some("Logging out…".to_owned());
        self.send_matrix(MatrixCmd::Logout);
        // At once: a quit before the worker is done must not leave them.
        self.forget_what_the_account_kept();
    }

    /// "Try again" after a start that could not open the saved session: the worker
    /// restores it again (and says again what is in the way, if something still is).
    pub(super) fn retry_restore(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() || !form.can_try_again() {
            return;
        }
        if !connected {
            return self.refuse(offline_reason);
        }
        form.clear_error();
        form.busy = Some(LoginForm::TRYING_AGAIN.to_owned());
        self.send_matrix(MatrixCmd::RetryRestore);
    }

    pub(super) fn submit_recovery(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Recovery(form)) = &mut self.modal else {
            return;
        };
        // Not in the first moment of a popup that opened by itself.
        if form.busy || !form.armed() || form.key.trim().is_empty() {
            return;
        }
        if !connected {
            form.error = Some(offline_reason.to_owned());
            return;
        }
        form.busy = true;
        form.error = None;
        // Not kept in the form once it is on its way.
        let key = form.key.take_secret();
        self.devices.key_at_work = true;
        self.send_matrix(MatrixCmd::Recover { key });
    }
}

#[cfg(test)]
mod tests;
