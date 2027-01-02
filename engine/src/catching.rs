//! Catching messages while the account is logged out, as the key backup popup shows it:
//! what the switch says, why it is greyed, and the pages behind it. The work is the
//! worker's (`matrix::dehydrated`).

use crate::devices::{Click, Tone};
use crate::lineedit::LineEdit;
use crate::matrix::{Catching, DeviceTrust, RecoveryKey, RecoveryStatus, Security};
use crate::time::Instant;

/// What the page for the recovery key says when the last one was another.
pub const NOT_THE_KEY: &str = "That is not your recovery key. Nothing was changed.";

/// Why it cannot be turned on from here right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatchRefusal {
    /// The server's answer has not come yet, or none came.
    Unknown,
    /// The same, and nothing reaches the server now.
    Unreached,
    Unsupported,
    /// The account has no recovery key, which would open it again.
    NotSetUp,
    /// This device still needs the recovery key. Entering it also takes up what was
    /// caught, if it is on.
    NeedsKey,
    Unverified,
    /// This device lacks the account's signing keys.
    MissingKeys,
    /// It, or a recovery key, is under way.
    Busy,
}

impl CatchRefusal {
    /// In a few words: next to the greyed switch.
    pub fn short(self) -> &'static str {
        match self {
            Self::Unknown => "status not known yet",
            Self::Unreached => crate::logsafe::NOT_REACHED,
            Self::Unsupported => "your homeserver does not support it",
            Self::NotSetUp => "set up recovery first",
            Self::NeedsKey => "enter your recovery key first",
            Self::Unverified => "this device is not verified",
            Self::MissingKeys => "this device lacks signing keys",
            Self::Busy => "under way",
        }
    }

    /// Whole: what the user is told on trying.
    pub fn long(self) -> &'static str {
        match self {
            Self::Unknown => {
                "Not known yet, try again shortly: your homeserver has not said whether it \
                 catches messages for you."
            }
            Self::Unreached => crate::not_yet::UNREACHED,
            Self::Unsupported => {
                "Your homeserver cannot catch messages while you are logged out: it does not \
                 support dehydrated devices (MSC3814)."
            }
            Self::NotSetUp => {
                "Set up recovery first: what is caught while you are logged out opens with \
                 your recovery key."
            }
            Self::NeedsKey => "Enter your recovery key on this device first.",
            Self::Unverified => {
                "This device is not verified. Verify it with another of your devices first \
                 (Settings → Encryption)."
            }
            Self::MissingKeys => {
                "This device does not hold your account's signing keys, so it cannot turn this \
                 on. Verify it again with another of your devices, or enter your recovery key."
            }
            Self::Busy => "That is under way already.",
        }
    }
}

/// Why catching messages cannot be turned on from here, if it cannot. Where it is on, its
/// page opens in any case: turning it off needs nothing but the account.
pub fn catch_refusal(
    security: Option<Security>,
    catching: Option<Catching>,
) -> Option<CatchRefusal> {
    match catching {
        Some(Catching::On { .. }) => return None,
        Some(Catching::Unsupported) => return Some(CatchRefusal::Unsupported),
        None | Some(Catching::Unknown | Catching::Unreached | Catching::Off) => {}
    }
    let Some(security) = security else {
        return Some(CatchRefusal::Unknown);
    };
    match security.recovery {
        RecoveryStatus::Unknown => return Some(CatchRefusal::Unknown),
        RecoveryStatus::NotSetUp => return Some(CatchRefusal::NotSetUp),
        RecoveryStatus::NeedsKey => return Some(CatchRefusal::NeedsKey),
        RecoveryStatus::Ready => {}
    }
    if security.device != DeviceTrust::Verified {
        return Some(CatchRefusal::Unverified);
    }
    if !security.signing_keys {
        return Some(CatchRefusal::MissingKeys);
    }
    matches!(catching, Some(Catching::Unknown | Catching::Unreached))
        .then_some(CatchRefusal::Unknown)
}

/// The label of the switch among the popup's buttons.
pub fn catch_label(catching: Option<Catching>) -> &'static str {
    match catching {
        Some(Catching::On { .. }) => " Catch messages: on… ",
        Some(Catching::Off) => " Catch messages: off… ",
        None | Some(Catching::Unknown | Catching::Unreached | Catching::Unsupported) => {
            " Catch messages… "
        }
    }
}

/// What the popup says about it: the state as it is on the server, and what to do about
/// what is wrong with it. Nothing until the server has answered. On the switch's own page
/// (`own_page`) in fewer words: its title and its buttons say the rest. `unreached`: nothing
/// reaches the server now, which it takes to turn it on.
pub fn catch_lines(
    security: Option<Security>,
    catching: Option<Catching>,
    unreached: bool,
    own_page: bool,
) -> Vec<(Tone, String)> {
    let (failing, enter) = if own_page {
        ("It is on for your account, but", "Enter it once more.")
    } else {
        (
            "Catching messages while logged out is on for your account, but",
            "Enter it once more under “Catch messages”.",
        )
    };
    let Some(catching) = catching else {
        return Vec::new();
    };
    match catching {
        Catching::Unknown | Catching::Unreached => vec![(
            Tone::Plain,
            "Could not ask your homeserver whether messages are caught while you are logged \
             out."
                .to_owned(),
        )],
        Catching::Unsupported => vec![(
            Tone::Plain,
            "Messages are not caught while you are logged out: your homeserver does not \
             support it."
                .to_owned(),
        )],
        Catching::Off => {
            let why = catch_refusal(security, Some(catching))
                .or(unreached.then_some(CatchRefusal::Unreached));
            let why = match why {
                Some(why) => format!(" ({})", why.short()),
                None => String::new(),
            };
            vec![(
                Tone::Plain,
                format!(
                    "Messages sent while no device of yours is logged in cannot be read later. \
                     “Catch messages” changes that{why}."
                ),
            )]
        }
        Catching::On {
            stored,
            key,
            current,
            unfinished,
        } => {
            let mut lines = Vec::new();
            if !current {
                lines.push((
                    Tone::Warn,
                    format!(
                        "{failing} your recovery key does not open it: a new one was made. \
                         {enter}"
                    ),
                ));
            } else if !key && !stored {
                lines.push((
                    Tone::Warn,
                    format!(
                        "{failing} nothing is caught now: the place for them is missing on the \
                         server, and this device needs your recovery key to make one."
                    ),
                ));
                return lines;
            } else if !key {
                lines.push((
                    Tone::Warn,
                    format!(
                        "{failing} this device needs your recovery key to fetch what waits \
                         there and to go on with it."
                    ),
                ));
            }
            if !stored {
                lines.push((
                    Tone::Warn,
                    format!(
                        "{failing} the place for them is missing on the server: nothing is \
                         caught now."
                    ),
                ));
            } else if unfinished {
                lines.push((
                    Tone::Warn,
                    "Not everything that was caught while you were logged out could be \
                     fetched. It still waits on the server, and is tried again by itself."
                        .to_owned(),
                ));
            }
            if lines.is_empty() {
                lines.push((
                    Tone::Good,
                    "Messages sent while no device of yours is logged in are caught: your \
                     recovery key opens them after the next login."
                        .to_owned(),
                ));
            }
            lines
        }
    }
}

/// How far fetching what was caught has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fetched {
    pub events: usize,
    pub keys: usize,
}

impl Fetched {
    pub fn line(self) -> String {
        if self.events == 0 {
            return "Fetching messages from while you were logged out…".to_owned();
        }
        format!(
            "Fetching messages from while you were logged out… {} looked through, {} message \
             {} so far.",
            self.events,
            self.keys,
            if self.keys == 1 { "key" } else { "keys" }
        )
    }
}

// ----- the pages behind the switch ----------------------------------------------------

#[derive(Clone)]
pub enum CatchStep {
    /// Opened before the server has said how it stands: the page for it follows.
    Asking,
    /// The recovery key is asked for: to turn it on, or (`go_on`) to go on on this device
    /// with what is on already.
    Key {
        field: LineEdit,
        rejected: bool,
        go_on: bool,
    },
    /// The recovery key was just made and is at hand: turned on without typing it.
    Offer {
        key: RecoveryKey,
    },
    /// It is on: what can be done about it.
    On(Catching),
    /// Turn it off? `loses`: what waits there now cannot be fetched from here.
    TurnOff {
        loses: bool,
    },
    /// What waits there does not open with any key here: replace it? The recovery key
    /// came back with the question, so that a yes needs no typing.
    Loses {
        key: RecoveryKey,
    },
    Failed(String),
}

#[derive(Clone)]
pub struct CatchForm {
    pub step: CatchStep,
    /// The button with the focus, in the order drawn.
    pub focus: usize,
    /// The request under way.
    pub request: Option<u64>,
    /// The buttons count from this moment on: a key pressed for what was there before must
    /// not answer the question that took its place.
    pub armed_at: Option<Instant>,
}

impl CatchForm {
    fn new(step: CatchStep) -> Self {
        Self {
            step,
            focus: 0,
            request: None,
            armed_at: None,
        }
    }

    /// The page behind the switch for the state `catching`.
    pub fn open(catching: Option<Catching>) -> Self {
        Self::new(match catching {
            None => CatchStep::Asking,
            Some(on @ Catching::On { .. }) => CatchStep::On(on),
            Some(
                Catching::Unknown | Catching::Unreached | Catching::Unsupported | Catching::Off,
            ) => CatchStep::key(false),
        })
    }

    /// Right after `key` was made and said to be saved.
    pub fn offer(key: RecoveryKey) -> Self {
        let mut form = Self::new(CatchStep::Offer { key });
        // "I've saved it" was pressed a moment ago, in the same place.
        form.rearm();
        // Not on by an Enter too many.
        form.focus = 1;
        form
    }

    /// Another page, or other buttons: a moment before they count.
    pub fn show(&mut self, step: CatchStep) {
        // What cannot be undone is not the button an Enter falls on.
        self.focus = usize::from(matches!(
            step,
            CatchStep::TurnOff { .. } | CatchStep::Loses { .. }
        ));
        self.step = step;
        self.request = None;
        self.rearm();
    }

    fn rearm(&mut self) {
        self.armed_at = Some(Instant::now() + crate::verify::GUARD);
    }

    /// The buttons count (the guard time is over).
    pub fn armed(&self) -> bool {
        self.armed_at.is_none_or(|at| Instant::now() >= at)
    }

    /// The recovery key is being typed.
    pub fn typing(&self) -> bool {
        self.request.is_none() && matches!(self.step, CatchStep::Key { .. })
    }

    pub fn field(&self) -> Option<&LineEdit> {
        match &self.step {
            CatchStep::Key { field, .. } if self.request.is_none() => Some(field),
            CatchStep::Asking
            | CatchStep::Key { .. }
            | CatchStep::Offer { .. }
            | CatchStep::On(_)
            | CatchStep::TurnOff { .. }
            | CatchStep::Loses { .. }
            | CatchStep::Failed(_) => None,
        }
    }

    /// The field while it takes what is typed.
    pub fn field_mut(&mut self) -> Option<&mut LineEdit> {
        match &mut self.step {
            CatchStep::Key { field, .. } if self.request.is_none() => Some(field),
            CatchStep::Asking
            | CatchStep::Key { .. }
            | CatchStep::Offer { .. }
            | CatchStep::On(_)
            | CatchStep::TurnOff { .. }
            | CatchStep::Loses { .. }
            | CatchStep::Failed(_) => None,
        }
    }

    /// Something was typed: what was said of the last key goes.
    pub fn typed(&mut self) {
        if let CatchStep::Key { rejected, .. } = &mut self.step {
            *rejected = false;
        }
    }

    /// The buttons of this page, in order, with what each does: none while a request is
    /// under way.
    pub fn buttons(&self) -> Vec<(&'static str, Click)> {
        if self.request.is_some() {
            return Vec::new();
        }
        let back = (" Back ", Click::Cancel);
        match &self.step {
            CatchStep::Asking | CatchStep::Failed(_) => vec![back],
            CatchStep::Key { go_on, .. } => vec![
                (if *go_on { " Go on " } else { " Turn on " }, Click::Confirm),
                (" Cancel ", Click::Cancel),
            ],
            CatchStep::Offer { .. } => {
                vec![(" Turn on ", Click::Confirm), (" Not now ", Click::Cancel)]
            }
            CatchStep::On(catching) => {
                let mut buttons = Vec::new();
                match on_needs(*catching) {
                    Some(Need::Key) => buttons.push((" Enter recovery key ", Click::RecoveryKey)),
                    Some(Need::Again) => buttons.push((" Try again ", Click::Confirm)),
                    None => {}
                }
                buttons.push((" Turn off… ", Click::CatchOff));
                buttons.push(back);
                buttons
            }
            CatchStep::TurnOff { .. } => {
                vec![(" Turn off ", Click::Confirm), (" Cancel ", Click::Cancel)]
            }
            CatchStep::Loses { .. } => {
                vec![
                    (" Start anew ", Click::Confirm),
                    (" Cancel ", Click::Cancel),
                ]
            }
        }
    }

    /// The control the focus is on, if there is one.
    pub fn focused(&self) -> Option<Click> {
        let buttons = self.buttons();
        buttons
            .get(self.focus.min(buttons.len().saturating_sub(1)))
            .map(|(_, click)| *click)
    }

    pub fn step_focus(&mut self, delta: isize) {
        let count = self.buttons().len().max(1) as isize;
        self.focus = (self.focus as isize + delta).rem_euclid(count) as usize;
    }
}

impl CatchStep {
    pub fn key(go_on: bool) -> Self {
        Self::Key {
            field: LineEdit::secret(),
            rejected: false,
            go_on,
        }
    }
}

/// What it needs where it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The recovery key, on this device.
    Key,
    /// Another try with the key that is here.
    Again,
}

pub fn on_needs(catching: Catching) -> Option<Need> {
    match catching {
        Catching::On { key: false, .. } | Catching::On { current: false, .. } => Some(Need::Key),
        Catching::On { stored: false, .. }
        | Catching::On {
            unfinished: true, ..
        } => Some(Need::Again),
        Catching::On { .. }
        | Catching::Unknown
        | Catching::Unreached
        | Catching::Unsupported
        | Catching::Off => None,
    }
}

/// Neither a recovery key nor what is typed.
impl std::fmt::Debug for CatchForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let step = match &self.step {
            CatchStep::Asking => "Asking",
            CatchStep::Key { .. } => "Key",
            CatchStep::Offer { .. } => "Offer",
            CatchStep::On(_) => "On",
            CatchStep::TurnOff { .. } => "TurnOff",
            CatchStep::Loses { .. } => "Loses",
            CatchStep::Failed(_) => "Failed",
        };
        f.debug_struct("CatchForm")
            .field("step", &step)
            .field("busy", &self.request.is_some())
            .finish_non_exhaustive()
    }
}
