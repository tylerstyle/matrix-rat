//! The app's side of catching messages while the account is logged out: the switch in the
//! key backup popup, the pages behind it, and the news of messages being fetched.

use super::App;
use crate::catching::{CatchForm, CatchRefusal, CatchStep, Fetched, Need, catch_refusal, on_needs};
use crate::devices::{Click, KeysStage};
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{
    CatchCmd, CatchOutcome, Catching, DevicesCmd, Fetching, MatrixCmd, RecoveryKey,
};
use crate::modal::Modal;
use crate::ui::hit::InputTarget;

impl App {
    /// Why catching messages cannot be turned on from here right now, if it cannot.
    pub(crate) fn catch_refusal(&self) -> Option<CatchRefusal> {
        if self.devices.recovery_request.is_some()
            || self.devices.pending_key.is_some()
            || self.devices.catch_request.is_some()
        {
            return Some(CatchRefusal::Busy);
        }
        // The worker may know that the server is gone before the sync has noticed.
        let unreached =
            self.connection_lost() || self.devices.catching == Some(Catching::Unreached);
        // Where it is on, its page shows how it stands.
        let on = matches!(self.devices.catching, Some(Catching::On { .. }));
        match catch_refusal(self.verify.security, self.devices.catching) {
            // (Also where it was off when the server was last asked: it takes the server to turn
            // it on.)
            Some(CatchRefusal::Unknown) | None if unreached && !on => Some(CatchRefusal::Unreached),
            why => why,
        }
    }

    /// Why, for a place from which the server is asked how it stands: only what this device knows
    /// by itself, and that the server cannot be reached now.
    pub(crate) fn catch_refusal_from_afar(&self) -> Option<CatchRefusal> {
        let why = self.catch_refusal();
        // (The popup keeps asking while it is open, and what it has is the answer. What it had when
        // it closed is not: it is asked again as it opens.)
        let open = matches!(self.modal, Some(Modal::Keys(_)));
        if self.connection_lost() {
            // Also where it was on then.
            return why.or((!open).then_some(CatchRefusal::Unreached));
        }
        let answered = self.devices.catching.is_some() && open;
        let asks = self.verify.security.is_some() && !answered;
        why.filter(|why| !(asks && matches!(why, CatchRefusal::Unknown | CatchRefusal::Unreached)))
    }

    fn catch_form(&mut self) -> Option<&mut CatchForm> {
        match &mut self.modal {
            Some(Modal::Keys(popup)) => match &mut popup.stage {
                KeysStage::Catch(form) => Some(form),
                KeysStage::Status
                | KeysStage::Export(_)
                | KeysStage::Import(_)
                | KeysStage::SetUp(_)
                | KeysStage::Key(_) => None,
            },
            _ => None,
        }
    }

    /// The switch on the status page: the page behind it, or why not.
    pub(super) fn catch_open(&mut self) {
        if let Some(why) = self.catch_refusal_from_afar() {
            self.show_toast(why.long());
            return;
        }
        let form = CatchForm::open(self.devices.catching);
        if let Some(Modal::Keys(popup)) = &mut self.modal {
            popup.stage = KeysStage::Catch(form);
        }
    }

    /// "I've saved it" was said of a recovery key: while it is at hand, turning this on
    /// takes no typing. Only where it is known to be off and could be turned on.
    pub(super) fn catch_offer(&self) -> bool {
        self.devices.catching == Some(Catching::Off) && self.catch_refusal().is_none()
    }

    /// A control of the pages behind the switch.
    pub(super) fn catch_click(&mut self, click: Click) {
        let Some(form) = self.catch_form() else {
            return;
        };
        if click == Click::Cancel {
            self.catch_back();
            return;
        }
        if !form.armed() || form.request.is_some() {
            return;
        }
        match (&mut form.step, click) {
            (CatchStep::Key { field, .. }, Click::Confirm) => {
                if field.as_str().trim().is_empty() {
                    return;
                }
                if !self.catch_may_send() {
                    return;
                }
                let Some(CatchStep::Key { field, .. }) =
                    self.catch_form().map(|form| &mut form.step)
                else {
                    return;
                };
                // Not kept in the form once it is on its way.
                let key = RecoveryKey::typed(&field.take_secret());
                self.catch_send(CatchCmd::On {
                    key,
                    may_lose: false,
                });
            }
            (CatchStep::Offer { key }, Click::Confirm) => {
                let key = key.clone();
                self.catch_send(CatchCmd::On {
                    key,
                    may_lose: false,
                });
            }
            (CatchStep::Loses { key }, Click::Confirm) => {
                let key = key.clone();
                self.catch_send(CatchCmd::On {
                    key,
                    may_lose: true,
                });
            }
            (CatchStep::On(state), Click::Confirm) if on_needs(*state) == Some(Need::Again) => {
                self.catch_send(CatchCmd::Again);
            }
            (CatchStep::On(state), Click::RecoveryKey) if on_needs(*state) == Some(Need::Key) => {
                // Taking it up makes a stored device, which only a device that signs can.
                match catch_refusal(self.verify.security, Some(Catching::Off)) {
                    Some(why) => self.show_toast(why.long()),
                    None => {
                        if let Some(form) = self.catch_form() {
                            form.show(CatchStep::key(true));
                            form.armed_at = None;
                        }
                    }
                }
            }
            (CatchStep::On(state), Click::CatchOff) => {
                let loses = matches!(
                    state,
                    Catching::On {
                        stored: true,
                        key: false,
                        ..
                    }
                );
                form.show(CatchStep::TurnOff { loses });
            }
            (CatchStep::TurnOff { .. }, Click::Confirm) => self.catch_send(CatchCmd::Off),
            _ => {}
        }
    }

    /// Whether the worker can be asked now; says why not.
    fn catch_may_send(&mut self) -> bool {
        if self.devices.catch_request.is_some() || self.devices.recovery_request.is_some() {
            self.show_toast(CatchRefusal::Busy.long());
            return false;
        }
        if !self.worker_live() {
            self.show_toast(self.offline_or_demo_notice());
            return false;
        }
        true
    }

    fn catch_send(&mut self, command: CatchCmd) {
        if !self.catch_may_send() {
            return;
        }
        let request = self.devices.next_request + 1;
        let Some(form) = self.catch_form() else {
            return;
        };
        form.request = Some(request);
        form.focus = 0;
        self.devices.next_request = request;
        self.devices.catch_request = Some(request);
        self.devices.catch_again = matches!(command, CatchCmd::Again);
        self.send_matrix(MatrixCmd::Devices(DevicesCmd::Catch { request, command }));
    }

    /// Cancel, Esc: back to the status page. A request under way goes on, and says how it
    /// went in a toast.
    fn catch_back(&mut self) {
        let Some(form) = self.catch_form() else {
            return;
        };
        // From the question to what it was asked on.
        if form.request.is_none()
            && matches!(form.step, CatchStep::TurnOff { .. })
            && let Some(on @ Catching::On { .. }) = self.devices.catching
        {
            if let Some(form) = self.catch_form() {
                form.show(CatchStep::On(on));
            }
            return;
        }
        if let Some(Modal::Keys(popup)) = &mut self.modal {
            popup.stage = KeysStage::Status;
        }
    }

    /// Keys on the pages behind the switch.
    pub(super) fn on_catch_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(form) = self.catch_form() else {
            return;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        let click = match code {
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
            // "I've saved it" was pressed a moment ago: a second Enter is no answer to a
            // question nobody has read yet.
            KeyCode::Enter if matches!(form.step, CatchStep::Offer { .. }) && !form.armed() => None,
            KeyCode::Enter => form.focused(),
            _ => None,
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }

    // ----- worker events --------------------------------------------------------------

    /// How it stands on the server now. A page that shows it follows.
    pub(super) fn on_catching(&mut self, state: Catching) {
        self.devices.catching = Some(state);
        let refusal = self.catch_refusal();
        let Some(form) = self.catch_form() else {
            return;
        };
        if form.request.is_some() {
            return;
        }
        match &form.step {
            CatchStep::Asking => match refusal {
                Some(why) => {
                    if let Some(Modal::Keys(popup)) = &mut self.modal {
                        popup.stage = KeysStage::Status;
                    }
                    self.show_toast(why.long());
                }
                None => {
                    let step = CatchForm::open(Some(state)).step;
                    form.show(step);
                }
            },
            CatchStep::On(before) if *before != state => match state {
                Catching::On { .. } => form.show(CatchStep::On(state)),
                // Turned off elsewhere, or not to be asked now: the status page says so.
                Catching::Off | Catching::Unknown | Catching::Unreached | Catching::Unsupported => {
                    if let Some(Modal::Keys(popup)) = &mut self.modal {
                        popup.stage = KeysStage::Status;
                    }
                }
            },
            CatchStep::On(_)
            | CatchStep::Key { .. }
            | CatchStep::Offer { .. }
            | CatchStep::TurnOff { .. }
            | CatchStep::Loses { .. }
            | CatchStep::Failed(_) => {}
        }
    }

    pub(super) fn on_catch(&mut self, request: u64, outcome: CatchOutcome) {
        // Not the one under way (of a session that ended, say).
        if self.devices.catch_request != Some(request) {
            return;
        }
        self.devices.catch_request = None;
        let again = std::mem::take(&mut self.devices.catch_again);
        let (step, gone): (Option<CatchStep>, Option<String>) = match outcome {
            // What a second try fetched is told by its own news.
            CatchOutcome::On if again => (None, None),
            CatchOutcome::On => (
                None,
                Some(
                    "On: messages sent while no device of yours is logged in are caught from \
                     now on."
                        .to_owned(),
                ),
            ),
            CatchOutcome::Off => (
                None,
                Some(
                    "Off: messages sent while no device of yours is logged in are not caught \
                     any more."
                        .to_owned(),
                ),
            ),
            CatchOutcome::Loses(key) => (
                Some(CatchStep::Loses { key }),
                Some(
                    "Catching messages was not turned on: it needs an answer from you. Start \
                     it again from Key backup and recovery."
                        .to_owned(),
                ),
            ),
            CatchOutcome::WrongKey => (
                Some(CatchStep::Key {
                    field: crate::lineedit::LineEdit::secret(),
                    rejected: true,
                    go_on: matches!(self.devices.catching, Some(Catching::On { .. })),
                }),
                Some(
                    "That was not your recovery key. Catching messages was not turned on."
                        .to_owned(),
                ),
            ),
            CatchOutcome::Failed(error) => (Some(CatchStep::Failed(error.clone())), Some(error)),
        };
        let waiting = self
            .catch_form()
            .filter(|form| form.request == Some(request));
        match (waiting, step) {
            (Some(form), Some(step)) => {
                let typing = matches!(step, CatchStep::Key { .. });
                form.show(step);
                // A field takes an Enter only once something is typed.
                if typing {
                    form.armed_at = None;
                }
            }
            (waiting, _) => {
                if waiting.is_some()
                    && let Some(Modal::Keys(popup)) = &mut self.modal
                {
                    popup.stage = KeysStage::Status;
                }
                if let Some(text) = gone {
                    self.show_toast(text);
                }
            }
        }
    }

    pub(super) fn on_fetching(&mut self, news: Fetching) {
        match news {
            Fetching::Running { events, keys } => {
                self.devices.fetching = Some(Fetched { events, keys });
            }
            Fetching::Done { keys } => {
                self.devices.fetching = None;
                // Asked for by hand, no news is an answer too.
                if keys > 0 {
                    self.show_toast(format!(
                        "Messages from while you were logged out are here: {keys} message {} \
                         fetched.",
                        if keys == 1 { "key" } else { "keys" }
                    ));
                } else if self.devices.catch_request.is_some() && self.devices.catch_again {
                    self.show_toast("Nothing new was waiting for you.");
                }
            }
            Fetching::Failed(why) => {
                self.devices.fetching = None;
                // The page that waits for it says so itself.
                if let Some(why) = why
                    && self.devices.catch_request.is_none()
                {
                    self.show_toast(format!(
                        "Not all messages from while you were logged out could be fetched: \
                         {why}. They still wait on the server: Key backup and recovery, Catch \
                         messages, tries again."
                    ));
                }
            }
        }
    }
}
