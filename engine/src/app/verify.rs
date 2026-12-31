//! The app's side of device verification: actions, popup keys and worker events.

use super::{App, NOT_CONNECTED_NOTICE};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::LineEdit;
use crate::matrix::{
    Answer, DeviceTrust, Identity, MatrixCmd, OwnKeys, RecoveryStatus, Security, SetUpOutcome,
    VerifyCmd, VerifyStage, VerifyUpdate,
};
use crate::modal::{Modal, RecoveryForm};
use crate::time::Instant;
use crate::ui::hit::InputTarget;
use crate::verify::{
    Approval, Button, KEYS_LOST, KEYS_SENT_AGAIN, PeopleRefusal, PopupKind, Standing, VerifyPopup,
    end_note, keys_missing, stuck,
};

/// A note after a request was closed without an answer.
const LEFT_OPEN: &str = "Not answered here: another device of yours still can";

impl App {
    /// The verification popup is showing the running verification.
    fn flow_popup_open(&self) -> bool {
        matches!(&self.modal, Some(Modal::Verify(popup)) if popup.kind == PopupKind::Flow)
    }

    /// Whether what is on screen makes way for a verification that the user opens. The login
    /// form does not, and nor do popups the user is busy with.
    fn makes_way_for_verification(&self) -> bool {
        match &self.modal {
            None | Some(Modal::Emoji(_) | Modal::Verify(_)) => true,
            Some(Modal::Recovery(form)) => !form.busy,
            Some(Modal::UserInfo(popup)) => popup.busy.is_none(),
            _ => false,
        }
    }

    /// Whether a request that came in may take the screen by itself: not over something that
    /// is typed, nor over the window that says why there is nothing to type any more. The
    /// status line shows it meanwhile, and opens it at any time.
    fn may_show_request(&self) -> bool {
        let says_why = matches!(
            &self.modal,
            Some(Modal::Verify(popup)) if popup.kind.in_place_of_a_field().is_some()
        );
        self.makes_way_for_verification()
            && !says_why
            && !self.verify.typing()
            && !self.something_typed()
    }

    /// News from the worker belongs to the session that is logged in. Between a logout
    /// (or an expired session) and the next login, whatever the old session still had
    /// queued is dropped.
    fn session_live(&self) -> bool {
        self.user_id.is_some()
    }

    /// "Verify this device": asks the user's other devices, or offers what fits better.
    pub(super) fn start_verification(&mut self) {
        if self.is_demo() {
            return self.show_toast("Not connected to an account");
        }
        if !self.worker_live() {
            // What is wrong with this device can be read all the same.
            let standing = self.verify.security.map(|security| security.standing());
            if standing == Some(Standing::OwnKeysGone) {
                return self.open_modal(Modal::Verify(VerifyPopup::status()));
            }
            return self.show_toast(NOT_CONNECTED_NOTICE);
        }
        if self.verify.active().is_some() {
            if self.makes_way_for_verification() {
                self.verify.deferred = false;
                self.open_modal(Modal::Verify(VerifyPopup::flow()));
            }
            return;
        }
        let security = self.verify.security.unwrap_or_default();
        match security.standing() {
            // Without its own keys on the server nobody could verify it either, and what to do
            // about that is said there. Where it is not known yet what the device needs, that is
            // said instead of asking nobody.
            Standing::OwnKeysGone | Standing::Verified | Standing::Checking => {
                self.open_modal(Modal::Verify(VerifyPopup::status()));
            }
            Standing::NotSetUp => self.open_modal(Modal::Verify(VerifyPopup::set_up())),
            // First what it means; the ways to verify this device are right there.
            Standing::Replaced => self.open_modal(Modal::Verify(VerifyPopup::replaced())),
            // Verified, but the signing keys did not come: the ways to get them.
            Standing::KeysMissing => {
                self.open_modal(Modal::Verify(VerifyPopup::keys_missing()));
            }
            // Nothing can vouch for this device.
            Standing::Unverified if stuck(&security) => {
                self.open_modal(Modal::Verify(VerifyPopup::status()));
            }
            Standing::Unverified
                if !security.other_devices && security.recovery == RecoveryStatus::NeedsKey =>
            {
                // No device to verify with, but the recovery key does the same job.
                self.open_modal(Modal::Recovery(RecoveryForm::default()));
            }
            Standing::Unverified => {
                self.verify.dismissed = None;
                self.send_matrix(MatrixCmd::Verification(VerifyCmd::Request));
            }
        }
    }

    /// A button of the verification popup, clicked or chosen with Enter. It only counts
    /// if the popup shows it right now, and (but for Close) not in the first moment
    /// after the buttons appeared or changed (see `VerifyPopup::takes`).
    pub(super) fn verify_button(&mut self, button: Button) {
        let allowed = match (&self.modal, button) {
            // From the status line.
            (_, Button::Show) => true,
            (Some(Modal::Verify(popup)), _) => {
                popup.buttons(&self.verify).contains(&button) && popup.takes(button)
            }
            _ => false,
        };
        if allowed {
            self.press(button);
        }
    }

    #[cfg(test)]
    pub(super) fn verify_button_for_test(&mut self, button: Button) {
        self.press(button);
    }

    fn press(&mut self, button: Button) {
        let connected = self.worker_live();
        let offline = self.offline_or_demo_notice();
        let flow = self.verify.active().map(|f| f.flow);
        let answer =
            |answer| flow.map(|flow| MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
        let send = match button {
            Button::Accept | Button::Start | Button::Match | Button::Mismatch | Button::Retry
                if !connected =>
            {
                self.show_toast(offline);
                None
            }
            // (Their request came before it was known, or it became so meanwhile.)
            Button::Accept | Button::Start | Button::Match
                if self.verify.person_refused(Instant::now()).is_some() =>
            {
                if let Some(why) = self.verify.person_refused(Instant::now()) {
                    self.show_toast(why.long());
                }
                None
            }
            Button::Accept => answer(Answer::Accept),
            Button::Start => answer(Answer::Start),
            Button::Match => answer(Answer::Match),
            // The other side hears about it; the popup explains what it means.
            Button::Mismatch => answer(Answer::Mismatch),
            // Withdraws the unanswered request and sends a new one; same popup.
            Button::Retry => answer(Answer::Retry),
            // The user is done with it: tell the other side and get out of the way.
            Button::Decline | Button::Cancel => {
                let command = answer(Answer::Cancel);
                self.verify.dismissed = flow;
                self.verify.flow = None;
                self.close_verify_popup();
                command
            }
            // A request that was not answered here, or cannot be: left as it is, for the user's
            // other devices, and out of the way of verifying this one. (Behind another window it
            // still waits to be seen.)
            Button::Close if self.verify.requested() && self.flow_popup_open() => {
                if self.verify.request_refused(Instant::now()).is_none() {
                    self.show_toast(LEFT_OPEN);
                }
                let command = answer(Answer::Leave);
                self.verify.dismissed = flow;
                self.verify.flow = None;
                self.close_verify_popup();
                command
            }
            Button::Close => {
                self.forget_finished_flow();
                self.close_verify_popup();
                None
            }
            Button::Show => {
                if self.verify.flow.is_some() && self.makes_way_for_verification() {
                    self.verify.deferred = false;
                    self.open_modal(Modal::Verify(VerifyPopup::flow()));
                }
                None
            }
            Button::SetUp | Button::TryAgain => self.submit_set_up(),
            Button::OpenPage => {
                if let Some(Modal::Verify(popup)) = &self.modal
                    && let Some(Approval::Page(url)) = &popup.approval
                {
                    let url = url.clone();
                    self.open_externally(url);
                    self.show_toast(crate::recovery::APPROVE_OPENED);
                }
                None
            }
            // This device lacks the signing keys: a new verification brings them.
            Button::VerifyAgain => {
                if !connected {
                    self.show_toast(offline);
                    None
                } else {
                    self.forget_finished_flow();
                    self.close_verify_popup();
                    self.verify.dismissed = None;
                    Some(MatrixCmd::Verification(VerifyCmd::Request))
                }
            }
            // So does the recovery key.
            Button::RecoveryKey => {
                self.forget_finished_flow();
                self.open_modal(Modal::Recovery(RecoveryForm::default()));
                None
            }
        };
        if let Some(command) = send {
            self.send_matrix(command);
        }
    }

    /// Sends the set-up request, with the password if the field is shown. The password
    /// leaves the popup as it is sent.
    fn submit_set_up(&mut self) -> Option<MatrixCmd> {
        if self.verify.setting_up {
            return None;
        }
        if !self.worker_live() {
            let reason = self.offline_or_demo_reason();
            if let Some(Modal::Verify(popup)) = &mut self.modal
                && popup.password.is_some()
            {
                popup.say_why_not(reason);
            } else {
                self.show_toast(self.offline_or_demo_notice());
            }
            return None;
        }
        let Some(Modal::Verify(popup)) = &mut self.modal else {
            return None;
        };
        let password = match &mut popup.password {
            Some(typed) if typed.is_empty() => return None,
            Some(typed) => Some(typed.take_secret()),
            None => None,
        };
        popup.password_error = None;
        self.verify.setting_up = true;
        Some(MatrixCmd::Verification(VerifyCmd::SetUp { password }))
    }

    /// The popup leaves a verification that is over: it is not shown again.
    fn forget_finished_flow(&mut self) {
        if self.verify.active().is_none() {
            self.verify.flow = None;
        }
    }

    fn close_verify_popup(&mut self) {
        if matches!(self.modal, Some(Modal::Verify(_))) {
            self.modal = None;
        }
    }

    pub(super) fn on_verify_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Verify(popup)) = &mut self.modal else {
            return;
        };
        let state = &self.verify;
        let typing = popup.field_focused && popup.has_field(state);
        // No character is a shortcut here.
        if !typing
            && matches!(
                code,
                KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
            )
        {
            return popup.still_typed();
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        let pressed = match code {
            // Space never chooses a button: it is too easy to type by accident.
            KeyCode::Enter if typing => Some(Button::SetUp),
            KeyCode::Enter => popup.focused(state),
            KeyCode::Up if popup.most > 0 && !typing => {
                popup.scroll_by(-1);
                None
            }
            KeyCode::Down if popup.most > 0 && !typing => {
                popup.scroll_by(1);
                None
            }
            KeyCode::PageUp => {
                popup.scroll_by(-(popup.page.max(1) as isize));
                None
            }
            KeyCode::PageDown => {
                popup.scroll_by(popup.page.max(1) as isize);
                None
            }
            KeyCode::Tab | KeyCode::Down => {
                popup.step(state, 1);
                None
            }
            KeyCode::BackTab | KeyCode::Up => {
                popup.step(state, -1);
                None
            }
            KeyCode::Right if !typing => {
                popup.step(state, 1);
                None
            }
            KeyCode::Left if !typing => {
                popup.step(state, -1);
                None
            }
            _ if typing => {
                self.type_in(InputTarget::VerifyPassword, code, mods);
                None
            }
            _ => None,
        };
        if let Some(button) = pressed {
            self.verify_button(button);
        }
    }

    /// Esc on the popup, from wherever it comes.
    pub(super) fn verify_escape(&mut self) {
        if let Some(Modal::Verify(popup)) = &self.modal {
            let button = popup.escape(&self.verify);
            self.press(button);
        }
    }

    /// Called a few times a second: opens a request that waited for the user to stop
    /// typing, and redraws once when the signing keys have not come in time.
    pub(super) fn verify_tick(&mut self) {
        self.keys_tick(Instant::now());
        if !self.verify.deferred {
            return;
        }
        if self.verify.active().is_none() {
            self.verify.deferred = false;
        } else if self.verify.ran_out(Instant::now()) {
            // Nobody can answer it any more. (The worker says so with the next sync, and a toast
            // then. Without a connection that takes a while.)
            self.verify.deferred = false;
            self.verify.flow = None;
            self.dirty = true;
        } else if self.may_show_request() {
            self.verify.deferred = false;
            self.open_modal(Modal::Verify(VerifyPopup::flow()));
            self.dirty = true;
        }
    }

    /// When the grace time after this device's verification is over and the signing
    /// keys are still missing, the status line and the Done screen say so, and the request of
    /// a person can only be closed: they are redrawn now, with nothing else happening. Once per
    /// verification.
    fn keys_tick(&mut self, now: Instant) {
        let refused = self.verify.request_refused(now) == Some(PeopleRefusal::KeysMissing);
        if self.verify.keys_warned
            || self.verify.done_at.is_none()
            || !(refused || self.verify.keys_missing(now))
        {
            return;
        }
        self.verify.keys_warned = true;
        self.dirty = true;
        if let Some(Modal::Verify(popup)) = &mut self.modal
            && popup.kind == PopupKind::Flow
        {
            // The Done screen gets buttons, the request loses them: a moment before they count.
            popup.rearm();
        }
    }

    pub(super) fn on_security(&mut self, security: Security) {
        if !self.session_live() {
            return;
        }
        let was = self.verify.security;
        let now = Instant::now();
        let refused = self.verify.request_refused(now).is_some();
        self.verify.security = Some(security);
        let buttons_change = self.verify.request_refused(now).is_some() != refused;
        if was.is_none_or(|was| (was.device, was.recovery) != (security.device, security.recovery))
        {
            self.say_what_helps(&security);
        }
        // The comparison did confirm the account's identity, and only the store was slow; or the
        // other device's signature came after all.
        let confirmed = security.device == DeviceTrust::Verified
            && self.verify.flow.as_ref().is_some_and(|flow| {
                flow.this_device
                    && matches!(flow.stage, VerifyStage::Unconfirmed | VerifyStage::Unsigned)
            });
        if confirmed && let Some(flow) = &mut self.verify.flow {
            flow.stage = VerifyStage::Done;
            self.verify.done_at = Some(now);
            self.verify.keys_warned = false;
        }
        if (buttons_change || confirmed)
            && let Some(Modal::Verify(popup)) = &mut self.modal
            && popup.kind == PopupKind::Flow
        {
            popup.rearm();
        }
        // Say so when this device becomes verified after it was not (not at startup).
        if was.is_some_and(|was| was.device == DeviceTrust::Unverified)
            && security.device == DeviceTrust::Verified
            && security.standing() != Standing::OwnKeysGone
            && !self.flow_popup_open()
        {
            self.show_toast("This device is now verified");
        }
        // Once, as it is found: the next start finds the keys there, or says again that they are
        // not.
        if was.map(|was| was.own_keys).unwrap_or_default() != security.own_keys {
            match security.own_keys {
                OwnKeys::There | OwnKeys::Gone => {}
                OwnKeys::SentAgain => self.tell_until_read(KEYS_SENT_AGAIN),
                // (The status says the same, if it is what is open.)
                OwnKeys::Lost if self.status_open() => {}
                OwnKeys::Lost => self.tell_until_read(KEYS_LOST),
            }
        }
        // Verifying brought the keys, or another app set encryption up: nothing is left to type.
        // The window stays until the user closes it, and says so in place of its field; what was
        // typed is wiped with the field. Closed here, it would leave what is still being typed to
        // whatever is behind it.
        if security.recovery == RecoveryStatus::Ready
            && matches!(&self.modal, Some(Modal::Recovery(form)) if !form.busy)
        {
            self.open_modal(Modal::Verify(VerifyPopup::keys_here()));
        }
        if security.identity == Identity::Present
            && !self.verify.setting_up
            && matches!(&self.modal, Some(Modal::Verify(popup)) if popup.kind == PopupKind::SetUp)
        {
            self.open_modal(Modal::Verify(VerifyPopup::set_up_elsewhere()));
        }
        // The keys came, or the new identity is verified: what is left to show is the status.
        if let Some(Modal::Verify(popup)) = &mut self.modal
            && (popup.kind == PopupKind::KeysMissing && !keys_missing(&security)
                || popup.kind == PopupKind::Replaced && !security.replaced)
        {
            popup.kind = PopupKind::Status;
            popup.rearm();
        }
    }

    fn status_open(&self) -> bool {
        matches!(&self.modal, Some(Modal::Verify(popup)) if popup.kind == PopupKind::Status)
    }

    /// The messages shown that could not be decrypted say what helps this device now.
    fn say_what_helps(&mut self, security: &Security) {
        if let Some(view) = &mut self.threads.open {
            view.say_what_helps(security);
        }
        for message in self.messages_mut().into_iter().flatten() {
            message.say_what_helps(security);
        }
    }

    pub(super) fn on_verification(&mut self, update: VerifyUpdate) {
        if !self.session_live()
            || self.verify.dismissed == Some(update.flow)
            || update.flow < self.verify.newest
        {
            return;
        }
        self.verify.newest = update.flow;
        let same_flow = self.verify.flow.as_ref().map(|f| f.flow) == Some(update.flow);
        // (The keys that this device waits for come during one with another person or another
        // device, too.)
        if !same_flow && update.own && update.this_device {
            self.verify.done_at = None;
            self.verify.keys_warned = false;
        }
        if update.stage == VerifyStage::Done && update.own && update.this_device {
            // Its other device sends the signing keys now; give them a moment.
            self.verify.done_at = Some(Instant::now());
            self.verify.keys_warned = false;
        }
        let stage_changed = !same_flow
            || self.verify.flow.as_ref().is_some_and(|f| {
                std::mem::discriminant(&f.stage) != std::mem::discriminant(&update.stage)
            });
        let final_stage = update.stage.is_final();
        let summary = if self.verify.unsigned == Some(update.flow) {
            None
        } else {
            end_note(&update)
        };
        if update.stage == VerifyStage::Unsigned {
            self.verify.unsigned = Some(update.flow);
        }
        let incoming = update.stage == VerifyStage::Requested;
        if !same_flow {
            self.verify.came_at = Some(Instant::now());
        }
        self.verify.flow = Some(update);

        if let Some(Modal::Verify(popup)) = &mut self.modal
            && popup.kind == PopupKind::Flow
        {
            if stage_changed {
                // New buttons: no focus carried over, and a moment before they count.
                popup.rearm();
                popup.compare_shown = false;
            }
            return;
        }
        if final_stage {
            // Nobody is looking at it: a toast is enough.
            self.verify.flow = None;
            self.verify.deferred = false;
            if let Some(summary) = summary {
                self.show_toast(summary);
            }
        } else if !same_flow {
            if incoming && !self.may_show_request() {
                // Not in the middle of someone's sentence: the status line shows it, and the
                // popup opens once nothing is typed any more.
                self.verify.deferred = true;
            } else if self.makes_way_for_verification() {
                self.open_modal(Modal::Verify(VerifyPopup::flow()));
            }
        }
    }

    pub(super) fn on_cross_signing_set_up(&mut self, outcome: SetUpOutcome) {
        if !self.session_live() {
            return;
        }
        self.verify.setting_up = false;
        match outcome {
            SetUpOutcome::Done => {
                self.close_verify_popup();
                self.show_toast("Encryption is set up for your account");
            }
            SetUpOutcome::NeedsPassword { rejected } => {
                match &mut self.modal {
                    Some(Modal::Verify(popup)) if popup.kind == PopupKind::SetUp => {
                        popup.approval = None;
                        popup.password = Some(LineEdit::secret());
                        popup.field_focused = true;
                        popup.password_error = None;
                        popup.rearm();
                        if rejected {
                            popup.say_why_not("That password was not accepted.");
                        }
                    }
                    // The popup was closed meanwhile.
                    _ => self.show_toast("Setting up encryption needs your password"),
                }
            }
            SetUpOutcome::Web { url } => match &mut self.modal {
                Some(Modal::Verify(popup)) if popup.kind == PopupKind::SetUp => {
                    popup.password = None;
                    popup.password_error = None;
                    popup.approval = Some(url.map_or(Approval::Nowhere, Approval::Page));
                    popup.rearm();
                }
                _ if url.is_some() => self.show_toast(
                    "Setting up encryption needs your approval on your account's web page: \
                     start it again from Settings → Encryption",
                ),
                _ => self.show_toast(
                    "matrix-rat cannot set up encryption on your server: set it up in another \
                     app such as Element",
                ),
            },
            SetUpOutcome::Failed(error) => {
                self.close_verify_popup();
                self.show_toast(error);
            }
        }
    }
}

#[cfg(test)]
mod tests;
