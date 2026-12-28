//! The app's side of device verification: actions, popup keys and worker events.

use super::App;
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::{EditKeys, LineEdit};
use crate::matrix::{
    Answer, DeviceTrust, Identity, MatrixCmd, OwnKeys, RecoveryStatus, Security, SetUpOutcome,
    VerifyCmd, VerifyStage, VerifyUpdate,
};
use crate::modal::{Modal, RecoveryForm};
use crate::time::Instant;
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
            return self.show_toast("Not connected; try again once reconnected");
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
        let offline_reason = self.offline_or_demo_reason();
        let flow = self.verify.active().map(|f| f.flow);
        let answer =
            |answer| flow.map(|flow| MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
        let send = match button {
            Button::Accept | Button::Start | Button::Match | Button::Mismatch | Button::Retry
                if !connected =>
            {
                self.show_toast(offline_reason);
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
                    self.show_toast(offline_reason);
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
                popup.password_error = Some(reason);
            } else {
                self.show_toast(reason);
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
                if let Some(password) = &mut popup.password {
                    password.handle_key(code, mods, EditKeys::FULL);
                }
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
                        popup.password_error =
                            rejected.then_some("That password was not accepted.");
                        popup.rearm();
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
mod tests {
    use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
    use crate::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::action::Action;
    use crate::matrix::{MatrixEvent, MatrixHandle, Recovered, SasEmoji};
    use crate::ui;
    use crate::verify::{GUARD, KEYS_GRACE, KEYS_HERE, REQUEST_LASTS, TYPING_PAUSE};

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    type Commands = tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>;

    fn connected() -> (App, Terminal<TestBackend>, Commands) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.user_id = Some("@me:example.org".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        (app, terminal, commands)
    }

    fn redraw(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    /// Lets the guard time of the popup's buttons pass.
    fn wait_guard(app: &mut App) {
        if let Some(Modal::Verify(popup)) = &mut app.modal {
            popup.armed_at = Instant::now().checked_sub(GUARD).unwrap();
        }
    }

    /// The user last typed long enough ago.
    fn stop_typing(app: &mut App) {
        app.verify.last_key = Instant::now().checked_sub(TYPING_PAUSE);
    }

    /// Both: nothing was pressed for a while.
    fn pause(app: &mut App) {
        wait_guard(app);
        app.after_a_pause();
    }

    fn drain(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            seen.push(command.describe());
        }
        seen
    }

    fn find(screen: &str, needle: &str) -> (u16, u16) {
        for (row, line) in screen.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                let col = crate::text::width(&line[..byte]) - 1;
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{screen}");
    }

    fn update(flow: u64, stage: VerifyStage) -> MatrixEvent {
        MatrixEvent::Verification(VerifyUpdate {
            flow,
            peer: "Phone (ABCDEFGH)".into(),
            own: true,
            one_device: false,
            this_device: true,
            peer_verified: true,
            stage,
        })
    }

    fn asked_by_a_person() -> MatrixEvent {
        MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "@bob:example.org".into(),
            own: false,
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage: VerifyStage::Requested,
        })
    }

    fn compare() -> VerifyStage {
        let names = ["Dog", "Cat", "Lion", "Horse", "Unicorn", "Pig", "Elephant"];
        let symbols = ["🐶", "🐱", "🦁", "🐎", "🦄", "🐷", "🐘"];
        VerifyStage::Compare {
            emoji: symbols
                .iter()
                .zip(names)
                .map(|(symbol, name)| SasEmoji {
                    symbol: (*symbol).into(),
                    name: name.into(),
                })
                .collect(),
            decimals: (1234, 5678, 9012),
        }
    }

    fn unverified() -> Security {
        Security {
            device: DeviceTrust::Unverified,
            identity: Identity::Present,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        }
    }

    /// Verified, but the signing keys did not come.
    fn without_keys() -> Security {
        Security {
            device: DeviceTrust::Verified,
            signing_keys: false,
            master_key: false,
            ..unverified()
        }
    }

    fn popup_kind(app: &App) -> Option<PopupKind> {
        match &app.modal {
            Some(Modal::Verify(popup)) => Some(popup.kind),
            _ => None,
        }
    }

    fn set_up_popup(app: &App) -> &VerifyPopup {
        match &app.modal {
            Some(Modal::Verify(popup)) if popup.kind == PopupKind::SetUp => popup,
            other => panic!("not the set-up popup: {other:?}"),
        }
    }

    #[test]
    fn incoming_request_full_flow_by_keyboard() {
        let (mut app, mut terminal, mut commands) = connected();
        stop_typing(&mut app);
        app.on_matrix(update(1, VerifyStage::Requested));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Phone (ABCDEFGH)");
        find(&screen, "Accept");
        // Right after it appeared, Enter counts for nothing; later it presses the
        // focused button, which is Decline unless the user picks Accept.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Accept))"]);
        app.on_matrix(update(1, VerifyStage::Starting));
        app.on_matrix(update(1, compare()));
        let screen = redraw(&mut app, &mut terminal);
        for name in [
            "Dog",
            "Unicorn",
            "Elephant",
            "They match",
            "They don't match",
        ] {
            find(&screen, name);
        }
        // The emoji columns line up: every name starts in the same column as its emoji.
        let (dog, dog_row) = find(&screen, "Dog");
        let (unicorn, _) = find(&screen, "Unicorn");
        let (dog_emoji, emoji_row) = find(&screen, "🐶");
        assert_eq!(emoji_row + 1, dog_row);
        assert!(dog.abs_diff(dog_emoji) <= 2);
        assert!(unicorn > dog);
        // The answers have just appeared: a quick Enter does nothing.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        wait_guard(&mut app);
        // The focus starts on "They don't match"; Space never answers.
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::Char(' ')));
        assert!(drain(&mut commands).is_empty());
        // Nor does an Enter right after it.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Match))"]);
        app.on_matrix(update(1, VerifyStage::Confirmed));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Waiting for");
        app.on_matrix(update(1, VerifyStage::Saving));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "confirm this one…");
        find(&screen, "Keep the app open there");
        app.on_matrix(update(1, VerifyStage::Done));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "verified");
        // Enter closes a finished verification at once, without sending anything.
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(app.verify.flow.is_none());
        assert!(drain(&mut commands).is_empty());
    }

    /// The popup may be closed while the signature is on its way: that takes nothing
    /// back, and the end is told all the same.
    #[test]
    fn closing_while_it_is_stored_cancels_nothing() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(update(1, VerifyStage::Requested));
        app.on_matrix(update(1, VerifyStage::Saving));
        redraw(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(drain(&mut commands).is_empty());
        app.on_matrix(update(1, VerifyStage::Done));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Verified: this device is now trusted");
    }

    /// The emoji matched, and the other device has not signed this one: it is not verified, and
    /// so say the popup, the status line and the note, until it has.
    #[test]
    fn a_device_the_other_one_has_not_signed_is_not_shown_as_verified() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Saving));
        let good = ["✓", "now verified", "unlocks shortly", "now trusted"];
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Waiting for your device");
        for good in good {
            assert!(!screen.contains(good), "{good}: {screen}");
        }
        app.on_matrix(update(1, VerifyStage::Unsigned));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Not verified yet");
        for good in good {
            assert!(!screen.contains(good), "{good}: {screen}");
        }
        assert!(app.verify.active().is_none() && app.verify.done_at.is_none());
        // The way out is there, and leads to a new request.
        wait_guard(&mut app);
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);

        // The signature comes late: the same window says so.
        app.on_matrix(update(2, compare()));
        app.on_matrix(update(2, VerifyStage::Unsigned));
        app.on_matrix(update(2, VerifyStage::Done));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "✓ This device is now verified");
        assert!(app.verify.done_at.is_some());
    }

    /// The signature comes after all, or the recovery key helped: an open window says so, and
    /// without one there is one note, whether the worker or the status is first. Much later
    /// there is only the status.
    #[test]
    fn a_device_that_is_verified_late_is_said_to_be_once() {
        let done = || update(1, VerifyStage::Done);
        let status = || MatrixEvent::Security(without_keys());
        let orders: [&[fn() -> MatrixEvent]; 3] = [&[done, status], &[status, done], &[status]];
        for open in [true, false] {
            for (n, order) in orders.iter().enumerate() {
                let (mut app, mut terminal, _commands) = connected();
                app.on_matrix(MatrixEvent::Security(unverified()));
                app.on_matrix(update(1, compare()));
                app.on_matrix(update(1, VerifyStage::Unsigned));
                if !open {
                    pause(&mut app);
                    app.verify_button(Button::Close);
                    assert!(app.modal.is_none());
                }
                let mut notes = Vec::new();
                for event in *order {
                    app.toast = None;
                    app.on_matrix(event());
                    notes.extend(app.toast.take().map(|(text, _)| text));
                }
                if open {
                    assert!(notes.is_empty(), "{n}: {notes:?}");
                    let screen = redraw(&mut app, &mut terminal);
                    find(&screen, "✓ This device is now verified");
                    assert!(app.verify.done_at.is_some());
                } else {
                    assert_eq!(notes, ["This device is now verified"], "{n}");
                }
            }
        }
    }

    /// Where the window was never there, the note about its end is the first word of it. That
    /// the identity was replaced since is for the status to say, too.
    #[test]
    fn a_device_that_is_not_signed_is_said_to_be_once() {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        let mut note = |stage| {
            app.toast = None;
            app.on_matrix(update(1, stage));
            app.toast.take().map(|(text, _)| text)
        };
        assert_eq!(
            note(VerifyStage::Unsigned).as_deref(),
            Some("Not verified yet: “Phone (ABCDEFGH)” has not confirmed this device")
        );
        assert_eq!(note(VerifyStage::Unconfirmed), None);
        // In its window it shows.
        app.on_matrix(update(2, compare()));
        app.on_matrix(update(2, VerifyStage::Unsigned));
        app.on_matrix(update(2, VerifyStage::Unconfirmed));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "that did not confirm your account's");
        assert!(!screen.contains("Not verified yet"), "{screen}");
    }

    /// The comparison went well, but the other device is not verified itself (or the
    /// identity is new): this device is where it was, and so say the popup, the status line
    /// and the note.
    #[test]
    fn a_comparison_that_confirmed_nothing_is_not_shown_as_a_success() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Unconfirmed));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "that did not confirm your account's");
        for good in ["✓", "now verified", "unlocks shortly"] {
            assert!(!screen.contains(good), "{good}: {screen}");
        }
        // It is over: no keys are awaited, and there are the ways to verify it after all.
        assert!(app.verify.active().is_none() && app.verify.done_at.is_none());
        wait_guard(&mut app);
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "unverified device");

        // With the popup closed, a note says the same.
        let note = |app: &App| app.toast.as_ref().map(|(text, _)| text.clone());
        app.on_matrix(update(2, VerifyStage::Unconfirmed));
        assert_eq!(
            note(&app).as_deref(),
            Some("The comparison did not confirm your account's identity")
        );
        // The other device is what it was about.
        let MatrixEvent::Verification(mut other) = update(3, VerifyStage::Unconfirmed) else {
            unreachable!();
        };
        other.this_device = false;
        app.on_matrix(MatrixEvent::Verification(other));
        assert_eq!(
            note(&app).as_deref(),
            Some("Your device “Phone (ABCDEFGH)” is not verified: verify it again")
        );
    }

    /// The status line says that the identity was replaced; asked about it, the app explains
    /// before anything is verified, and the ways to do that are there.
    #[test]
    fn a_replaced_identity_is_explained_before_anything_is_verified() {
        let (mut app, mut terminal, mut commands) = connected();
        let security = |replaced, device| Security {
            replaced,
            device,
            ..unverified()
        };
        app.on_matrix(MatrixEvent::Security(security(
            true,
            DeviceTrust::Unverified,
        )));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "⚠ identity replaced");
        app.perform(Action::StartVerification);
        assert!(drain(&mut commands).is_empty());
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "If you neither reset it nor");
        find(&screen, "If it was you");
        wait_guard(&mut app);
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::BackTab));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        // Another device asks meanwhile: the same goes for that.
        app.on_matrix(update(1, VerifyStage::Requested));
        app.perform(Action::Verify(Button::Show));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Accept only if that was you");
        // Verified elsewhere while the explanation is open: it makes way for the status.
        app.on_matrix(update(
            1,
            VerifyStage::Cancelled {
                reason: "over".into(),
            },
        ));
        app.modal = None;
        app.perform(Action::StartVerification);
        assert!(matches!(
            &app.modal,
            Some(Modal::Verify(popup)) if popup.kind == PopupKind::Replaced
        ));
        app.on_matrix(MatrixEvent::Security(security(
            false,
            DeviceTrust::Verified,
        )));
        assert!(matches!(
            &app.modal,
            Some(Modal::Verify(popup)) if popup.kind == PopupKind::Status
        ));
    }

    /// Nor is the recovery key asked for by itself then: the one the user has may belong to the
    /// identity before. Not after this device is verified again either, for the word from before.
    #[test]
    fn a_replaced_identity_does_not_ask_for_the_recovery_key_by_itself() {
        let needs_key = || MatrixEvent::Recovery(RecoveryStatus::NeedsKey);
        let security = |replaced| {
            MatrixEvent::Security(Security {
                replaced,
                recovery: RecoveryStatus::NeedsKey,
                ..unverified()
            })
        };
        for told_first in [true, false] {
            let (mut app, _terminal, _commands) = connected();
            // A half written message: the question would wait for the pause.
            app.on_event(key(KeyCode::Char('h')));
            let mut news = [security(true), needs_key()];
            if !told_first {
                news.reverse();
            }
            for event in news {
                app.on_matrix(event);
            }
            stop_typing(&mut app);
            app.on_tick();
            assert!(app.modal.is_none(), "{told_first}: {:?}", app.modal);
            app.on_matrix(security(false));
            app.on_tick();
            assert!(app.modal.is_none(), "{told_first}: {:?}", app.modal);
        }
        // A device that lacks the key for another reason is asked as ever.
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(security(false));
        app.on_matrix(needs_key());
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    }

    /// Opened by hand there, it does not take this device for a new one, and says which of two
    /// keys it is about.
    #[test]
    fn after_a_replaced_identity_the_newer_recovery_key_is_asked_for() {
        for replaced in [true, false] {
            for width in [36, 41, 100] {
                let (mut app, _terminal, _commands) = connected();
                app.on_matrix(MatrixEvent::Security(Security {
                    replaced,
                    ..unverified()
                }));
                app.open_modal(Modal::Recovery(RecoveryForm::default()));
                let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                let said = words(&redraw(&mut app, &mut terminal));
                assert_eq!(
                    !said.contains("This is a new device"),
                    replaced,
                    "{width}: {said}"
                );
                let newer = said.contains("the one from before does not fit any more");
                assert_eq!(newer, replaced, "{width}: {said}");
            }
        }
    }

    /// Where the window is too low for all of it, what matters most is still there.
    #[test]
    fn a_low_window_keeps_the_warning_about_a_replaced_identity() {
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            replaced: true,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        for (width, height, words) in [
            (80, 14, ["someone else may have", "change your password"]),
            (41, 20, ["else may have access", "your password"]),
        ] {
            let mut low = Terminal::new(TestBackend::new(width, height)).unwrap();
            let screen = redraw(&mut app, &mut low);
            for word in words {
                find(&screen, word);
            }
        }
    }

    /// While it is not known how this device stands, no other device is asked to verify it: the
    /// status says so, and shows the answer when it comes.
    #[test]
    fn nothing_is_asked_of_other_devices_while_the_status_is_not_known() {
        for (identity, device) in [
            (Identity::Unknown, DeviceTrust::Unknown),
            (Identity::Unknown, DeviceTrust::Unverified),
            (Identity::Present, DeviceTrust::Unknown),
        ] {
            let (mut app, mut terminal, mut commands) = connected();
            app.on_matrix(MatrixEvent::Security(Security {
                identity,
                device,
                other_devices: true,
                ..Security::default()
            }));
            drain(&mut commands);
            app.perform(Action::StartVerification);
            assert_eq!(drain(&mut commands), Vec::<String>::new());
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, "checking…");
            assert!(words(&screen).contains(
                "Your server has not said yet how your encryption stands. \
                 matrix-rat asks again by itself."
            ));
            app.on_matrix(MatrixEvent::Security(unverified()));
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, "not verified");
            assert!(!screen.contains("has not said yet"), "{screen}");
        }
    }

    /// The words of the open popup, without its frame: one space between two of them.
    fn words(screen: &str) -> String {
        let bar = |c: char| "│╭╮╰╯─\"".contains(c);
        let parts = screen.lines().map(|line| {
            let line = line.trim_matches(bar);
            // What is behind it shows left and right of it, where there is room.
            line.split('│')
                .max_by_key(|part| part.trim().chars().count())
                .unwrap_or_default()
        });
        let parts: Vec<&str> = parts.flat_map(str::split_whitespace).collect();
        parts.join(" ")
    }

    /// The warning, whole, in every small window, and the rest within reach: the words scroll,
    /// and the footer says so. Where there is room for all of it, nothing does.
    #[test]
    fn a_small_window_shows_the_whole_warning_and_scrolls_to_the_rest() {
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            replaced: true,
            ..unverified()
        }));
        for (width, height, scrolls) in [
            (80, 24, false),
            (80, 12, false),
            (80, 10, true),
            (41, 14, true),
            (36, 24, false),
        ] {
            app.modal = None;
            app.perform(Action::StartVerification);
            let mut small = Terminal::new(TestBackend::new(width, height)).unwrap();
            let screen = redraw(&mut app, &mut small);
            let [_, warning, after] =
                crate::verify::replaced(&[Button::VerifyAgain, Button::RecoveryKey, Button::Close]);
            assert!(
                words(&screen).contains(warning),
                "{width}x{height}: {screen}"
            );
            find(&screen, " Close ");
            find(&screen, "Esc close");
            assert_eq!(screen.contains("↑↓ scroll"), scrolls, "{screen}");
            let end = "the people you had verified.";
            assert!(after.ends_with(end));
            assert_eq!(!words(&screen).contains(end), scrolls, "{screen}");
            if !scrolls {
                continue;
            }
            for _ in 0..30 {
                app.on_event(key(KeyCode::Down));
            }
            let screen = redraw(&mut app, &mut small);
            assert!(words(&screen).contains(end), "{width}x{height}: {screen}");
            find(&screen, " Close ");
            // No further than its end: one step back is seen at once.
            app.on_event(key(KeyCode::Up));
            assert_ne!(redraw(&mut app, &mut small), screen);
            let (column, row) = find(&screen, " Close ");
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
            assert_eq!(redraw(&mut app, &mut small), screen, "with the wheel");
        }
    }

    /// While the password is typed, the arrows go on to the buttons as always: the page keys
    /// scroll, and that is what the footer says.
    #[test]
    fn beside_the_password_the_page_keys_scroll() {
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
        let mut small = Terminal::new(TestBackend::new(41, 14)).unwrap();
        let first = redraw(&mut app, &mut small);
        find(&first, "PgUp/PgDn scroll");
        find(&first, " Password ");
        app.on_event(key(KeyCode::PageDown));
        app.on_event(key(KeyCode::Char('x')));
        let screen = redraw(&mut app, &mut small);
        assert!(set_up_popup(&app).scroll > 0, "{screen}");
        assert_eq!(set_up_popup(&app).password.as_deref(), Some("x"));
        app.on_event(key(KeyCode::Down));
        assert!(!set_up_popup(&app).field_focused);
        find(&redraw(&mut app, &mut small), "↑↓ scroll");
    }

    /// The keys had their time while a person's request was open, and did not come: the popup
    /// changes at that moment, on the screen too, and a key meant for "Accept" accepts nothing.
    #[test]
    fn a_request_that_is_refused_once_the_keys_are_overdue_says_so_at_once() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(update(1, VerifyStage::Done));
        app.on_matrix(MatrixEvent::Security(without_keys()));
        let MatrixEvent::Verification(mut asked) = asked_by_a_person() else {
            unreachable!();
        };
        asked.flow = 2;
        app.on_matrix(MatrixEvent::Verification(asked));
        app.perform(Action::Verify(Button::Show));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, " Accept ");
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Left));
        app.on_tick();
        app.dirty = false;
        app.on_tick();
        assert!(!app.dirty, "nothing is new yet");

        app.verify.done_at = Instant::now().checked_sub(KEYS_GRACE);
        app.on_tick();
        assert!(app.dirty, "the popup is drawn again");
        assert!(matches!(&app.modal, Some(Modal::Verify(popup)) if !popup.armed()));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "lacks your signing keys");
        // That is once.
        app.dirty = false;
        app.on_tick();
        assert!(!app.dirty);
        drain(&mut commands);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(drain(&mut commands), ["Verification(Answer(2, Leave))"]);
    }

    /// This device stops being verified while the emoji of a person are compared: that they
    /// match would verify nobody any more, and is not sent.
    #[test]
    fn a_match_counts_only_while_this_device_can_verify_people() {
        let (mut app, _terminal, mut commands) = connected();
        let ready = Security {
            signing_keys: true,
            ..without_keys()
        };
        app.on_matrix(MatrixEvent::Security(ready));
        let MatrixEvent::Verification(mut comparing) = asked_by_a_person() else {
            unreachable!();
        };
        comparing.stage = compare();
        app.on_matrix(MatrixEvent::Verification(comparing));
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.verify_button_for_test(Button::Match);
        assert!(drain(&mut commands).is_empty());
        let said = app.toast.as_ref().map(|(text, _)| text.as_str());
        assert_eq!(said, Some(crate::matrix::THIS_DEVICE_FIRST));
        app.on_matrix(MatrixEvent::Security(ready));
        app.verify_button_for_test(Button::Match);
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Match))"]);
    }

    /// This device was verified a moment ago and now verifies another one of the user's: its
    /// own keys still have their time to come.
    #[test]
    fn verifying_another_device_does_not_end_the_wait_for_the_keys() {
        let (mut app, _terminal, _commands) = connected();
        app.on_matrix(update(1, VerifyStage::Done));
        app.on_matrix(MatrixEvent::Security(without_keys()));
        let MatrixEvent::Verification(mut other) = update(2, VerifyStage::Requested) else {
            unreachable!();
        };
        other.this_device = false;
        app.on_matrix(MatrixEvent::Verification(other.clone()));
        other.stage = VerifyStage::Cancelled {
            reason: "over".into(),
        };
        app.on_matrix(MatrixEvent::Verification(other));
        assert!(!app.verify.keys_missing(Instant::now()));
        // One of this device itself does: it begins anew.
        app.on_matrix(update(3, VerifyStage::Requested));
        assert!(app.verify.done_at.is_none());
    }

    /// Someone asked before it was known that this device is not verified: their request is
    /// not accepted then, and the user is told what to do first.
    #[test]
    fn a_request_of_a_person_waits_until_this_device_is_verified() {
        let (mut app, mut terminal, mut commands) = connected();
        let MatrixEvent::Verification(mut asked) = update(1, VerifyStage::Requested) else {
            unreachable!();
        };
        asked.own = false;
        asked.this_device = false;
        app.on_matrix(MatrixEvent::Verification(asked.clone()));
        app.perform(Action::Verify(Button::Show));
        redraw(&mut app, &mut terminal);
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.verify_button_for_test(Button::Accept);
        assert!(drain(&mut commands).is_empty());
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some(crate::matrix::THIS_DEVICE_FIRST)
        );
        // A device of one's own is what verifies this one: that goes through.
        asked.flow = 2;
        asked.own = true;
        asked.this_device = true;
        app.on_matrix(MatrixEvent::Verification(asked));
        app.verify_button_for_test(Button::Accept);
        assert_eq!(drain(&mut commands).len(), 1);
    }

    /// The same where this device is verified, but has no keys to verify somebody with. A
    /// comparison would end with that.
    #[test]
    fn a_request_of_a_person_waits_until_this_device_has_the_signing_keys() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(without_keys()));
        app.on_matrix(asked_by_a_person());
        app.perform(Action::Verify(Button::Show));
        app.verify_button_for_test(Button::Accept);
        assert!(drain(&mut commands).is_empty());
        let said = app.toast.as_ref().map(|(text, _)| text.as_str());
        assert!(
            said.is_some_and(|said| said.contains("lacks your signing keys")),
            "{said:?}"
        );
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            ..without_keys()
        }));
        app.verify_button_for_test(Button::Accept);
        assert_eq!(drain(&mut commands).len(), 1);
    }

    /// Their request is only put away then, with the button and with Esc: to decline it would
    /// end it for the user's other devices, too. Nor is it in the way of verifying this one.
    #[test]
    fn a_request_that_cannot_be_answered_here_is_not_declined() {
        for by_key in [KeyCode::Esc, KeyCode::Enter] {
            let (mut app, mut terminal, mut commands) = connected();
            app.on_matrix(asked_by_a_person());
            app.on_matrix(MatrixEvent::Security(unverified()));
            app.perform(Action::Verify(Button::Show));
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, " Close ");
            find(&screen, "cannot verify other people");
            for no in [" Accept ", "Decline", "decline"] {
                assert!(!screen.contains(no), "{no}: {screen}");
            }
            app.on_event(key(by_key));
            assert!(app.modal.is_none() && app.verify.active().is_none());
            assert_eq!(drain(&mut commands), ["Verification(Answer(1, Leave))"]);
            app.perform(Action::StartVerification);
            assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        }
    }

    /// This device is verified while their request is open: the answers appear, and a key that
    /// was meant for Close counts for nothing in that moment.
    #[test]
    fn a_request_can_be_answered_once_this_device_is_verified() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(asked_by_a_person());
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.perform(Action::Verify(Button::Show));
        wait_guard(&mut app);
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            ..without_keys()
        }));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, " Accept ");
        find(&screen, " Decline ");
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty() && app.modal.is_some());
    }

    /// The store was slow: the end said that nothing was confirmed, and now it is after all.
    /// The popup does not contradict the status.
    #[test]
    fn an_end_that_the_store_confirms_later_is_put_right() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Unconfirmed));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "did not confirm");
        // Any other news of this device changes nothing.
        app.on_matrix(MatrixEvent::Security(Security {
            devices: 3,
            ..unverified()
        }));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "did not confirm");
        app.on_matrix(MatrixEvent::Security(without_keys()));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "✓ This device is now verified.");
        assert!(!screen.contains("did not confirm"), "{screen}");
        // As after any verification, the keys have a moment to come.
        assert!(!screen.contains("signing keys did not come"), "{screen}");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none() && drain(&mut commands).is_empty());

        // Another device was to be verified: that is not what the status is about.
        let MatrixEvent::Verification(mut other) = update(2, VerifyStage::Unconfirmed) else {
            unreachable!();
        };
        other.this_device = false;
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.modal = Some(Modal::Verify(VerifyPopup::flow()));
        app.on_matrix(MatrixEvent::Verification(other));
        app.on_matrix(MatrixEvent::Security(without_keys()));
        let stage = app.verify.flow.as_ref().map(|flow| &flow.stage);
        assert_eq!(stage, Some(&VerifyStage::Unconfirmed));
    }

    #[test]
    fn a_request_does_not_interrupt_typing() {
        let (mut app, mut terminal, mut commands) = connected();
        // The user is typing when the request arrives: no popup takes the keys.
        for c in "hello".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_matrix(update(1, VerifyStage::Requested));
        assert!(app.modal.is_none());
        app.on_event(key(KeyCode::Char(' ')));
        app.on_event(key(KeyCode::Enter));
        assert!(
            drain(&mut commands)
                .iter()
                .all(|c| !c.contains("Verification"))
        );
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "verification request");
        // Still typing: it keeps waiting.
        app.on_tick();
        assert!(app.modal.is_none());
        // A pause: now it opens, and even so the next keys need the guard time to pass.
        stop_typing(&mut app);
        app.on_tick();
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        // The ticks start the open room's watch for changed identities, and only that.
        assert!(
            drain(&mut commands)
                .iter()
                .all(|c| c.starts_with("Identity"))
        );
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn they_match_needs_every_emoji_on_screen() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(update(1, compare()));
        // Too short a window: the comparison cannot be shown in full.
        let mut short = Terminal::new(TestBackend::new(100, 14)).unwrap();
        let screen = redraw(&mut app, &mut short);
        find(&screen, "too small");
        assert!(!screen.contains("They match"), "{screen}");
        assert!(!screen.contains("Elephant"), "{screen}");
        wait_guard(&mut app);
        app.perform(Action::Verify(Button::Match));
        assert!(drain(&mut commands).is_empty());
        // Too narrow for the popup at all: the same.
        let mut narrow = Terminal::new(TestBackend::new(20, 40)).unwrap();
        let screen = redraw(&mut app, &mut narrow);
        assert!(!screen.contains("They match"), "{screen}");
        wait_guard(&mut app);
        app.perform(Action::Verify(Button::Match));
        assert!(drain(&mut commands).is_empty());
        // Big enough: the answers appear, after the guard time.
        let mut big = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let screen = redraw(&mut app, &mut big);
        find(&screen, "They match");
        app.perform(Action::Verify(Button::Match));
        assert!(drain(&mut commands).is_empty());
        wait_guard(&mut app);
        app.perform(Action::Verify(Button::Match));
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Match))"]);
        // Shrunk again: gone again.
        let screen = redraw(&mut app, &mut short);
        assert!(!screen.contains("They match"), "{screen}");
    }

    #[test]
    fn esc_leaves_a_request_to_other_devices_and_later_updates_are_ignored() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(update(4, VerifyStage::Requested));
        redraw(&mut app, &mut terminal);
        // Esc needs no guard: it answers nothing.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(drain(&mut commands), ["Verification(Answer(4, Leave))"]);
        assert!(app.modal.is_none());
        let toast = app.toast.take().map(|(text, _)| text);
        assert_eq!(toast.as_deref(), Some(LEFT_OPEN));
        app.on_matrix(update(
            4,
            VerifyStage::Cancelled {
                reason: "You cancelled the verification".into(),
            },
        ));
        assert!(app.modal.is_none());
        assert!(app.toast.is_none());
        // Esc during the comparison cancels it on the other side as well.
        app.on_matrix(update(5, compare()));
        app.after_a_pause();
        app.on_event(key(KeyCode::Esc));
        assert_eq!(drain(&mut commands), ["Verification(Answer(5, Cancel))"]);
    }

    /// The button is the user's word: the other side is told.
    #[test]
    fn decline_says_no_for_all_devices() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(update(4, VerifyStage::Requested));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Esc close");
        wait_guard(&mut app);
        let (col, row) = find(&screen, "Decline");
        app.on_event(click(col + 2, row));
        assert_eq!(drain(&mut commands), ["Verification(Answer(4, Cancel))"]);
        assert!(app.modal.is_none() && app.toast.is_none());
    }

    #[test]
    fn buttons_work_by_mouse_after_the_guard_time() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(update(2, compare()));
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "They don't match");
        // A click meant for what was there a moment ago does not count.
        app.on_event(click(col + 2, row));
        assert!(drain(&mut commands).is_empty());
        wait_guard(&mut app);
        app.on_event(click(col + 2, row));
        assert_eq!(drain(&mut commands), ["Verification(Answer(2, Mismatch))"]);
        app.on_matrix(update(
            2,
            VerifyStage::Cancelled {
                reason: "The emoji did not match".into(),
            },
        ));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "The emoji did not match");
        let (col, row) = find(&screen, "Close");
        app.on_event(click(col + 1, row));
        assert!(app.modal.is_none());
        // Clicks beside the popup do not dismiss a running verification.
        app.on_matrix(update(3, VerifyStage::Waiting));
        redraw(&mut app, &mut terminal);
        app.on_event(click(1, 1));
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
    }

    #[test]
    fn status_hint_starts_verification() {
        let (mut app, mut terminal, mut commands) = connected();
        let screen = redraw(&mut app, &mut terminal);
        assert!(!screen.contains("unverified"));
        app.on_matrix(MatrixEvent::Security(unverified()));
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "unverified device");
        app.on_event(click(col + 3, row));
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        app.on_matrix(update(1, VerifyStage::Waiting));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Waiting for");
        // The other side answers and verification succeeds: the hint goes away.
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Done));
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Verified,
            recovery: RecoveryStatus::Ready,
            ..unverified()
        }));
        app.on_event(key(KeyCode::Enter));
        let screen = redraw(&mut app, &mut terminal);
        assert!(!screen.contains("unverified"), "{screen}");
        assert!(app.modal.is_none());
    }

    #[test]
    fn start_verification_picks_what_fits() {
        let (mut app, mut terminal, mut commands) = connected();
        // Without another device to ask, the recovery key is the way.
        app.on_matrix(MatrixEvent::Security(Security {
            other_devices: false,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        assert!(drain(&mut commands).is_empty());
        app.modal = None;
        // Neither a device nor a recovery key: explain, do not ask nobody.
        app.on_matrix(MatrixEvent::Security(Security {
            other_devices: false,
            recovery: RecoveryStatus::NotSetUp,
            ..unverified()
        }));
        assert_eq!(
            app.setting_value(crate::modal::Setting::Encryption),
            "not verified, Enter for details"
        );
        app.perform(Action::StartVerification);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "No other device of yours can vouch");
        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        // Verified already: nothing to do but show the status.
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Verified,
            signing_keys: true,
            master_key: true,
            backup: crate::matrix::BackupStatus::Enabled,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "this device can verify others");
        find(&screen, "Key backup");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn set_up_asks_for_the_password_only_when_the_server_wants_it() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        assert_eq!(
            app.setting_value(crate::modal::Setting::Encryption),
            "not set up, Enter to set up"
        );
        app.perform(Action::StartVerification);
        assert_eq!(set_up_popup(&app).kind, PopupKind::SetUp);
        assert!(drain(&mut commands).is_empty());
        // Enter alone closes (the focus is on Close); Set up must be chosen.
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            drain(&mut commands),
            ["Verification(SetUp(password: false))"]
        );
        // Pressing again while it runs sends nothing more.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());

        // The server wants the password: a masked field appears, with the focus.
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
        for c in "hunter".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_event(InputEvent::Paste("2".into()));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "asks for your account password");
        find(&screen, "•••••••");
        assert!(!screen.contains("hunter"));
        assert!(!format!("{:?}", app.modal).contains("hunter"));
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            drain(&mut commands),
            ["Verification(SetUp(password: true))"]
        );
        // Gone from the popup once sent.
        assert_eq!(set_up_popup(&app).password.as_deref(), Some(""));

        // Wrong: say so, let the user try again; Ctrl-U clears what was typed.
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: true },
        ));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "not accepted");
        app.on_event(key(KeyCode::Char('x')));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(set_up_popup(&app).password.as_deref(), Some(""));
        // An empty password is not sent.
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Char('y')));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            drain(&mut commands),
            ["Verification(SetUp(password: true))"]
        );
        app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done));
        assert!(app.modal.is_none());
        assert!(!app.verify.setting_up);
    }

    /// The popup that offers to set encryption up, once the server answered with `url`.
    fn set_up_is_approved_at(app: &mut App, url: Option<&str>) {
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        wait_guard(app);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Enter));
        app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
            url: url.map(str::to_owned),
        }));
    }

    const APPROVAL: &str =
        "https://account.example.org/account/?action=org.matrix.cross_signing_reset";

    /// It is approved on the account's page: that is opened when asked for, and then set up is
    /// tried again. No password is asked for.
    #[test]
    fn set_up_that_is_approved_on_a_web_page_shows_it_and_goes_on_after_it() {
        let (mut app, mut terminal, mut commands) = connected();
        set_up_is_approved_at(&mut app, Some(APPROVAL));
        assert_eq!(
            drain(&mut commands),
            ["Verification(SetUp(password: false))"]
        );
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Approve your new encryption identity on");
        find(&screen, "https://account.example.org/account/");
        assert!(!screen.contains("assword"), "{screen}");
        assert!(!format!("{:?}", app.modal).contains("account.example"));
        // Nothing opens by itself, nor by an Enter: the focus is on Close.
        assert_eq!(set_up_popup(&app).focused(&app.verify), Some(Button::Close));
        wait_guard(&mut app);
        app.take_os_requests();
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            app.take_os_requests().as_slice(),
            [crate::app::OsRequest::Open(url)] if url == APPROVAL
        ));
        app.on_event(key(KeyCode::Tab));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            drain(&mut commands),
            ["Verification(SetUp(password: false))"]
        );
        find(&redraw(&mut app, &mut terminal), "Setting up…");
        app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done));
        assert!(app.modal.is_none());
        // The popup was closed before the answer came.
        app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
            url: Some(APPROVAL.into()),
        }));
        let toast = app.toast.as_ref().map(|(text, _)| text.clone());
        assert!(toast.is_some_and(|text| text.contains("account's web page")));
    }

    /// Neither a password nor a page: it says what can do it instead.
    #[test]
    fn set_up_that_matrix_rat_cannot_confirm_says_where_to_do_it() {
        let (mut app, mut terminal, mut commands) = connected();
        set_up_is_approved_at(&mut app, None);
        drain(&mut commands);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "in another app such as Element");
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(drain(&mut commands).is_empty());
    }

    /// Every word and button can be reached, however small the window.
    #[test]
    fn the_approval_of_a_set_up_fits_every_window() {
        let plain = |text: &str| -> String {
            // (An address breaks where the line is full.)
            text.chars().filter(char::is_ascii_alphanumeric).collect()
        };
        for (width, height) in [(80, 24), (41, 23), (41, 12), (36, 11)] {
            for (url, buttons, words) in [
                (
                    Some(APPROVAL),
                    &[" Open in browser ", " Try again ", " Close "][..],
                    ["Approve", "cross_signing_reset"],
                ),
                (None, &[" Close "][..], ["confirmation", "Element"]),
            ] {
                let (mut app, _, _commands) = connected();
                set_up_is_approved_at(&mut app, url);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut seen = String::new();
                for _ in 0..12 {
                    let screen = redraw(&mut app, &mut terminal);
                    for button in buttons {
                        assert!(screen.contains(button), "{width}x{height}: {screen}");
                    }
                    assert!(screen.contains("Esc"), "{width}x{height}: {screen}");
                    // What the popup shows, without the room beside it.
                    for line in screen.lines() {
                        let inside: Vec<&str> = line.split('│').collect();
                        seen.push_str(inside.get(inside.len() / 2).copied().unwrap_or(line));
                    }
                    app.on_event(key(KeyCode::PageDown));
                }
                for word in words {
                    assert!(
                        plain(&seen).contains(&plain(word)),
                        "{width}x{height}: {word} in {seen}"
                    );
                }
            }
        }
    }

    #[test]
    fn asking_again_keeps_the_same_verification() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.perform(Action::StartVerification);
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        app.on_matrix(update(1, VerifyStage::Waiting));
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "Ask again");
        wait_guard(&mut app);
        app.on_event(click(col + 2, row));
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Retry))"]);
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        app.on_matrix(update(1, compare()));
        // Anything from an older verification that arrives late changes nothing.
        app.on_matrix(update(2, VerifyStage::Waiting));
        app.on_matrix(update(1, VerifyStage::Done));
        let flow = app.verify.flow.as_ref().unwrap();
        assert_eq!(flow.flow, 2);
    }

    /// Another person is waited for by name, first for them to join the chat: there is
    /// nothing to ask again before that, and no device of one's own to look at.
    #[test]
    fn a_person_is_waited_for_by_name() {
        let (mut app, mut terminal, mut commands) = connected();
        let bob = |stage| {
            MatrixEvent::Verification(VerifyUpdate {
                flow: 1,
                peer: "@bob:example.org".into(),
                own: false,
                one_device: false,
                this_device: false,
                peer_verified: false,
                stage,
            })
        };
        app.modal = Some(Modal::Verify(VerifyPopup::flow()));
        app.on_matrix(bob(VerifyStage::Invited));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Waiting for @bob:example.org to accept");
        find(&screen, "invitation");
        find(&screen, "Cancel");
        assert!(!screen.contains("Ask again"), "{screen}");
        assert!(!screen.contains("your other devices"), "{screen}");

        app.on_matrix(bob(VerifyStage::Waiting));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Waiting for @bob:example.org to accept");
        find(&screen, "Ask again");
        assert!(!screen.contains("invitation"), "{screen}");
        assert!(!screen.contains("your other devices"), "{screen}");
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn news_from_an_ended_session_is_dropped() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        // Logging out: what the old session still had queued must not come back.
        app.reset_session();
        app.on_matrix(update(1, VerifyStage::Requested));
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done));
        assert!(app.modal.is_none());
        assert!(app.verify.flow.is_none());
        assert!(app.verify.security.is_none());
        assert!(app.toast.is_none());
        let screen = redraw(&mut app, &mut terminal);
        assert!(!screen.contains("verification"), "{screen}");
        // The next login brings news again.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        app.on_matrix(update(1, VerifyStage::Requested));
        assert!(app.verify.flow.is_some());
        drain(&mut commands);
    }

    #[test]
    fn requests_wait_behind_the_login_form() {
        let (mut app, mut terminal, _commands) = connected();
        app.modal = Some(Modal::Login(crate::modal::LoginForm::new(None)));
        app.on_matrix(update(7, VerifyStage::Requested));
        assert!(matches!(app.modal, Some(Modal::Login(_))));
        // Once the form is gone, the status line offers to answer.
        app.modal = None;
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "verification request");
        app.on_event(click(col + 2, row));
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        // It ends while not shown: just a toast.
        app.modal = None;
        app.on_matrix(update(
            7,
            VerifyStage::Cancelled {
                reason: "Timed out".into(),
            },
        ));
        assert!(app.verify.flow.is_none());
        assert!(app.toast.as_ref().unwrap().0.contains("Timed out"));
    }

    #[test]
    fn new_request_replaces_the_recovery_prompt_and_tiny_screens_survive() {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        app.on_matrix(update(1, VerifyStage::Requested));
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        for stage in [VerifyStage::Requested, compare(), VerifyStage::Done] {
            app.on_matrix(update(1, stage));
            for (w, h) in [(1, 1), (10, 4), (25, 7), (40, 12), (61, 5), (200, 3)] {
                let mut small = Terminal::new(TestBackend::new(w, h)).unwrap();
                small.draw(|f| ui::draw(f, &mut app)).unwrap();
            }
        }
        redraw(&mut app, &mut terminal);
        // Recovery done by verifying: a reopened recovery prompt says so.
        app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Verified,
            recovery: RecoveryStatus::Ready,
            ..unverified()
        }));
        assert_eq!(popup_kind(&app), Some(PopupKind::KeysHere));
    }

    /// Types `text`, a key at a time.
    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    /// Nothing that was typed or pasted is anywhere but in the window it was meant for: the
    /// message box is empty, nothing went out, and no screen shows it.
    fn nothing_went_out(app: &App, commands: &mut Commands, screen: &str) {
        assert_eq!(app.composer.text(), "");
        assert_eq!(drain(commands), Vec::<String>::new());
        assert!(
            !screen.contains("staple") && !screen.contains("horse"),
            "{screen}"
        );
    }

    /// The recovery key is being typed as this device gets its keys after all (the other device
    /// sent them late): the window stays, says so, and takes nothing more.
    #[test]
    fn a_window_with_a_recovery_key_in_it_stays_until_the_user_closes_it() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(without_keys()));
        // From the status line to the window that asks for the key.
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "keys missing");
        app.on_event(click(col + 2, row));
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, " Enter recovery key ");
        wait_guard(&mut app);
        app.on_event(click(col + 2, row));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        type_in(&mut app, "correct horse ");
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            master_key: true,
            recovery: RecoveryStatus::Ready,
            ..without_keys()
        }));
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::Ready));
        // The rest of it, and the Enter after it.
        type_in(&mut app, "battery staple");
        app.on_event(key(KeyCode::Enter));
        let screen = redraw(&mut app, &mut terminal);
        nothing_went_out(&app, &mut commands, &screen);
        find(&screen, KEYS_HERE);
        // Pasted after a pause, with an Enter of its own.
        pause(&mut app);
        app.on_event(InputEvent::Paste("correct horse battery staple\n".into()));
        app.on_event(key(KeyCode::Enter));
        let screen = redraw(&mut app, &mut terminal);
        nothing_went_out(&app, &mut commands, &screen);
        find(&screen, KEYS_HERE);
        // Read, and closed.
        pause(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        nothing_went_out(&app, &mut commands, "");
    }

    /// The account password is being typed as another app sets up encryption: the same.
    #[test]
    fn a_window_with_the_account_password_in_it_stays_until_the_user_closes_it() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
        type_in(&mut app, "correct-horse");
        app.on_matrix(MatrixEvent::Security(unverified()));
        type_in(&mut app, "-battery-staple");
        app.on_event(key(KeyCode::Enter));
        let screen = redraw(&mut app, &mut terminal);
        nothing_went_out(&app, &mut commands, &screen);
        let said = words(&screen);
        assert!(said.contains(crate::matrix::SET_UP_ELSEWHERE), "{said}");
        assert!(!screen.contains("Password"), "{screen}");
        // A click where "Set up" was a moment ago presses nothing either.
        let (col, row) = find(&screen, " Close ");
        app.on_event(click(col + 1, row));
        assert!(matches!(app.modal, Some(Modal::Verify(_))));
        wait_guard(&mut app);
        app.on_event(click(col + 1, row));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        nothing_went_out(&app, &mut commands, "");
    }

    /// Whoever types a recovery key looks for its next group on paper: that is longer than a
    /// pause in the typing.
    #[test]
    fn a_request_waits_behind_a_secret_that_is_half_typed() {
        let recovery_key = |app: &mut App| {
            app.on_matrix(MatrixEvent::Security(unverified()));
            app.open_modal(Modal::Recovery(RecoveryForm::default()));
        };
        let password = |app: &mut App| {
            app.on_matrix(MatrixEvent::Security(Security {
                identity: Identity::Missing,
                ..unverified()
            }));
            app.perform(Action::StartVerification);
            app.on_matrix(MatrixEvent::CrossSigningSetUp(
                SetUpOutcome::NeedsPassword { rejected: false },
            ));
        };
        for open in [&recovery_key as &dyn Fn(&mut App), &password] {
            let (mut app, _, mut commands) = connected();
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            open(&mut app);
            type_in(&mut app, "correct horse");
            drain(&mut commands);
            let window = app.modal.as_ref().map(std::mem::discriminant);
            let kind = popup_kind(&app);
            pause(&mut app);
            app.on_matrix(update(1, VerifyStage::Requested));
            app.on_tick();
            assert_eq!(app.modal.as_ref().map(std::mem::discriminant), window);
            assert_eq!(popup_kind(&app), kind);
            assert_ne!(kind, Some(PopupKind::Flow));
            // It is announced meanwhile, also in a small window.
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, "◆ answer request");
            // The typing goes on, and nothing of it was lost.
            type_in(&mut app, " battery");
            match &app.modal {
                Some(Modal::Recovery(form)) => {
                    assert_eq!(form.key.as_str(), "correct horse battery");
                }
                Some(Modal::Verify(popup)) => assert_eq!(
                    popup.password.as_ref().map(LineEdit::as_str),
                    Some("correct horse battery")
                ),
                other => panic!("another window: {other:?}"),
            }
            // (The tick has the open room watched for changed identities.)
            assert!(
                drain(&mut commands)
                    .iter()
                    .all(|c| c.starts_with("Identity"))
            );
            // Closed by the user: now it opens.
            app.on_event(key(KeyCode::Esc));
            assert_ne!(popup_kind(&app), Some(PopupKind::Flow));
            pause(&mut app);
            app.on_tick();
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        }
    }

    /// Whoever pauses in the middle of a message wants to go on with it: the request waits until
    /// the message is sent, and the Enter that sends it answers nothing.
    #[test]
    fn a_request_waits_until_the_message_is_sent() {
        for asks in [update(1, VerifyStage::Requested), asked_by_a_person()] {
            let (mut app, _, mut commands) = connected();
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            type_in(&mut app, "shall we meet at ");
            pause(&mut app);
            drain(&mut commands);
            app.on_matrix(asks);
            app.on_tick();
            assert!(app.modal.is_none(), "{:?}", app.modal);
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, "◆ answer request");
            // However long the pause, and wherever the keys go meanwhile.
            app.perform(Action::Focus(crate::app::Pane::Timeline));
            pause(&mut app);
            app.on_tick();
            app.perform(Action::Focus(crate::app::Pane::Sidebar));
            pause(&mut app);
            app.on_tick();
            assert!(app.modal.is_none(), "{:?}", app.modal);
            app.perform(Action::Focus(crate::app::Pane::Composer));
            type_in(&mut app, "eight?");
            assert_eq!(app.composer.text(), "shall we meet at eight?");
            app.on_event(key(KeyCode::Enter));
            assert!(app.composer.is_empty());
            let sent = drain(&mut commands);
            assert!(sent.iter().any(|c| c.starts_with("Send")), "{sent:?}");
            assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
            app.on_tick();
            assert!(app.modal.is_none(), "still typing");
            // Nothing is typed any more: now it opens, and an Enter that comes with it answers
            // nothing.
            pause(&mut app);
            app.on_tick();
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
            app.on_event(key(KeyCode::Enter));
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
            let sent = drain(&mut commands);
            assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
        }
    }

    /// Every other field that a request could open over.
    #[test]
    fn a_request_waits_behind_every_field_with_something_in_it() {
        let filter = |app: &mut App| app.perform(Action::FocusRoomFilter);
        let emoji = |app: &mut App| {
            app.perform(Action::Focus(crate::app::Pane::Composer));
            app.perform(Action::OpenEmoji);
        };
        for (open, name) in [
            (&filter as &dyn Fn(&mut App), "room filter"),
            (&emoji, "emoji picker"),
        ] {
            let (mut app, _, _commands) = connected();
            open(&mut app);
            pause(&mut app);
            type_in(&mut app, "ra");
            assert!(app.something_typed(), "{name}");
            pause(&mut app);
            app.on_matrix(update(1, VerifyStage::Requested));
            app.on_tick();
            assert_ne!(popup_kind(&app), Some(PopupKind::Flow), "{name}");
            app.on_event(key(KeyCode::Backspace));
            app.on_event(key(KeyCode::Backspace));
            assert!(!app.something_typed(), "{name}");
            pause(&mut app);
            app.on_tick();
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow), "{name}");
        }
    }

    /// Nobody has to give up a draft to answer: the status line opens the request at any time,
    /// by a click, and "Verify device" by the keys.
    #[test]
    fn a_waiting_request_opens_over_a_draft_when_the_user_asks_for_it() {
        for by_keys in [false, true] {
            let (mut app, _, mut commands) = connected();
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            type_in(&mut app, "shall we meet at ");
            app.on_matrix(update(1, VerifyStage::Requested));
            assert!(app.modal.is_none());
            // At once, without a pause.
            if by_keys {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char('p'),
                    KeyModifiers::CONTROL,
                )));
                type_in(&mut app, "verify device");
                app.on_event(key(KeyCode::Enter));
            } else {
                let screen = redraw(&mut app, &mut terminal);
                let (col, row) = find(&screen, "answer request");
                app.on_event(click(col + 1, row));
            }
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow), "keys: {by_keys}");
            assert!(!app.verify.deferred);
            drain(&mut commands);
            // Its buttons count after the guard time, as ever.
            let screen = redraw(&mut app, &mut terminal);
            let (col, row) = find(&screen, " Accept ");
            app.on_event(click(col + 1, row));
            assert!(drain(&mut commands).is_empty());
            pause(&mut app);
            app.on_event(click(col + 1, row));
            assert_eq!(drain(&mut commands), ["Verification(Answer(1, Accept))"]);
            app.on_event(key(KeyCode::Esc));
            assert!(app.modal.is_none());
            assert_eq!(app.composer.text(), "shall we meet at ");
        }
    }

    /// A request is over after ten minutes. One that waited so long does not open any more, with
    /// or without a word from the worker, which has none while there is no connection.
    #[test]
    fn a_request_that_ran_out_while_it_waited_does_not_open() {
        for told in [true, false] {
            let (mut app, _, mut commands) = connected();
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            type_in(&mut app, "shall we meet at ");
            pause(&mut app);
            app.on_matrix(update(1, VerifyStage::Requested));
            app.on_tick();
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, "◆ answer request");
            drain(&mut commands);
            if told {
                app.on_matrix(update(
                    1,
                    VerifyStage::Cancelled {
                        reason: "It took too long".into(),
                    },
                ));
                let toast = app.toast.as_ref().map(|(said, _)| said.clone());
                assert!(toast.is_some_and(|t| t.contains("It took too long")));
                app.toast = None;
            } else {
                app.verify.came_at = Instant::now().checked_sub(REQUEST_LASTS);
            }
            app.on_tick();
            let screen = redraw(&mut app, &mut terminal);
            assert!(!screen.contains("answer request"), "{screen}");
            app.on_event(key(KeyCode::Enter));
            pause(&mut app);
            app.on_tick();
            assert!(app.modal.is_none(), "{:?}", app.modal);
            let sent = drain(&mut commands);
            assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
            // The next one is asked as ever.
            app.on_matrix(update(2, VerifyStage::Requested));
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        }
    }

    /// An empty field makes way for a request, and then the first keys of the recovery key may
    /// come: they press nothing, and nor does the Enter after them.
    #[test]
    fn keys_for_a_field_that_made_way_answer_no_request() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
        pause(&mut app);
        app.on_matrix(update(1, VerifyStage::Requested));
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        drain(&mut commands);
        // Long after the buttons appeared.
        pause(&mut app);
        type_in(&mut app, "EsTx 1234");
        app.on_event(key(KeyCode::Enter));
        app.on_event(InputEvent::Paste("EsTx 1234\n".into()));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        let screen = redraw(&mut app, &mut terminal);
        nothing_went_out(&app, &mut commands, &screen);
        // A click that comes at once does nothing either, and a moment later it counts.
        let (col, row) = find(&screen, " Accept ");
        app.on_event(click(col + 1, row));
        assert!(drain(&mut commands).is_empty());
        wait_guard(&mut app);
        app.on_event(click(col + 1, row));
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Accept))"]);
    }

    /// Whoever looks up again finds the words that say where the field went, not a request in
    /// their place: that comes once they are closed.
    #[test]
    fn a_request_waits_until_the_words_in_place_of_a_field_are_closed() {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::Security(without_keys()));
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
        type_in(&mut app, "EsTx 1234");
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            master_key: true,
            recovery: RecoveryStatus::Ready,
            ..without_keys()
        }));
        pause(&mut app);
        app.on_matrix(update(1, VerifyStage::Requested));
        app.on_tick();
        assert_eq!(popup_kind(&app), Some(PopupKind::KeysHere));
        find(&redraw(&mut app, &mut terminal), KEYS_HERE);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        pause(&mut app);
        app.on_tick();
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
    }

    /// Closing the window it waits behind says nothing about the request: it is not left to the
    /// other devices, and opens next.
    #[test]
    fn closing_another_window_leaves_the_waiting_request_alone() {
        for asks in [update(1, VerifyStage::Requested), asked_by_a_person()] {
            let (mut app, _, mut commands) = connected();
            app.on_matrix(MatrixEvent::Security(Security {
                identity: Identity::Missing,
                ..unverified()
            }));
            app.perform(Action::StartVerification);
            app.on_matrix(MatrixEvent::CrossSigningSetUp(
                SetUpOutcome::NeedsPassword { rejected: false },
            ));
            type_in(&mut app, "correct horse");
            app.on_matrix(asks);
            drain(&mut commands);
            app.toast = None;
            app.on_event(key(KeyCode::Esc));
            assert!(app.modal.is_none(), "{:?}", app.modal);
            assert!(app.toast.is_none(), "{:?}", app.toast);
            let sent = drain(&mut commands);
            assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
            pause(&mut app);
            app.on_tick();
            assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        }
    }

    /// The other device did not sign this one in time, and the user turned to the recovery key.
    /// The signature that comes then is told in a note: what is typed stays as it is, and so
    /// does its window.
    #[test]
    fn a_late_signature_leaves_the_recovery_key_that_is_typed() {
        let (mut app, _, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            recovery: RecoveryStatus::NeedsKey,
            ..unverified()
        }));
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Unsigned));
        pause(&mut app);
        app.verify_button(Button::RecoveryKey);
        type_in(&mut app, "EsTx");
        drain(&mut commands);
        app.on_matrix(update(1, VerifyStage::Done));
        app.on_matrix(MatrixEvent::Security(without_keys()));
        type_in(&mut app, " 1234");
        let Some(Modal::Recovery(form)) = &app.modal else {
            panic!("another window: {:?}", app.modal);
        };
        assert_eq!(form.key.as_str(), "EsTx 1234");
        let note = app.toast.as_ref().map(|(text, _)| text.as_str());
        assert_eq!(note, Some("This device is now verified"));
        assert!(drain(&mut commands).is_empty());
    }

    /// The recovery key helps where the other device's signature does not come. The worker's
    /// verification, the status and the answer to the key each have their word, one before the
    /// other or not: the device is said to be verified once, and the history to be unlocked once.
    #[test]
    fn a_recovery_key_that_verifies_this_device_is_told_of_once() {
        let words: [fn() -> MatrixEvent; 3] = [
            || update(1, VerifyStage::Done),
            || {
                MatrixEvent::Security(Security {
                    signing_keys: true,
                    master_key: true,
                    recovery: RecoveryStatus::Ready,
                    ..without_keys()
                })
            },
            || MatrixEvent::RecoverResult(Ok(Recovered::All)),
        ];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let (mut app, _, mut commands) = connected();
            app.on_matrix(MatrixEvent::Security(unverified()));
            app.on_matrix(update(1, compare()));
            app.on_matrix(update(1, VerifyStage::Unsigned));
            pause(&mut app);
            app.verify_button(Button::RecoveryKey);
            type_in(&mut app, "EsTx 1234");
            app.on_event(key(KeyCode::Enter));
            assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
            drain(&mut commands);
            let mut notes = Vec::new();
            for word in order {
                app.toast = None;
                app.on_matrix(words[word]());
                notes.extend(app.toast.take().map(|(text, _)| text));
            }
            notes.sort();
            assert_eq!(
                notes,
                ["Encrypted history unlocked", "This device is now verified"],
                "{order:?}"
            );
            assert!(app.modal.is_none(), "{order:?}: {:?}", app.modal);
            assert!(app.verify.flow.is_none(), "{order:?}");
        }
    }

    /// Found on a phone held sideways, where a window has three rows: "Accept" and "Decline"
    /// without a word about who asks.
    #[test]
    fn however_short_the_window_who_asks_and_the_password_show() {
        let short = |app: &mut App, button: &str, whole: &str| {
            let mut shortest = usize::MAX;
            for columns in [36, 41, 60, 80, 110] {
                for rows in 6..40 {
                    let mut short = Terminal::new(TestBackend::new(columns, rows)).unwrap();
                    let text = redraw(app, &mut short);
                    let Some(at) = text.lines().position(|line| line.contains(button)) else {
                        continue;
                    };
                    let shown = text.lines().position(|line| line.contains(whole));
                    assert!(
                        shown.is_some_and(|shown| shown < at),
                        "{columns}x{rows}: {whole:?} not above {button:?} in\n{text}"
                    );
                    let top = text
                        .lines()
                        .position(|line| line.contains(" Verify this device "));
                    shortest = shortest.min(at - top.unwrap_or(0));
                }
            }
            shortest
        };
        let (mut app, _, _commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.on_matrix(update(1, VerifyStage::Requested));
        let shortest = short(&mut app, " Accept ", "“Phone (ABCDEFGH)”");
        assert!(shortest <= 3, "no short window was among them: {shortest}");

        let (mut app, _, _commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
        // (Its title has the words of the first button.)
        short(&mut app, " Close ", "Password");
    }

    #[test]
    fn verify_password_edits_mid_text_and_clicks_to_place() {
        let (mut app, mut terminal, mut commands) = connected();
        let ctrl =
            |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let ctrl_key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::CONTROL));
        let alt = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));

        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Enter));
        let _ = drain(&mut commands);

        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
        for c in "pa👍🏽word".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        let screen = redraw(&mut app, &mut terminal);
        // 7 grapheme clusters render as 7 bullets.
        let (col, row) = find(&screen, "•••••••");
        // Click 3rd bullet (index 2 -> right before 👍🏽) and Delete once -> deletes whole 👍🏽.
        app.on_event(click(col + 2, row));
        app.on_event(key(KeyCode::Delete));
        assert_eq!(set_up_popup(&app).password.as_deref(), Some("paword"));

        // Home, End, Alt-B, Ctrl-K, Ctrl-W edit inside the password field.
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Char('!')));
        app.on_event(ctrl_key(KeyCode::Right));
        app.on_event(key(KeyCode::Char('?')));
        assert_eq!(set_up_popup(&app).password.as_deref(), Some("!paword?"));
        app.on_event(alt('b'));
        app.on_event(ctrl('k'));
        assert_eq!(set_up_popup(&app).password.as_deref(), Some("!"));

        // Tab to buttons: Left/Right step buttons without changing password; clicking label refocuses field.
        app.on_event(key(KeyCode::Tab));
        assert!(!set_up_popup(&app).field_focused);
        app.on_event(key(KeyCode::Right));
        assert_eq!(set_up_popup(&app).password.as_deref(), Some("!"));
        let (lbl_col, lbl_row) = find(&screen, "Password");
        app.on_event(click(lbl_col, lbl_row));
        assert!(set_up_popup(&app).field_focused);

        // Submit consumes secret via take_string(), then retrying stays redacted in Debug.
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Enter));
        let _ = drain(&mut commands);
        assert_eq!(set_up_popup(&app).password.as_deref(), Some(""));
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: true },
        ));
        for c in "hunter99".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        assert_eq!(set_up_popup(&app).password.as_deref(), Some("hunter99"));
        assert!(!format!("{:?}", app.modal).contains("hunter99"));
    }
    #[test]
    fn missing_keys_offer_verifying_again_or_the_recovery_key() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(without_keys()));
        assert_eq!(
            app.setting_value(crate::modal::Setting::Encryption),
            "verified, but without the signing keys, Enter to fix"
        );
        // The status line says so, and a click on it opens the ways out.
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "keys missing");
        app.on_event(click(col + 2, row));
        assert_eq!(popup_kind(&app), Some(PopupKind::KeysMissing));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "did not get your signing keys");
        find(&screen, "lacks the signing keys");
        find(&screen, "Enter recovery key");
        assert!(drain(&mut commands).is_empty());
        // Enter alone closes: saying yes takes a choice.
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(drain(&mut commands).is_empty());

        // Verify again: a new verification of this device.
        app.perform(Action::StartVerification);
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, "Verify again");
        app.on_event(click(col + 2, row));
        assert!(drain(&mut commands).is_empty(), "inside the guard time");
        wait_guard(&mut app);
        app.on_event(click(col + 2, row));
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        assert!(app.modal.is_none());

        // Enter recovery key: the recovery form.
        app.perform(Action::StartVerification);
        wait_guard(&mut app);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        assert!(drain(&mut commands).is_empty());

        // The keys come while the popup is open: it shows the status instead.
        app.modal = None;
        app.perform(Action::StartVerification);
        assert_eq!(popup_kind(&app), Some(PopupKind::KeysMissing));
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            master_key: true,
            ..without_keys()
        }));
        assert_eq!(popup_kind(&app), Some(PopupKind::Status));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "this device can verify others");
        assert!(!screen.contains("keys missing"), "{screen}");
    }

    /// From an unverified device to the Done screen of its verification, with the
    /// keys about to come.
    fn verified_just_now() -> (
        App,
        Terminal<TestBackend>,
        tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
    ) {
        let (mut app, mut terminal, mut commands) = connected();
        stop_typing(&mut app);
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.perform(Action::StartVerification);
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        app.on_matrix(update(1, VerifyStage::Waiting));
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Done));
        app.on_matrix(MatrixEvent::Security(without_keys()));
        assert!(app.verify.done_at.is_some());
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Your other device sends it the keys");
        assert!(!screen.contains("keys missing"), "{screen}");
        assert!(!screen.contains("Verify again"), "{screen}");
        (app, terminal, commands)
    }

    /// Lets the grace time for the keys pass.
    fn grace_over(app: &mut App) {
        app.verify.done_at = Instant::now().checked_sub(KEYS_GRACE);
    }

    #[test]
    fn keys_that_do_not_come_are_mentioned_after_the_grace_time() {
        let (mut app, mut terminal, mut commands) = verified_just_now();
        // Within the grace time: nothing to redraw.
        app.dirty = false;
        app.verify_tick();
        assert!(!app.dirty);
        // Over: redrawn once, with no key pressed and nothing from the server.
        grace_over(&mut app);
        app.verify_tick();
        assert!(app.dirty);
        app.dirty = false;
        app.verify_tick();
        assert!(!app.dirty);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "The signing keys did not come");
        find(&screen, "keys missing");
        // The buttons are new: a moment before they count. (The button, not the line
        // above it, which says "Verify again, or …".)
        let (col, row) = find(&screen, "Verify again ");
        app.on_event(click(col + 2, row));
        assert!(drain(&mut commands).is_empty());
        wait_guard(&mut app);
        app.on_event(click(col + 2, row));
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
        assert!(app.modal.is_none());
        assert!(app.verify.flow.is_none());
        // The new verification starts over: no grace, no warning until it ends.
        app.on_matrix(update(2, VerifyStage::Waiting));
        assert!(app.verify.done_at.is_none());
        assert!(!app.verify.keys_warned);
        let screen = redraw(&mut app, &mut terminal);
        assert!(!screen.contains("keys missing"), "{screen}");
        app.on_matrix(update(2, VerifyStage::Done));
        assert!(app.verify.done_at.is_some());
        // Logging out forgets it.
        app.reset_session();
        assert!(app.verify.done_at.is_none());
        assert!(!app.verify.keys_warned);
    }

    #[test]
    fn keys_that_came_in_time_are_not_mentioned() {
        let (mut app, mut terminal, _commands) = verified_just_now();
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            master_key: true,
            ..without_keys()
        }));
        grace_over(&mut app);
        app.dirty = false;
        app.verify_tick();
        assert!(!app.dirty);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "Your other device sends it the keys");
        assert!(!screen.contains("did not come"), "{screen}");
        assert!(!screen.contains("keys missing"), "{screen}");
    }

    #[test]
    fn the_order_of_the_answers_is_asked_for_only_while_it_matters() {
        let (mut app, mut terminal, _commands) = connected();
        let order = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
            let screen = redraw(app, terminal);
            if screen.contains("here first") {
                "this one first"
            } else if screen.contains("first, then here") {
                "the other one first"
            } else {
                "none"
            }
        };
        let compare_with = |this_device, peer_verified| {
            MatrixEvent::Verification(VerifyUpdate {
                flow: 1,
                peer: "Phone (ABCDEFGH)".into(),
                own: true,
                one_device: false,
                this_device,
                peer_verified,
                stage: compare(),
            })
        };
        // This device is new: the other one confirms first.
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(compare_with(true, true));
        assert_eq!(order(&mut app, &mut terminal), "the other one first");
        // It is verified already, only without the keys: the other one trusts it, and
        // answers whatever the order.
        app.on_matrix(MatrixEvent::Security(without_keys()));
        assert_eq!(order(&mut app, &mut terminal), "none");
        // This device vouches for a new one: this one confirms first.
        app.on_matrix(MatrixEvent::Security(Security {
            signing_keys: true,
            master_key: true,
            ..without_keys()
        }));
        app.on_matrix(compare_with(false, false));
        assert_eq!(order(&mut app, &mut terminal), "this one first");
        // ...unless this device trusts it already.
        app.on_matrix(compare_with(false, true));
        assert_eq!(order(&mut app, &mut terminal), "none");
        // Someone else: no such advice.
        app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "@friend:example.org".into(),
            own: false,
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage: compare(),
        }));
        assert_eq!(order(&mut app, &mut terminal), "none");
    }

    /// A device that is as it should be, but for its keys on the server.
    fn with_own_keys(own_keys: OwnKeys) -> MatrixEvent {
        MatrixEvent::Security(Security {
            signing_keys: true,
            master_key: true,
            recovery: RecoveryStatus::Ready,
            own_keys,
            ..without_keys()
        })
    }

    /// The server had lost this device's keys and has them again: the user reads what that
    /// means, all of it on the smallest screen, and once.
    #[test]
    fn keys_that_were_sent_again_are_told_once_in_a_window_that_stays() {
        for (found, text) in [
            (OwnKeys::SentAgain, KEYS_SENT_AGAIN),
            (OwnKeys::Lost, KEYS_LOST),
        ] {
            let (mut app, _, mut commands) = connected();
            let mut small = Terminal::new(TestBackend::new(41, 12)).unwrap();
            app.on_matrix(with_own_keys(OwnKeys::There));
            app.on_matrix(with_own_keys(OwnKeys::Gone));
            assert!(app.modal.is_none() && app.toast.is_none(), "not yet");
            app.on_matrix(with_own_keys(found));
            let screen = redraw(&mut app, &mut small);
            assert!(words(&screen).contains(text), "{screen}");
            let Some(Modal::Toast(note)) = &mut app.modal else {
                panic!("no window:\n{screen}");
            };
            assert!(
                note.is_unasked(),
                "it does not go by a key meant for the chat"
            );
            note.settle();
            app.after_a_pause();
            app.on_event(key(KeyCode::Esc));
            assert!(app.modal.is_none(), "read");
            // Something else changed.
            app.on_matrix(match with_own_keys(found) {
                MatrixEvent::Security(security) => MatrixEvent::Security(Security {
                    devices: 7,
                    ..security
                }),
                other => other,
            });
            app.tell_later_tick();
            assert!(app.modal.is_none(), "once");
            assert!(drain(&mut commands).is_empty(), "nothing by itself");
        }
    }

    /// It waits for what is typed, like everything that has to be read.
    #[test]
    fn keys_that_were_sent_again_are_told_after_what_is_typed() {
        let (mut app, _, _commands) = connected();
        app.verify.last_key = Some(Instant::now());
        app.on_matrix(with_own_keys(OwnKeys::SentAgain));
        assert!(app.modal.is_none(), "not over what is typed");
        stop_typing(&mut app);
        app.tell_later_tick();
        assert!(matches!(&app.modal, Some(Modal::Toast(note)) if note.text == KEYS_SENT_AGAIN));
    }

    /// Every state of a device without its own keys on the server, as far as the rest goes.
    fn without_own_keys() -> Vec<Security> {
        let mut all = Vec::new();
        for own_keys in [OwnKeys::Gone, OwnKeys::Lost] {
            for device in [
                DeviceTrust::Verified,
                DeviceTrust::Unverified,
                DeviceTrust::Unknown,
            ] {
                for identity in [Identity::Present, Identity::Missing, Identity::Unknown] {
                    for bits in 0..8 {
                        all.push(Security {
                            device,
                            identity,
                            replaced: bits & 1 != 0,
                            signing_keys: bits & 2 != 0,
                            master_key: bits & 2 != 0,
                            other_devices: bits & 4 != 0,
                            recovery: RecoveryStatus::Ready,
                            own_keys,
                            ..without_keys()
                        });
                    }
                }
            }
        }
        all
    }

    /// Nobody can encrypt for this device, whatever else is known of it: every place that says
    /// how it stands says that, and nothing is begun that takes a device which is fine. (A new
    /// place of the kind is to ask [`Security::standing`], and belongs in here. See
    /// `who_looks_at_the_trust_alone_has_a_reason`.)
    #[test]
    fn nothing_takes_a_device_without_its_own_keys_for_one_that_is_fine() {
        use crate::devices::{Tone, trust_here, trust_tone};
        use crate::matrix::{Session, SessionTrust};
        use crate::verify::{Hint, describe, missing_keys_note, setting};
        const GONE: &str = "others cannot encrypt for it";
        for security in without_own_keys() {
            let what = format!("{security:?}");
            assert_eq!(security.standing(), Standing::OwnKeysGone, "{what}");
            let (text, tone) = setting(Some(security));
            assert_eq!(text, "others cannot encrypt for it, Enter for details");
            assert_eq!(tone, Tone::Warn);
            let rows = describe(&security);
            assert_eq!(rows[0], ("This device", GONE), "{what}");
            assert!(!rows[1].1.contains("this device can"), "{what}: {rows:?}");
            let this = Session {
                device_id: "DEVICE".into(),
                name: None,
                last_seen: None,
                last_ip: None,
                current: true,
                trust: SessionTrust::Verified,
            };
            for vouched in [true, false] {
                let stands = trust_here(&this, security.own_keys);
                assert_eq!(trust_tone(stands, vouched), Tone::Warn, "{what}");
            }

            let (mut app, mut terminal, mut commands) = connected();
            app.on_matrix(MatrixEvent::Security(Security {
                device: DeviceTrust::Unverified,
                ..security
            }));
            app.modal = None;
            app.toast = None;
            app.on_matrix(MatrixEvent::Security(security));
            assert!(app.toast.is_none(), "{what}: {:?}", app.toast);
            let now = Instant::now();
            assert_eq!(app.verify.hint(false, now), Some(Hint::OwnKeysGone));
            let refused = app.verify.people_refusal(now);
            assert_eq!(refused, Some(PeopleRefusal::OwnKeysGone), "{what}");
            let refused = app.grant_refusal();
            assert_eq!(refused, Some(crate::grant::Refusal::OwnKeysGone), "{what}");
            // Also while there is no connection.
            for live in [true, false] {
                app.session_restarting = !live;
                app.modal = None;
                app.perform(Action::StartVerification);
                assert_eq!(popup_kind(&app), Some(PopupKind::Status), "{what}");
            }
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, &format!("This device    {GONE}"));
            let note = missing_keys_note(&security).unwrap();
            assert!(words(&screen).contains(note), "{screen}");
            assert!(drain(&mut commands).is_empty(), "{what}");

            app.modal = None;
            app.perform(Action::Doctor);
            let screen = redraw(&mut app, &mut terminal);
            assert!(words(&screen).contains(GONE), "{screen}");
            let Some(Modal::Doctor(doctor)) = &app.modal else {
                panic!("{what}: no report");
            };
            let first = &doctor.report.sections[0];
            assert_eq!(first.title, "Encryption");
            let [line] = first.lines.as_slice() else {
                panic!("{what}: {first:?}");
            };
            assert_eq!((line.label, line.value.as_str()), rows[0]);
            assert_eq!(line.hint.as_deref(), Some(note));
            assert_eq!(line.level, crate::doctor::Level::Missing);
        }
    }

    /// The status line says it once nothing is open any more, with a way to more about it, and
    /// before all else that it could say of this device.
    #[test]
    fn the_status_line_says_that_the_devices_keys_are_gone() {
        for own_keys in [OwnKeys::Gone, OwnKeys::Lost] {
            for device in [DeviceTrust::Verified, DeviceTrust::Unverified] {
                let (mut app, mut terminal, _commands) = connected();
                app.on_matrix(MatrixEvent::Security(Security {
                    own_keys,
                    device,
                    ..without_keys()
                }));
                app.modal = None;
                let screen = redraw(&mut app, &mut terminal);
                find(&screen, "⚠ device keys gone");
                assert!(!screen.contains("unverified device"), "{screen}");
            }
        }
    }

    /// The window with the status turns to what became of the keys by itself: the same is not
    /// told once more after it. In any other case it is.
    #[test]
    fn what_the_open_status_says_is_not_told_again() {
        for open in [true, false] {
            let (mut app, mut terminal, _commands) = connected();
            app.on_matrix(with_own_keys(OwnKeys::Gone));
            if open {
                app.perform(Action::StartVerification);
                assert_eq!(popup_kind(&app), Some(PopupKind::Status));
            }
            app.on_matrix(with_own_keys(OwnKeys::Lost));
            let screen = redraw(&mut app, &mut terminal);
            assert!(words(&screen).contains(KEYS_LOST), "{screen}");
            assert_eq!(popup_kind(&app), open.then_some(PopupKind::Status));
            assert!(app.tell_later.is_empty() && app.toast.is_none());
        }
        // That they are there again, it does not say.
        let (mut app, _, _commands) = connected();
        app.on_matrix(with_own_keys(OwnKeys::Gone));
        app.perform(Action::StartVerification);
        app.on_matrix(with_own_keys(OwnKeys::SentAgain));
        assert_eq!(app.tell_later, [KEYS_SENT_AGAIN]);
    }

    /// Whether this device is verified is one part of how it stands. Whoever looks at that part
    /// alone is counted here, with the reason: all others ask [`Security::standing`].
    #[test]
    fn who_looks_at_the_trust_alone_has_a_reason() {
        let reasons = [
            // Whether the other device's signature came, which has its own window; and the
            // notice of that, which asks for the standing, too.
            ("app/verify.rs", 2),
            // All three signing keys go to a new device: beside the standing.
            ("app/grant.rs", 1),
            // Whether it can vouch for another session: after the standing was asked.
            ("app/devices.rs", 1),
            // What it takes to read the backup: no matter who can encrypt for this device.
            ("devices.rs", 1),
            // Nor for the recovery, which is even needed more then.
            ("recovery.rs", 2),
            // The stored device that catches messages has keys of its own.
            ("catching.rs", 1),
            // What helps to read a message that came without its key.
            ("model.rs", 2),
            // The standing itself, two parts of it, and the rows with the single facts.
            ("verify.rs", 5),
            // Which of the two confirms first.
            ("ui/verify.rs", 1),
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for folder in ["", "app", "ui"] {
            for file in std::fs::read_dir(src.join(folder)).unwrap() {
                let path = file.unwrap().path();
                if path.extension().is_none_or(|end| end != "rs") {
                    continue;
                }
                let name = path.strip_prefix(&src).unwrap().to_str().unwrap();
                let name = name.replace('\\', "/");
                // (These are tests as a whole.)
                if [
                    "again",
                    "late_news",
                    "fresh",
                    "samples",
                    "inventory",
                    "random",
                    "twice",
                ]
                .iter()
                .any(|tests| name == format!("app/{tests}.rs"))
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let tests = ["mod tests {", "pub(super) mod tests {"];
                let tests = tests.map(|begin| format!("\n#[cfg(test)]\n{begin}"));
                let end = tests.iter().find_map(|begin| text.find(begin.as_str()));
                let code = &text[..end.unwrap_or(text.len())];
                let times = code.matches("DeviceTrust::Verified").count();
                if times > 0 {
                    found.push((name, times));
                }
            }
        }
        found.sort();
        let mut reasons = reasons.map(|(name, times)| (name.to_owned(), times));
        reasons.sort();
        assert_eq!(found, reasons);
    }

    /// The keys are there: nothing is wrong with the device.
    #[test]
    fn a_device_whose_keys_are_there_is_called_verified() {
        for own_keys in [OwnKeys::There, OwnKeys::SentAgain] {
            let (mut app, _, _commands) = connected();
            app.on_matrix(with_own_keys(own_keys));
            assert_eq!(
                crate::verify::setting_text(app.verify.security),
                "this device is verified"
            );
        }
    }
}
