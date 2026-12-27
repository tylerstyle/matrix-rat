//! The app's side of adding a device with a QR code: a step of the sessions popup
//! ([`SessionStage::Grant`]) that follows what the worker says.

use super::App;
use crate::devices::{Click, SessionStage};
use crate::grant::{Grant, Modules, Refusal, Step, may_try_again};
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::EditKeys;
use crate::matrix::{
    DeviceTrust, DevicesCmd, GrantEnd, GrantStep, GrantSupport, Identity, MatrixCmd,
};
use crate::modal::Modal;
use crate::verify::Standing;

/// The buttons under the approval address, in their order.
pub(crate) const APPROVE_BUTTONS: [(&str, Click); 3] = [
    (" Open in browser ", Click::OpenWeb),
    (" Copy address ", Click::CopyAddress),
    (" Cancel ", Click::Cancel),
];

impl App {
    /// Why no device can be added from here, as far as that is known without asking.
    pub(crate) fn grant_refusal(&self) -> Option<Refusal> {
        let server = self.devices.grant_support.and_then(Refusal::of);
        // What no verification changes comes first.
        if let Some(refusal) = server
            && !refusal.may_change()
        {
            return Some(refusal);
        }
        if let Some(security) = &self.verify.security {
            if security.standing() == Standing::OwnKeysGone {
                return Some(Refusal::OwnKeysGone);
            }
            // The new device gets all three signing keys from this one.
            if matches!(security.device, DeviceTrust::Unverified)
                || security.identity == Identity::Missing
            {
                return Some(Refusal::VerifyFirst);
            }
            if security.device == DeviceTrust::Verified
                && !(security.signing_keys && security.master_key)
            {
                return Some(Refusal::KeysMissing);
            }
        }
        server
    }

    /// [`Self::grant_refusal`] where trying again would not help: the entry is greyed.
    pub(crate) fn grant_refused(&self) -> Option<Refusal> {
        self.grant_refusal().filter(|refusal| !refusal.may_change())
    }

    /// "Add a device with a QR code…" from anywhere: the sessions popup, at that step.
    pub(super) fn open_add_device(&mut self) {
        self.open_sessions();
        if matches!(self.modal, Some(Modal::Sessions(_))) {
            self.devices_click(Click::AddDevice);
        }
    }

    /// The exchange with another device is on screen: nothing may take its place by
    /// itself.
    pub(super) fn grant_running(&self) -> bool {
        self.grant().is_some_and(Grant::running)
    }

    fn grant(&self) -> Option<&Grant> {
        match &self.modal {
            Some(Modal::Sessions(popup)) => match &popup.stage {
                SessionStage::Grant(grant) => Some(grant),
                SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => None,
            },
            _ => None,
        }
    }

    fn grant_mut(&mut self) -> Option<&mut Grant> {
        match &mut self.modal {
            Some(Modal::Sessions(popup)) => match &mut popup.stage {
                SessionStage::Grant(grant) => Some(grant),
                SessionStage::List | SessionStage::Rename(_) | SessionStage::SignOut(_) => None,
            },
            _ => None,
        }
    }

    fn show_grant(&mut self, grant: Grant) {
        if let Some(Modal::Sessions(popup)) = &mut self.modal {
            popup.stage = SessionStage::Grant(Box::new(grant));
        }
    }

    /// Has the worker ask what the server offers, unless it is at it. The answer to an
    /// earlier question stays until the new one is there.
    pub(super) fn ask_grant_support(&mut self) {
        if self.devices.grant_asked.is_some() {
            return;
        }
        self.devices.next_request += 1;
        let request = self.devices.next_request;
        self.devices.grant_asked = Some(request);
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::GrantSupport { request }));
    }

    /// The button, the key or the entry: shows why it cannot be done, asks the server
    /// if that is not known, or starts.
    pub(super) fn add_device(&mut self) {
        if let Some(refusal) = self.grant_refused() {
            return self.show_grant(Grant::new(None, Step::Refused(refusal)));
        }
        if !self.worker_live() {
            let reason = self.offline_or_demo_reason();
            return self.show_toast(reason);
        }
        if self.devices.grant_support == Some(GrantSupport::Offered) {
            return self.start_grant();
        }
        self.ask_grant_support();
        self.show_grant(Grant::new(None, Step::Asking));
    }

    fn start_grant(&mut self) {
        self.devices.next_request += 1;
        let request = self.devices.next_request;
        self.devices.grant = Some(request);
        self.show_grant(Grant::new(Some(request), Step::Making));
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::Grant { request }));
    }

    /// Has the worker drop the exchange, if one is under way.
    fn stop_grant(&mut self) {
        if let Some(request) = self.devices.grant.take() {
            self.send_matrix(MatrixCmd::Devices(DevicesCmd::GrantCancel { request }));
        }
    }

    /// Called a few times a second: an exchange whose popup is gone (popups close in
    /// many places) ends.
    pub(super) fn grant_watch(&mut self) {
        if self.devices.grant.is_some()
            && self.grant().and_then(|grant| grant.request) != self.devices.grant
        {
            self.stop_grant();
        }
    }

    /// The worker is a new one: what the old one was asked is lost with it.
    pub(super) fn grant_restarted(&mut self) {
        self.devices.grant = None;
        self.devices.grant_asked = None;
        if let Some(grant) = self.grant_mut() {
            grant.request = None;
            if grant.running() {
                grant.go(Step::Ended(GrantEnd::Unreachable));
            } else if matches!(grant.step, Step::Asking) {
                grant.go(Step::Refused(Refusal::Unknown));
            }
        }
    }

    /// A control of the popup while a device is added.
    pub(super) fn grant_click(&mut self, click: Click) {
        let connected = self.worker_live();
        let Some(grant) = self.grant_mut() else {
            return;
        };
        let armed = grant.armed();
        match (&mut grant.step, click) {
            (_, Click::Cancel) => {
                let left_open = grant.running() && grant.approvable;
                if left_open {
                    // What was approved in the browser cannot be taken back from here:
                    // said on a page of its own, not in a line that passes.
                    grant.request = None;
                    grant.go(Step::Left);
                } else if let Some(Modal::Sessions(popup)) = &mut self.modal {
                    popup.stage = SessionStage::List;
                }
                self.stop_grant();
            }
            (Step::Digits(digits), Click::Confirm) => {
                if let Some(number) = digits.send(connected)
                    && let Some(request) = grant.request
                {
                    self.send_matrix(MatrixCmd::Devices(DevicesCmd::GrantDigits {
                        request,
                        digits: number,
                    }));
                }
            }
            (
                Step::Approve {
                    address, opened, ..
                },
                Click::OpenWeb,
            ) if armed => {
                *opened = true;
                let address = address.clone();
                self.open_externally(address);
                self.show_toast("Opened in your browser");
            }
            (Step::Approve { address, .. }, Click::CopyAddress) => {
                self.pending_copy = Some(address.clone().into());
                self.show_toast("Address copied");
            }
            (Step::Refused(refusal), Click::NewCode) if armed && refusal.may_change() => {
                self.add_device();
            }
            (Step::Ended(end), Click::NewCode) if armed && may_try_again(*end) => {
                self.add_device();
            }
            _ => {}
        }
    }

    pub(super) fn on_grant_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(grant) = self.grant_mut() else {
            return;
        };
        let armed = grant.armed();
        if let Some(digits) = grant.digits_mut()
            && code != KeyCode::Enter
        {
            digits.edit(|field| field.handle_key(code, mods, EditKeys::FULL));
            return;
        }
        let new_code = match &grant.step {
            Step::Refused(refusal) => refusal.may_change(),
            Step::Ended(end) => may_try_again(*end),
            Step::Asking
            | Step::Making
            | Step::Code(_)
            | Step::Digits(_)
            | Step::Approve { .. }
            | Step::Keys
            | Step::Done
            | Step::Left => false,
        };
        let click = match (&mut grant.step, code) {
            (Step::Digits(_), KeyCode::Enter) => Some(Click::Confirm),
            (Step::Approve { focus, .. }, KeyCode::Tab | KeyCode::Right) => {
                *focus = (*focus + 1) % APPROVE_BUTTONS.len();
                None
            }
            (Step::Approve { focus, .. }, KeyCode::BackTab | KeyCode::Left) => {
                *focus = (*focus + APPROVE_BUTTONS.len() - 1) % APPROVE_BUTTONS.len();
                None
            }
            (Step::Approve { focus, .. }, KeyCode::Enter) if armed => {
                APPROVE_BUTTONS.get(*focus).map(|(_, click)| *click)
            }
            (Step::Approve { .. }, KeyCode::Char('o')) if plain => Some(Click::OpenWeb),
            (Step::Approve { .. }, KeyCode::Char('c')) if plain => Some(Click::CopyAddress),
            (_, KeyCode::Char('n')) if plain && new_code => Some(Click::NewCode),
            (_, KeyCode::Enter) if new_code => Some(Click::NewCode),
            // Nothing left to do but go back.
            (Step::Refused(_) | Step::Done | Step::Ended(_) | Step::Left, KeyCode::Enter)
                if armed =>
            {
                Some(Click::Cancel)
            }
            _ => None,
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }

    // ----- worker events --------------------------------------------------------------

    pub(super) fn on_grant_support(&mut self, request: u64, support: GrantSupport) {
        if self.devices.grant_asked != Some(request) {
            return;
        }
        self.devices.grant_asked = None;
        self.devices.grant_support = Some(support);
        // Waited for: on with it, or why not.
        if self
            .grant()
            .is_some_and(|grant| matches!(grant.step, Step::Asking))
        {
            match self.grant_refusal() {
                Some(refusal) => self.show_grant(Grant::new(None, Step::Refused(refusal))),
                None => self.start_grant(),
            }
        }
    }

    pub(super) fn on_grant(&mut self, request: u64, step: GrantStep) {
        if self.devices.grant == Some(request)
            && matches!(step, GrantStep::Done | GrantStep::Ended(_))
        {
            self.devices.grant = None;
        }
        let shown = self
            .grant_mut()
            .filter(|grant| grant.request == Some(request));
        let Some(grant) = shown else {
            // It was left, and the device came in before the worker heard.
            if step == GrantStep::Done {
                self.show_toast("The new device is logged in and verified");
            }
            return;
        };
        match step {
            GrantStep::Code(data) => match Modules::new(&data.0) {
                Some(code) => grant.go(Step::Code(code)),
                None => {
                    tracing::warn!("the login code is too long to be shown");
                    grant.request = None;
                    grant.go(Step::Ended(GrantEnd::Failed));
                    self.stop_grant();
                }
            },
            GrantStep::Scanned => grant.ask_digits(),
            GrantStep::Approve {
                address,
                at_login_server,
            } => {
                grant.approvable = true;
                grant.go(Step::Approve {
                    address,
                    at_login_server,
                    focus: 0,
                    opened: false,
                });
            }
            GrantStep::Keys => grant.go(Step::Keys),
            GrantStep::Done => {
                grant.request = None;
                grant.go(Step::Done);
            }
            GrantStep::Ended(end) => {
                grant.request = None;
                grant.go(Step::Ended(end));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::app::OsRequest;
    use crate::app::devices::tests::{
        click, connected, devices, drain, find, key, listed, screen, security, sessions, toast,
        type_text,
    };
    use crate::matrix::{
        BackupStatus, CodeData, DevicesEvent, MatrixEvent, OwnKeys, RecoveryStatus, Security,
    };
    use crate::modal::Setting;
    use crate::time::Instant;
    use crate::ui::hit::HitId;

    /// As long as what a current server gives (MSC4388), and as an older one does
    /// (MSC4108).
    const SHORT: usize = 118;
    const LONG: usize = 183;

    fn data(len: usize) -> CodeData {
        CodeData((0..len).map(|at| (at * 37 % 251) as u8).collect())
    }

    /// The sessions popup on a small window, with what was asked for it.
    fn opened() -> (
        App,
        Terminal<TestBackend>,
        UnboundedReceiver<MatrixCmd>,
        u64,
    ) {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        drain(&mut commands);
        app.perform(Action::Setting(Setting::Sessions));
        let asked = support_asked(&mut commands).expect("the server is not asked");
        app.on_matrix(listed(&app, Ok(sessions())));
        screen(&mut app, &mut terminal);
        (app, terminal, commands, asked)
    }

    /// The one request what the server offers, among what was sent.
    fn support_asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Option<u64> {
        let asked: Vec<u64> = drain(commands)
            .into_iter()
            .filter_map(|command| match command {
                MatrixCmd::Devices(DevicesCmd::GrantSupport { request }) => Some(request),
                _ => None,
            })
            .collect();
        assert!(asked.len() < 2, "asked more than once");
        asked.first().copied()
    }

    fn support(request: u64, support: GrantSupport) -> MatrixEvent {
        devices(DevicesEvent::GrantSupport { request, support })
    }

    fn step(request: u64, step: GrantStep) -> MatrixEvent {
        devices(DevicesEvent::Grant { request, step })
    }

    /// The exchange that was started, and nothing else.
    fn started(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
        match drain(commands).as_slice() {
            [MatrixCmd::Devices(DevicesCmd::Grant { request })] => *request,
            other => panic!("not started: {other:?}"),
        }
    }

    fn cancelled(commands: &mut UnboundedReceiver<MatrixCmd>) -> Option<u64> {
        match drain(commands).as_slice() {
            [] => None,
            [MatrixCmd::Devices(DevicesCmd::GrantCancel { request })] => Some(*request),
            other => panic!("more than a cancel: {other:?}"),
        }
    }

    /// The popup with an exchange that waits for the server's code.
    fn making() -> (
        App,
        Terminal<TestBackend>,
        UnboundedReceiver<MatrixCmd>,
        u64,
    ) {
        let (mut app, terminal, mut commands, asked) = opened();
        app.on_matrix(support(asked, GrantSupport::Offered));
        app.on_event(key(KeyCode::Char('n')));
        let request = started(&mut commands);
        (app, terminal, commands, request)
    }

    fn approve(request: u64) -> MatrixEvent {
        step(
            request,
            GrantStep::Approve {
                address: "https://account.example.org/link?code=ABCD-EFGH".into(),
                at_login_server: true,
            },
        )
    }

    /// What the popup says in a window of 80x24, without its frame and what is beside it.
    fn said(text: &str) -> String {
        let inside: String = text
            .lines()
            .flat_map(|line| line.chars().skip(7).take(67).chain([' ']))
            .collect();
        inside.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The guard time of the step that is shown is over.
    fn arm(app: &mut App) {
        let grant = app.grant_mut().expect("no device is being added");
        grant.since = Instant::now()
            .checked_sub(crate::verify::GUARD * 2)
            .expect("the clock has run that long");
    }

    fn shown_step(app: &App) -> &Step {
        &app.grant().expect("no device is being added").step
    }

    fn in_list(app: &App) -> bool {
        matches!(&app.modal, Some(Modal::Sessions(popup)) if matches!(popup.stage, SessionStage::List))
    }

    #[test]
    fn the_server_is_asked_when_the_sessions_open_and_a_refusal_greys_the_entry() {
        let (mut app, mut terminal, mut commands, asked) = opened();
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Add a device with a QR code"), "{text}");
        assert!(text.contains("asking the server…"), "{text}");
        assert!(text.contains("a addresses · n add · Esc close"), "{text}");
        // An answer to an older question changes nothing.
        app.on_matrix(support(asked + 1, GrantSupport::NotOffered));
        assert_eq!(app.devices.grant_support, None);

        for (answer, reason) in [
            (GrantSupport::NotOffered, "this server does not offer it"),
            (
                GrantSupport::NeedsBrowserLogin,
                "needs a login by the browser",
            ),
        ] {
            app.devices.grant_asked = Some(asked);
            app.on_matrix(support(asked, answer));
            let text = screen(&mut app, &mut terminal);
            assert!(text.contains(reason), "{reason} not in\n{text}");
            let entry = app
                .palette_context()
                .add_device_refused
                .expect("the entry is offered");
            assert_eq!(entry, reason);
            // The button says more, and starts nothing.
            let (col, row) = find(&text, "Add a device with");
            app.on_event(click(col, row));
            assert!(matches!(shown_step(&app), Step::Refused(_)));
            assert!(drain(&mut commands).is_empty());
            let text = screen(&mut app, &mut terminal);
            assert!(!text.contains("Try again"), "{text}");
            app.on_event(key(KeyCode::Esc));
            assert!(in_list(&app));
        }
        // One that can: nothing stands beside the button.
        app.devices.grant_asked = Some(asked);
        app.on_matrix(support(asked, GrantSupport::Offered));
        assert_eq!(app.palette_context().add_device_refused, None);
        assert_eq!(app.grant_refusal(), None);
    }

    #[test]
    fn a_device_that_has_no_keys_to_give_says_to_verify_it_first() {
        let (mut app, mut terminal, mut commands, asked) = opened();
        app.on_matrix(support(asked, GrantSupport::Offered));
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::NeedsKey,
        )));
        drain(&mut commands);
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("verify this device first"), "{text}");
        app.on_event(key(KeyCode::Char('n')));
        assert!(matches!(
            shown_step(&app),
            Step::Refused(Refusal::VerifyFirst)
        ));
        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        // Verified, but one of the three signing keys did not come.
        app.on_matrix(MatrixEvent::Security(Security {
            master_key: false,
            ..security(
                DeviceTrust::Verified,
                BackupStatus::Enabled,
                RecoveryStatus::Ready,
            )
        }));
        assert_eq!(app.grant_refused(), Some(Refusal::KeysMissing));
        // It is verified by its store alone: the server does not have its keys.
        app.on_matrix(MatrixEvent::Security(Security {
            own_keys: OwnKeys::Gone,
            ..security(
                DeviceTrust::Verified,
                BackupStatus::Enabled,
                RecoveryStatus::Ready,
            )
        }));
        assert_eq!(app.grant_refused(), Some(Refusal::OwnKeysGone));
        // What no verification changes comes first.
        app.devices.grant_support = Some(GrantSupport::NotOffered);
        assert_eq!(app.grant_refused(), Some(Refusal::NotOffered));
        // As long as nothing is known, nothing is refused.
        app.devices.grant_support = None;
        app.verify.security = None;
        assert_eq!(app.grant_refused(), None);
    }

    #[test]
    fn a_server_that_could_not_be_asked_is_asked_again() {
        let (mut app, mut terminal, mut commands, asked) = opened();
        app.on_matrix(support(asked, GrantSupport::Unknown));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("could not be asked; try again"), "{text}");
        // Not greyed anywhere: trying again is the way on.
        assert_eq!(app.palette_context().add_device_refused, None);
        app.on_event(key(KeyCode::Char('n')));
        let again = support_asked(&mut commands).expect("not asked again");
        assert!(matches!(shown_step(&app), Step::Asking));
        app.on_matrix(support(again, GrantSupport::Unknown));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Try again"), "{text}");
        // Enter that was meant for the step before does nothing.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        let third = support_asked(&mut commands).expect("not asked again");
        // The answer goes on by itself: that is what was asked for.
        app.on_matrix(support(third, GrantSupport::Offered));
        started(&mut commands);
        assert!(matches!(shown_step(&app), Step::Making));
    }

    #[test]
    fn the_entry_opens_the_popup_and_waits_for_the_answer() {
        let (mut app, _, mut commands) = connected();
        drain(&mut commands);
        app.perform(Action::Devices(Click::AddDevice));
        let asked = support_asked(&mut commands).expect("the server is not asked");
        assert!(matches!(shown_step(&app), Step::Asking));
        app.on_matrix(support(asked, GrantSupport::NotOffered));
        assert!(matches!(
            shown_step(&app),
            Step::Refused(Refusal::NotOffered)
        ));
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn a_device_is_added_step_by_step() {
        let (mut app, mut terminal, mut commands, request) = making();
        // What belongs to another exchange is dropped.
        app.on_matrix(step(request + 1, GrantStep::Scanned));
        assert!(matches!(shown_step(&app), Step::Making));

        app.on_matrix(step(request, GrantStep::Code(data(SHORT))));
        let text = screen(&mut app, &mut terminal);
        // The words around a code are cut at the width beside it.
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        for part in ["of your own", "in your", "Esc cancel"] {
            assert!(words.contains(part), "{part} not in\n{text}");
        }

        app.on_matrix(step(request, GrantStep::Scanned));
        // Letters do not go in, and no third digit.
        type_text(&mut app, "a4x");
        app.on_event(key(KeyCode::Enter));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Type both digits"), "{text}");
        assert!(drain(&mut commands).is_empty());
        type_text(&mut app, "29");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Devices(DevicesCmd::GrantDigits { request: of, digits: 42 })]
                if *of == request
        ));
        // Once: a second Enter sends nothing.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());

        app.on_matrix(approve(request));
        let text = screen(&mut app, &mut terminal);
        assert!(
            text.contains("https://account.example.org/link?code=ABCD-EFGH"),
            "{text}"
        );
        assert!(!text.contains("came from the new device"), "{text}");
        // Nothing opens by itself, nor by an Enter meant for the digits.
        assert!(app.take_os_requests().is_empty());
        app.on_event(key(KeyCode::Enter));
        assert!(app.take_os_requests().is_empty());
        arm(&mut app);
        app.on_event(key(KeyCode::Char('o')));
        assert!(matches!(
            app.take_os_requests().as_slice(),
            [OsRequest::Open(url)] if url == "https://account.example.org/link?code=ABCD-EFGH"
        ));
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(
            app.pending_copy.take().as_deref().map(String::as_str),
            Some("https://account.example.org/link?code=ABCD-EFGH")
        );
        assert!(drain(&mut commands).is_empty());

        app.on_matrix(step(request, GrantStep::Keys));
        app.on_matrix(step(request, GrantStep::Done));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("logged in and verified"), "{text}");
        assert_eq!(app.devices.grant, None);
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(in_list(&app));
        // It is over: there is nothing to stop.
        app.on_tick();
        assert_eq!(cancelled(&mut commands), None);
    }

    #[test]
    fn an_address_that_is_not_at_the_login_server_comes_with_a_warning() {
        let (mut app, mut terminal, _commands, request) = making();
        app.on_matrix(step(
            request,
            GrantStep::Approve {
                address: "https://login.example.net/device".into(),
                at_login_server: false,
            },
        ));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("came from the new device"), "{text}");
    }

    /// The address is the new device's, which could make it so long that the warning
    /// about it does not fit any more.
    #[test]
    fn an_endless_address_hides_neither_the_warning_nor_the_way_out() {
        let (mut app, mut terminal, _commands, request) = making();
        let address = format!("https://login.example.net/{}", "a/".repeat(1000));
        app.on_matrix(step(
            request,
            GrantStep::Approve {
                address: address.clone(),
                at_login_server: false,
            },
        ));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("https://login.example.net/a/a/"), "{text}");
        assert!(said(&text).contains("came from the new device"), "{text}");
        find(&text, "Open in browser");
        find(&text, "Cancel");
        // Whole where it goes.
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(
            app.pending_copy.take().as_deref().map(String::as_str),
            Some(address.as_str())
        );
    }

    #[test]
    fn esc_ends_it_at_every_step_and_says_what_an_approval_still_does() {
        let before: [fn(u64) -> Option<MatrixEvent>; 3] = [
            |_| None,
            |request| Some(step(request, GrantStep::Code(data(SHORT)))),
            |request| Some(step(request, GrantStep::Scanned)),
        ];
        for news in before {
            let (mut app, _, mut commands, request) = making();
            if let Some(news) = news(request) {
                app.on_matrix(news);
            }
            app.on_event(key(KeyCode::Esc));
            assert_eq!(cancelled(&mut commands), Some(request));
            assert!(in_list(&app));
        }
        for news in [approve as fn(u64) -> MatrixEvent, |request| {
            step(request, GrantStep::Keys)
        }] {
            let (mut app, mut terminal, mut commands, request) = making();
            app.on_matrix(approve(request));
            app.on_matrix(news(request));
            app.on_event(key(KeyCode::Esc));
            assert_eq!(cancelled(&mut commands), Some(request));
            let text = screen(&mut app, &mut terminal);
            assert!(text.contains("may still get in"), "{text}");
            assert!(text.contains("sign it out"), "{text}");
            app.on_event(key(KeyCode::Esc));
            assert!(in_list(&app));
        }
    }

    #[test]
    fn an_end_without_a_device_has_its_words_and_a_new_code_as_the_way_on() {
        for (end, words) in [
            (GrantEnd::Expired, "The code has expired"),
            (GrantEnd::WrongDigits, "Somebody else may have scanned"),
            (GrantEnd::TooManyRequests, "Wait a minute"),
        ] {
            let (mut app, mut terminal, mut commands, request) = making();
            app.on_matrix(step(request, GrantStep::Code(data(SHORT))));
            app.on_matrix(step(request, GrantStep::Ended(end)));
            let text = screen(&mut app, &mut terminal);
            assert!(said(&text).contains(words), "{words} not in\n{text}");
            assert!(text.contains("No device was added"), "{text}");
            assert!(!text.contains("may still get in"), "{text}");
            arm(&mut app);
            let (col, row) = find(&text, "New code");
            app.on_event(click(col, row));
            let again = started(&mut commands);
            assert_ne!(again, request);
            // The old one's news comes too late.
            app.on_matrix(step(request, GrantStep::Scanned));
            assert!(matches!(shown_step(&app), Step::Making));
        }
        // It ended while the login could be approved: what the app says is not both.
        for (end, open) in [
            (GrantEnd::Unreachable, true),
            (GrantEnd::TooManyRequests, true),
            (GrantEnd::Failed, true),
            (GrantEnd::NotApproved, false),
        ] {
            let (mut app, mut terminal, _commands, request) = making();
            app.on_matrix(approve(request));
            app.on_matrix(step(request, GrantStep::Ended(end)));
            let text = screen(&mut app, &mut terminal);
            assert_eq!(text.contains("may still get in"), open, "{text}");
            assert_eq!(text.contains("No device was added"), !open, "{text}");
        }
        // No new code where that would end the same way.
        let (mut app, mut terminal, mut commands, request) = making();
        app.on_matrix(step(request, GrantStep::Ended(GrantEnd::NoKeys)));
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("New code"), "{text}");
        arm(&mut app);
        app.on_event(key(KeyCode::Char('n')));
        assert!(drain(&mut commands).is_empty());
    }

    #[test]
    fn only_the_user_ends_it_not_a_stray_click_or_a_notification() {
        let (mut app, mut terminal, mut commands, request) = making();
        app.on_matrix(step(request, GrantStep::Scanned));
        screen(&mut app, &mut terminal);
        assert_eq!(app.hits.at(0, 0), Some(HitId::Backdrop));
        app.on_event(click(0, 0));
        app.on_notice_click("!room:example.org", None);
        assert!(matches!(shown_step(&app), Step::Digits(_)));
        app.on_tick();
        assert_eq!(cancelled(&mut commands), None);
        // But a popup that is gone for whatever reason takes the exchange with it.
        app.modal = None;
        app.on_tick();
        assert!(
            drain(&mut commands)
                .iter()
                .any(|command| matches!(command, MatrixCmd::Devices(DevicesCmd::GrantCancel { request: of }) if *of == request))
        );
        assert_eq!(app.devices.grant, None);
        // The device was faster: said, wherever the user is by now.
        app.on_matrix(step(request, GrantStep::Done));
        assert!(toast(&app).contains("logged in"), "{}", toast(&app));
    }

    #[test]
    fn a_new_worker_knows_nothing_of_it_and_the_popup_says_so() {
        let (mut app, _, _commands, request) = making();
        app.on_matrix(step(request, GrantStep::Scanned));
        app.clear_in_flight_for_restart();
        assert!(matches!(
            shown_step(&app),
            Step::Ended(GrantEnd::Unreachable)
        ));
        assert_eq!(app.devices.grant, None);
        // The question to the server was lost as well: asked again, not waited for.
        let (mut app, _, _commands) = connected();
        app.perform(Action::Devices(Click::AddDevice));
        app.clear_in_flight_for_restart();
        assert!(matches!(shown_step(&app), Step::Refused(Refusal::Unknown)));
        assert_eq!(app.devices.grant_asked, None);
    }

    #[test]
    fn a_code_too_long_to_show_ends_it() {
        let (mut app, _, mut commands, request) = making();
        app.on_matrix(step(request, GrantStep::Code(data(4000))));
        assert!(matches!(shown_step(&app), Step::Ended(GrantEnd::Failed)));
        assert_eq!(cancelled(&mut commands), Some(request));
    }

    /// Every step at 80x24: all of its words, its buttons and the way out.
    #[test]
    fn every_step_fits_a_small_window() {
        let ends = [
            GrantEnd::Expired,
            GrantEnd::WrongDigits,
            GrantEnd::NoKeys,
            GrantEnd::NotOffered,
            GrantEnd::NeedsBrowserLogin,
            GrantEnd::BadAddress,
            GrantEnd::CancelledThere,
            GrantEnd::NotApproved,
            GrantEnd::NotListed,
            GrantEnd::NoCommonWay,
            GrantEnd::Unreachable,
            GrantEnd::TooManyRequests,
            GrantEnd::Failed,
        ];
        let refusals = [
            Refusal::VerifyFirst,
            Refusal::KeysMissing,
            Refusal::OwnKeysGone,
            Refusal::NeedsBrowserLogin,
            Refusal::NotOffered,
            Refusal::Unknown,
        ];
        let long = format!("https://account.example.org/{}", "device/".repeat(18));
        let steps = [
            Step::Asking,
            Step::Making,
            Step::Code(Modules::new(&data(SHORT).0).unwrap()),
            Step::Code(Modules::new(&data(LONG).0).unwrap()),
            Step::Approve {
                address: long,
                at_login_server: false,
                focus: 0,
                opened: true,
            },
            Step::Keys,
            Step::Done,
            Step::Left,
        ]
        .into_iter()
        .chain(refusals.map(Step::Refused))
        .chain(ends.map(Step::Ended));
        let (mut app, mut terminal, _commands, _) = opened();
        for shown in steps {
            app.show_grant(Grant {
                approvable: true,
                ..Grant::new(Some(1), shown)
            });
            let name = format!("{:?}", app.grant());
            let text = screen(&mut app, &mut terminal);
            // (Where words had to go, the last line shown ends so.)
            let cut = text.lines().any(|line| {
                let line: String = line.chars().skip(7).take(68).collect();
                let line = line.trim();
                line.ends_with('…')
                    && !["Asking", "Approved.", "Waiting"]
                        .iter()
                        .any(|start| line.starts_with(start))
            });
            assert!(!cut, "{name} is cut:\n{text}");
            assert!(
                app.hits
                    .last_rect_of(HitId::Do(Action::Devices(Click::Cancel)))
                    .is_some_and(|rect| rect.width > 4 && rect.bottom() <= 24),
                "{name}: no way back\n{text}"
            );
            assert!(
                app.hits.last_rect_of(HitId::PopupEscape).is_some(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_pasted_code_keeps_its_digits_only() {
        let (mut app, _, mut commands, request) = making();
        app.on_matrix(step(request, GrantStep::Scanned));
        app.on_event(crate::input::InputEvent::Paste(" 0 7\n".into()));
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(
            drain(&mut commands).as_slice(),
            [MatrixCmd::Devices(DevicesCmd::GrantDigits {
                digits: 7,
                ..
            })]
        ));
    }

    #[test]
    fn the_code_the_digits_and_the_address_stay_out_of_the_debug_output() {
        let (mut app, _, _commands, request) = making();
        app.on_matrix(step(
            request,
            GrantStep::Code(CodeData(b"privatecode".to_vec())),
        ));
        let mut text = format!("{app:?}{:?}", app.modal);
        app.on_matrix(step(request, GrantStep::Scanned));
        type_text(&mut app, "73");
        text.push_str(&format!("{app:?}{:?}", app.modal));
        app.on_matrix(approve(request));
        text.push_str(&format!("{app:?}{:?}", app.modal));
        for private in [
            "privatecode",
            "[112, 114",
            "true, false, true",
            "account.example",
            "ABCD",
        ] {
            assert!(!text.contains(private), "{private} in {text}");
        }
        // As a number of its own: a moment in time can have these digits in it.
        let mut numbers = text.split(|c: char| !c.is_ascii_digit());
        assert!(numbers.all(|number| number != "73"), "73 in {text}");
        assert!(text.contains("approve"), "{text}");
    }
}
