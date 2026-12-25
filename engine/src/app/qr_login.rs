//! The app's side of logging in with a QR code: a page of the login screen
//! ([`LoginForm::code`](crate::modal::LoginForm::code)) that follows what the worker says.

use super::App;
use crate::devices::Click;
use crate::grant::{Digits, Modules};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::EditKeys;
use crate::matrix::{Left, MatrixCmd, QrLoginEnd, QrLoginStep};
use crate::modal::{LoginForm, Modal};
use crate::qr_login::{KeysFocus, QrLogin, Step, may_try_again};

impl App {
    /// The login by a code that is on screen.
    pub(super) fn qr_login(&self) -> Option<&QrLogin> {
        match &self.modal {
            Some(Modal::Login(form)) => form.code.as_deref(),
            _ => None,
        }
    }

    pub(super) fn qr_login_mut(&mut self) -> Option<&mut QrLogin> {
        match &mut self.modal {
            Some(Modal::Login(form)) => form.code.as_deref_mut(),
            _ => None,
        }
    }

    /// "Log in with a QR code" on the login screen. Whether the server offers it is asked
    /// now, not while its name is typed.
    pub(super) fn start_qr_login(&mut self) {
        let connected = self.worker_live();
        let offline_reason = self.offline_or_demo_reason();
        let Some(Modal::Login(form)) = &mut self.modal else {
            return;
        };
        if form.busy.is_some() || !form.allows_code() {
            return;
        }
        if !connected {
            form.set_attempt_error(offline_reason.to_owned());
            return;
        }
        let homeserver = form.homeserver.trim().to_owned();
        if homeserver.is_empty() {
            form.set_attempt_error("Enter your homeserver first.".to_owned());
            form.focus_slot(0);
            return;
        }
        self.devices.next_request += 1;
        let request = self.devices.next_request;
        form.show_code(QrLogin::new(request));
        self.send_matrix(MatrixCmd::LoginQr {
            request,
            homeserver,
        });
    }

    /// Has the worker stop the login: it says when what was begun is undone, and what may
    /// be left. `why`: where that was not the user's wish.
    fn stop_qr_login(&mut self, why: Option<QrLoginEnd>) {
        let connected = self.worker_live();
        let Some(qr) = self.qr_login_mut() else {
            return;
        };
        let left = qr.left_if_lost();
        if connected {
            qr.go(Step::Stopping { left, why });
            self.send_matrix(MatrixCmd::CancelLogin);
        } else {
            // Nobody is there to undo it, or to answer.
            let end = why.unwrap_or(QrLoginEnd::Cancelled);
            qr.go(Step::Ended { end, left });
        }
    }

    /// Back to the login screen, as it was.
    fn leave_qr_login(&mut self) {
        if let Some(Modal::Login(form)) = &mut self.modal {
            // Where it is not offered, the browser is the next thing to try, or the password
            // where there is none.
            let other_way = form.code.as_ref().is_some_and(
                |qr| matches!(qr.step, Step::Ended { end, .. } if !may_try_again(end)),
            );
            form.leave_code();
            if other_way {
                form.focus_slot(if form.allows_browser() {
                    LoginForm::BROWSER_BUTTON
                } else {
                    LoginForm::PASSWORD_BUTTON
                });
            }
        }
    }

    /// A control of the page. Esc is `Click::Cancel`.
    pub(super) fn qr_login_click(&mut self, click: Click) {
        let connected = self.worker_live();
        let Some(qr) = self.qr_login_mut() else {
            return;
        };
        let armed = qr.armed();
        match (&mut qr.step, click) {
            (
                Step::Making | Step::Code(_) | Step::Digits(_) | Step::Approve { .. },
                Click::Cancel,
            ) => self.stop_qr_login(None),
            // The device is logged in by now: what stopping means is said first, and to
            // go on is the answer that is ready.
            (Step::Keys { asked: None }, Click::Cancel) => qr.go(Step::Keys {
                asked: Some(KeysFocus::GoOn),
            }),
            (Step::Keys { asked: Some(_) }, Click::Cancel) => {
                qr.go(Step::Keys { asked: None });
            }
            (Step::Keys { asked: Some(_) }, Click::Confirm) if armed => self.stop_qr_login(None),
            (Step::Digits(digits), Click::Confirm) => {
                if let Some(digits) = digits.send(connected) {
                    let request = qr.request;
                    self.send_matrix(MatrixCmd::LoginQrDigits { request, digits });
                }
            }
            (Step::Ended { .. }, Click::Cancel) => self.leave_qr_login(),
            (Step::Ended { end, .. }, Click::NewCode) if armed && may_try_again(*end) => {
                self.leave_qr_login();
                self.start_qr_login();
            }
            _ => {}
        }
    }

    pub(super) fn on_qr_login_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(qr) = self.qr_login_mut() else {
            return;
        };
        let armed = qr.armed();
        if let Some(digits) = qr.digits_mut()
            && code != KeyCode::Enter
        {
            digits.edit(|field| field.handle_key(code, mods, EditKeys::FULL));
            return;
        }
        let click = match (&mut qr.step, code) {
            (Step::Digits(_), KeyCode::Enter) => Some(Click::Confirm),
            (
                Step::Keys { asked: Some(focus) },
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right,
            ) => {
                *focus = match focus {
                    KeysFocus::GoOn => KeysFocus::Stop,
                    KeysFocus::Stop => KeysFocus::GoOn,
                };
                None
            }
            (Step::Keys { asked: Some(focus) }, KeyCode::Enter) if armed => Some(match focus {
                KeysFocus::GoOn => Click::Cancel,
                KeysFocus::Stop => Click::Confirm,
            }),
            (Step::Ended { end, .. }, KeyCode::Enter) if armed => Some(if may_try_again(*end) {
                Click::NewCode
            } else {
                Click::Cancel
            }),
            (Step::Ended { .. }, KeyCode::Char('n')) if plain => Some(Click::NewCode),
            _ => None,
        };
        if let Some(click) = click {
            self.qr_login_click(click);
        }
    }

    /// The worker is a new one: a login that was under way is lost with the old one, and
    /// with it the tokens to log its device out with.
    pub(super) fn qr_login_restarted(&mut self) {
        if let Some(qr) = self.qr_login_mut()
            && !matches!(qr.step, Step::Ended { .. })
        {
            let left = qr.left_if_lost();
            let end = QrLoginEnd::Failed;
            qr.go(Step::Ended { end, left });
        }
    }

    /// A login by a code that ended, and may have left a device that the user has not
    /// been told of yet, or not for long: the login screen that opens next (the worker is
    /// a new one) goes on showing it.
    pub(super) fn qr_login_to_tell(&mut self) -> Option<Box<QrLogin>> {
        let Some(Modal::Login(form)) = &mut self.modal else {
            return None;
        };
        form.code
            .take_if(|qr| matches!(qr.step, Step::Ended { left, .. } if left != Left::Nothing))
    }

    /// The session begins although the user wanted to stop the login: it was complete
    /// before the worker heard, or was being saved.
    pub(super) fn login_too_late_to_stop(&self) -> bool {
        self.qr_login()
            .is_some_and(|qr| matches!(qr.step, Step::Stopping { .. }))
            || matches!(&self.modal, Some(Modal::Login(form)) if form.too_late_to_stop())
    }

    pub(super) fn on_qr_login(&mut self, request: u64, step: QrLoginStep) {
        let Some(qr) = self.qr_login_mut().filter(|qr| qr.request == request) else {
            return;
        };
        if let Step::Stopping { left, why } = &mut qr.step {
            match step {
                // Said before the worker heard: only what may be left can change.
                QrLoginStep::Code(_) | QrLoginStep::Scanned => {}
                QrLoginStep::Approve { .. } => *left = Left::IfApproved,
                QrLoginStep::Keys => *left = Left::Device,
                QrLoginStep::Ended {
                    left: Left::Nothing,
                    ..
                } if why.is_none() => self.leave_qr_login(),
                QrLoginStep::Ended { end, left } => {
                    let end = why.unwrap_or(end);
                    qr.go(Step::Ended { end, left });
                }
            }
            return;
        }
        match step {
            QrLoginStep::Code(data) => match Modules::new(&data.0) {
                Some(code) => qr.go(Step::Code(code)),
                None => {
                    tracing::warn!("the login code is too long to be shown");
                    self.stop_qr_login(Some(QrLoginEnd::Failed));
                }
            },
            QrLoginStep::Scanned => qr.go(Step::Digits(Digits::new())),
            QrLoginStep::Approve { user_code } => qr.go(Step::Approve { user_code }),
            QrLoginStep::Keys => qr.go(Step::Keys { asked: None }),
            QrLoginStep::Ended { end, left } => qr.go(Step::Ended { end, left }),
        }
    }
}

#[cfg(test)]
mod tests;
