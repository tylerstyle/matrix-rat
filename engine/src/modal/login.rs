//! The two windows that let somebody in: the login form, also in the form that logs in again to a
//! session that has ended, and the question for the recovery key of the encryption.
//!
//! What sending them does is in `app/login.rs`. A login by QR code has its state in `qr_login.rs`.

use crate::lineedit::LineEdit;
use crate::matrix::{Hold, ReauthKind, ReauthTarget};
use crate::qr_login::QrLogin;

#[derive(Clone, PartialEq, Eq)]
pub struct ReauthInfo {
    pub user_id: String,
    pub device_id: String,
    pub kind: ReauthKind,
}

/// Hand-written: whose account and which device stay out of logs.
impl std::fmt::Debug for ReauthInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReauthInfo")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct LoginForm {
    pub homeserver: LineEdit,
    pub username: LineEdit,
    pub password: LineEdit,
    /// 0–2 are the text fields, 3 to 5 the three login buttons, 6 "Log out" (on the
    /// re-authenticate form only), 7 "Try again" (after a start that could not open the
    /// saved session only).
    pub focus: usize,
    /// A progress message while a login is running; input is locked meanwhile.
    pub busy: Option<String>,
    pub error: Option<String>,
    /// Whether `error` came from a login/restore/logout attempt (cleared on edit),
    /// rather than from why login is needed or why the profile is blocked.
    pub error_from_attempt: bool,
    /// Non-error informational notice shown when entering re-authenticate mode.
    pub note: Option<String>,
    /// Shown during a browser login, in case the browser did not open by itself.
    pub browser_url: Option<String>,
    /// The login by a QR code, from its start until the user has seen how it ended: the
    /// form shows only that, and is `busy` all the while (nothing else of it works).
    pub code: Option<Box<QrLogin>>,
    /// There is no login by a QR code here (the browser app).
    pub no_code: bool,
    /// Why there is no login by the browser here (the browser's, on a page on plain
    /// http elsewhere than this machine); None where there is one.
    pub no_browser: Option<&'static str>,
    /// Present after a soft logout: homeserver and user are fixed so logging in again
    /// preserves the device and local encrypted store.
    pub reauth: Option<ReauthInfo>,
    /// After a start that could not open the saved session: why. "Try again" comes
    /// first; a login makes a new device (and none is offered for [`Hold::Newer`]).
    pub blocked: Option<Hold>,
}

impl Default for LoginForm {
    fn default() -> Self {
        Self {
            homeserver: LineEdit::new(),
            username: LineEdit::new(),
            password: LineEdit::secret(),
            focus: 0,
            busy: None,
            error: None,
            error_from_attempt: false,
            note: None,
            browser_url: None,
            code: None,
            no_code: false,
            no_browser: None,
            reauth: None,
            blocked: None,
        }
    }
}

impl LoginForm {
    pub const FIELDS: usize = 3;
    pub const PASSWORD_BUTTON: usize = 3;
    pub const BROWSER_BUTTON: usize = 4;
    pub const CODE_BUTTON: usize = 5;
    pub const LOGOUT_BUTTON: usize = 6;
    pub const TRY_AGAIN_BUTTON: usize = 7;
    const SLOTS: usize = 8;

    /// What a login by a QR code is called while it goes on.
    const BY_CODE: &str = "Logging in with a QR code…";

    /// What the form says under why a start could not open the saved session.
    pub const BLOCKED_NOTE: &str = "Try again once that is mended. Logging in instead \
         makes this a new device: the old store is set aside with its keys, not deleted.";
    /// The same, when a newer matrix-rat wrote the saved session: no login is offered.
    pub const NEWER_NOTE: &str = "Start a matrix-rat that is at least as new as the one \
         that last used this profile. This one changes nothing here.";

    /// What the form says while it asks whether to log out: what that loses.
    pub const LOGOUT_OFFER: &str = "Log out here? It deletes this device's keys and the \
         messages kept here; messages you cannot decrypt elsewhere stay unreadable unless \
         your keys are backed up. The device stays listed on your account.";
    /// The same in few words, for where these have no room. More that is lost may follow.
    pub const LOGOUT_OFFER_SHORT: &str = "Log out here? Lost: messages here, keys not backed up";

    pub fn new(error: Option<String>) -> Self {
        Self {
            homeserver: LineEdit::from("matrix.org"),
            error,
            ..Self::default()
        }
    }

    /// After a start that could not open the saved session (`reason` says why): "Try
    /// again" has the focus.
    pub fn blocked(hold: Hold, reason: String) -> Self {
        let note = if hold == Hold::Newer {
            Self::NEWER_NOTE
        } else {
            Self::BLOCKED_NOTE
        };
        Self {
            homeserver: LineEdit::from("matrix.org"),
            focus: Self::TRY_AGAIN_BUTTON,
            error: Some(reason),
            note: Some(note.to_owned()),
            blocked: Some(hold),
            ..Self::default()
        }
    }

    /// Whether the form offers "Try again".
    pub fn can_try_again(&self) -> bool {
        self.blocked.is_some()
    }

    /// What the form says while the saved session is opened again ("Try again").
    pub const TRYING_AGAIN: &str = "Trying again…";

    /// Whether the saved session is being opened again: that cannot be stopped, and
    /// what comes of it replaces the form.
    pub fn retrying(&self) -> bool {
        self.busy.as_deref() == Some(Self::TRYING_AGAIN)
    }

    /// What the form says when Esc came too late ([`Self::too_late_to_stop`]).
    const TOO_LATE: &str = "This login cannot be stopped any more; it is over in a moment.";

    /// Records an error produced by an explicit attempt (cleared once the user edits a field).
    pub fn set_attempt_error(&mut self, error: String) {
        self.error = Some(error);
        self.error_from_attempt = true;
    }

    /// Clears any displayed error and its attempt flag.
    pub fn clear_error(&mut self) {
        self.error = None;
        self.error_from_attempt = false;
    }

    /// Clears the displayed error only when it came from a previous attempt, preserving
    /// `NeedLogin` and `blocked` explanations while the user types.
    pub fn clear_attempt_error(&mut self) {
        if self.error_from_attempt {
            self.clear_error();
        }
    }

    /// The login the user stopped had begun to be saved, or failed and is being logged out
    /// again, and is finished (the form is under way again: Esc had given it back).
    pub fn stopped_too_late(&mut self) {
        self.code = None;
        self.browser_url = None;
        self.clear_error();
        self.busy = Some(Self::TOO_LATE.to_owned());
    }

    /// Whether the login under way was stopped too late: what comes of it is waited for.
    pub fn too_late_to_stop(&self) -> bool {
        self.busy.as_deref() == Some(Self::TOO_LATE)
    }

    /// Whether what is under way cannot be stopped: Esc does nothing.
    pub fn cannot_stop(&self) -> bool {
        self.retrying() || self.too_late_to_stop()
    }

    /// Whether the homeserver, as typed or as the session that is logged in again was
    /// saved with it, is one on plain http that is not this machine: what goes there can
    /// be read, and changed, on the way. (Without `http://` before it, an address is asked
    /// for by https.)
    pub fn plain_http(&self) -> bool {
        self.offers_login()
            && url::Url::parse(self.homeserver.as_str().trim())
                .is_ok_and(|url| url.scheme() == "http" && !crate::matrix::https_or_loopback(&url))
    }

    /// Whether the form offers a login at all: not on a profile a newer matrix-rat wrote.
    pub fn offers_login(&self) -> bool {
        self.blocked != Some(Hold::Newer)
    }

    pub fn reauth(target: ReauthTarget, note: String) -> Self {
        let focus = match target.kind {
            ReauthKind::Password => 2,
            ReauthKind::Browser => Self::BROWSER_BUTTON,
        };
        Self {
            homeserver: LineEdit::from(target.homeserver),
            username: LineEdit::from(target.user_id.clone()),
            password: LineEdit::secret(),
            focus,
            busy: None,
            error: None,
            error_from_attempt: false,
            note: Some(note),
            browser_url: None,
            code: None,
            no_code: false,
            no_browser: None,
            reauth: Some(ReauthInfo {
                user_id: target.user_id,
                device_id: target.device_id,
                kind: target.kind,
            }),
            blocked: None,
        }
    }

    /// The form without its login by the browser where none can be offered (see
    /// `App::set_browser_login_offered`). Only the login screen says why: a login again
    /// by the browser keeps its button (it has no other, and the login's error then says
    /// why it cannot be done here), and one by password never shows one.
    pub fn browser_login(mut self, offered: bool) -> Self {
        if !offered && self.reauth.is_none() {
            self.no_browser = Some(Self::NO_BROWSER);
            if self.focus == Self::BROWSER_BUTTON {
                self.focus = Self::PASSWORD_BUTTON;
            }
        }
        self
    }

    const NO_BROWSER: &str = "A login by the browser needs this page on https (or on \
         localhost); log in with a password here.";

    pub fn is_reauth(&self) -> bool {
        self.reauth.is_some()
    }

    /// The form with the login by a QR code only where there is one.
    pub fn code_login(mut self, offered: bool) -> Self {
        self.no_code = !offered;
        if !self.can_focus(self.focus) {
            self.focus = Self::PASSWORD_BUTTON;
        }
        self
    }

    /// The login by a QR code makes a new device: it is not a way to log in again.
    pub fn allows_code(&self) -> bool {
        !self.no_code && self.offers_login() && !self.is_reauth()
    }

    /// Shows the login by a code in place of the form.
    pub fn show_code(&mut self, login: QrLogin) {
        self.clear_error();
        self.browser_url = None;
        self.busy = Some(Self::BY_CODE.to_owned());
        self.code = Some(Box::new(login));
    }

    /// Back to the form.
    pub fn leave_code(&mut self) {
        self.busy = None;
        self.code = None;
    }

    pub fn allows_password(&self) -> bool {
        self.offers_login()
            && matches!(
                &self.reauth,
                None | Some(ReauthInfo {
                    kind: ReauthKind::Password,
                    ..
                })
            )
    }

    pub fn allows_browser(&self) -> bool {
        self.no_browser.is_none()
            && self.offers_login()
            && matches!(
                &self.reauth,
                None | Some(ReauthInfo {
                    kind: ReauthKind::Browser,
                    ..
                })
            )
    }

    pub fn can_focus(&self, slot: usize) -> bool {
        if slot == Self::TRY_AGAIN_BUTTON {
            return self.can_try_again();
        }
        if !self.offers_login() {
            return false;
        }
        match &self.reauth {
            None => {
                slot < Self::LOGOUT_BUTTON
                    && (slot != Self::BROWSER_BUTTON || self.no_browser.is_none())
                    && (slot != Self::CODE_BUTTON || self.allows_code())
            }
            Some(info) => {
                slot == Self::LOGOUT_BUTTON
                    || match info.kind {
                        ReauthKind::Password => slot == 2 || slot == Self::PASSWORD_BUTTON,
                        ReauthKind::Browser => slot == Self::BROWSER_BUTTON,
                    }
            }
        }
    }

    pub fn focus_slot(&mut self, slot: usize) {
        if self.can_focus(slot) {
            self.focus = slot;
        }
    }

    pub fn field_mut(&mut self) -> Option<&mut LineEdit> {
        if !self.can_focus(self.focus) {
            return None;
        }
        match self.focus {
            0 => Some(&mut self.homeserver),
            1 => Some(&mut self.username),
            2 => Some(&mut self.password),
            _ => None,
        }
    }

    pub fn field_at_mut(&mut self, slot: usize) -> Option<&mut LineEdit> {
        if !self.can_focus(slot) {
            return None;
        }
        match slot {
            0 => Some(&mut self.homeserver),
            1 => Some(&mut self.username),
            2 => Some(&mut self.password),
            _ => None,
        }
    }

    /// [`Self::field_at_mut`], to read.
    pub fn field_at(&self, slot: usize) -> Option<&LineEdit> {
        if !self.can_focus(slot) {
            return None;
        }
        match slot {
            0 => Some(&self.homeserver),
            1 => Some(&self.username),
            2 => Some(&self.password),
            _ => None,
        }
    }

    pub fn next(&mut self) {
        let mut slot = self.focus;
        for _ in 0..Self::SLOTS {
            slot = (slot + 1) % Self::SLOTS;
            if self.can_focus(slot) {
                break;
            }
        }
        self.focus = slot;
    }

    pub fn previous(&mut self) {
        let mut slot = self.focus;
        for _ in 0..Self::SLOTS {
            slot = (slot + Self::SLOTS - 1) % Self::SLOTS;
            if self.can_focus(slot) {
                break;
            }
        }
        self.focus = slot;
    }
}

#[derive(Clone)]
pub struct RecoveryForm {
    pub key: LineEdit,
    pub busy: bool,
    pub error: Option<String>,
    /// Unlock (Enter or the button) counts from this moment on. Set when the popup
    /// opened by itself: an Enter meant for what was there before must not send what
    /// was typed as a key.
    pub armed_at: Option<crate::time::Instant>,
}

impl Default for RecoveryForm {
    fn default() -> Self {
        Self {
            key: LineEdit::secret(),
            busy: false,
            error: None,
            armed_at: None,
        }
    }
}

impl RecoveryForm {
    /// The popup that opens by itself when this device needs the key: Unlock counts
    /// only after [`crate::verify::GUARD`], as on the set-up offer.
    pub fn prompted() -> Self {
        Self {
            armed_at: Some(crate::time::Instant::now() + crate::verify::GUARD),
            ..Self::default()
        }
    }

    /// Unlock counts (the guard time is over, or there was none).
    pub fn armed(&self) -> bool {
        self.armed_at
            .is_none_or(|at| crate::time::Instant::now() >= at)
    }
}

// Hand-written so the password and the recovery key can never end up in a log.
impl std::fmt::Debug for LoginForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginForm")
            .field("homeserver", &self.homeserver)
            .field("username", &self.username)
            .field("focus", &self.focus)
            .field("busy", &self.busy)
            .field("code", &self.code)
            .field("reauth", &self.reauth.as_ref().map(|r| r.kind))
            .field("blocked", &self.blocked)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RecoveryForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryForm")
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
