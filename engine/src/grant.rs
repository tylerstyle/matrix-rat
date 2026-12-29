//! Adding a device with a QR code: what the popup knows at each step, its words, and the
//! code as the modules (the small squares) it is drawn from.

use qrcode::bits::Bits;
use qrcode::{EcLevel, QrCode, Version};

use crate::lineedit::{EditOutcome, LineEdit};
use crate::matrix::{GrantEnd, GrantSupport};
use crate::time::Instant;

/// The light border a QR code is read by, in modules: what the standard asks for.
pub const QUIET: u16 = 4;
/// The least of it that phones still read by, for a small window.
pub const QUIET_MIN: u16 = 2;

/// The largest code that is drawn. The data is some 110 to 190 bytes long (version 6 to
/// 8); nothing on a screen of text has room for more than this.
const VERSION_MAX: i16 = 14;

/// A QR code, module by module.
#[derive(Clone, PartialEq, Eq)]
pub struct Modules {
    side: u16,
    dark: Vec<bool>,
}

/// Whoever has the code can start a login: not for a log.
impl std::fmt::Debug for Modules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Modules({} a side)", self.side)
    }
}

impl Modules {
    /// The smallest code that holds `data`, with the least error correction: it is read
    /// off a clean screen, and every module less makes it easier to show and to scan.
    /// `None` if the data is too long to be shown.
    pub fn new(data: &[u8]) -> Option<Self> {
        (1..=VERSION_MAX).find_map(|version| {
            // One segment of bytes, although digits and capitals could be packed
            // tighter: apps that log in this way read the raw bytes of the first
            // segment, and would lose the rest.
            let mut bits = Bits::new(Version::Normal(version));
            bits.push_byte_data(data).ok()?;
            bits.push_terminator(EcLevel::L).ok()?;
            let code = QrCode::with_bits(bits, EcLevel::L).ok()?;
            Some(Self {
                side: u16::try_from(code.width()).ok()?,
                dark: code
                    .to_colors()
                    .into_iter()
                    .map(|color| color == qrcode::Color::Dark)
                    .collect(),
            })
        })
    }

    /// Modules a side, without the light border.
    pub fn side(&self) -> u16 {
        self.side
    }

    /// Whether the module at `x`, `y` is dark; everything around the code is light.
    pub fn is_dark(&self, x: i32, y: i32) -> bool {
        let side = i32::from(self.side);
        if !(0..side).contains(&x) || !(0..side).contains(&y) {
            return false;
        }
        self.dark
            .get((y * side + x) as usize)
            .copied()
            .unwrap_or(false)
    }
}

/// Why no device can be added now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// This device is not verified.
    VerifyFirst,
    /// It is, but not all of the account's signing keys came to it.
    KeysMissing,
    /// The server does not have this device's own keys: nobody can encrypt for it.
    OwnKeysGone,
    NeedsBrowserLogin,
    NotOffered,
    /// The server could not be asked: worth another try.
    Unknown,
}

impl Refusal {
    /// What the servers said, if it is a no.
    pub fn of(support: GrantSupport) -> Option<Self> {
        match support {
            GrantSupport::Offered => None,
            GrantSupport::NeedsBrowserLogin => Some(Self::NeedsBrowserLogin),
            GrantSupport::NotOffered => Some(Self::NotOffered),
            GrantSupport::Unknown => Some(Self::Unknown),
        }
    }

    /// Next to the greyed button and entry.
    pub fn hint(self) -> &'static str {
        match self {
            Self::VerifyFirst => "verify this device first",
            Self::KeysMissing => "this device lacks your signing keys",
            Self::OwnKeysGone => "others cannot encrypt for this device",
            Self::NeedsBrowserLogin => "needs a login by the browser",
            Self::NotOffered => "this server does not offer it",
            Self::Unknown => "the server could not be asked; try again",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::VerifyFirst => {
                "A new device gets its keys from this one, and this device does not have \
                 them yet. Verify this device first: Settings → Encryption."
            }
            Self::KeysMissing => {
                "A new device gets your account's keys from this one, and this device does \
                 not have all of them. Get them first, by verifying again or with the \
                 recovery key: Settings → Encryption."
            }
            Self::OwnKeysGone => {
                "Others cannot encrypt for this device, so it cannot vouch for a new one. \
                 Settings → Encryption says more."
            }
            Self::NeedsBrowserLogin => {
                "This server lets a session add a device only if it logged in by the \
                 browser, and this one logged in with a password. Log the new device in by \
                 hand, or log out here and choose the login by the browser."
            }
            Self::NotOffered => {
                "This server does not offer logging in with a QR code. Log the new device \
                 in by hand, and verify it from the list of sessions."
            }
            Self::Unknown => {
                "The server could not be asked whether it offers logging in with a QR code."
            }
        }
    }

    /// Whether asking again may give another answer.
    pub fn may_change(self) -> bool {
        self == Self::Unknown
    }
}

/// Why it ended without a new device. What became of the device: [`end_outcome`].
pub fn end_words(end: GrantEnd) -> &'static str {
    match end {
        GrantEnd::Expired => "The code has expired: a server keeps it for a few minutes only.",
        GrantEnd::WrongDigits => {
            "Those were not the digits of the device that scanned the code, so this was \
             stopped. Somebody else may have scanned your code. If \
             you only mistyped, start again with a new code."
        }
        GrantEnd::NoKeys => Refusal::KeysMissing.words(),
        GrantEnd::NotOffered => Refusal::NotOffered.words(),
        GrantEnd::NeedsBrowserLogin => Refusal::NeedsBrowserLogin.words(),
        GrantEnd::BadAddress => {
            "The address for approving the login is not a safe one (https), so it was not \
             opened. If this happens again, tell who runs the server."
        }
        GrantEnd::CancelledThere => "The other device stopped the login.",
        GrantEnd::NotApproved => {
            "The login was not approved: it was refused on the approval page, or approved \
             too late."
        }
        GrantEnd::NotListed => {
            "The other device said it was logged in, but the server does not list it, so it \
             got no keys. Look for it in the list of sessions."
        }
        GrantEnd::NoCommonWay => {
            "The other device cannot log in this way: its app and matrix-rat do not agree \
             on how. An update of that app may help."
        }
        GrantEnd::Unreachable => "The server could not be reached, or did not answer in time.",
        GrantEnd::TooManyRequests => {
            "The server takes only so many requests a minute, and waiting for the other \
             device used them up. Wait a minute, have that device ready to scan, then make \
             a new code."
        }
        GrantEnd::Failed => "That did not work.",
    }
}

/// What the popup adds to [`end_words`]: whether a device was added, as far as this one
/// knows. With `approvable`, the login could be approved before it ended.
pub fn end_outcome(end: GrantEnd, approvable: bool) -> Option<&'static str> {
    match end {
        // Said by the words themselves, or nothing was begun.
        GrantEnd::NotListed
        | GrantEnd::NoKeys
        | GrantEnd::NotOffered
        | GrantEnd::NeedsBrowserLogin => None,
        // The new device itself was told so.
        GrantEnd::NotApproved => Some(NO_DEVICE),
        GrantEnd::Expired
        | GrantEnd::WrongDigits
        | GrantEnd::BadAddress
        | GrantEnd::CancelledThere
        | GrantEnd::NoCommonWay
        | GrantEnd::Unreachable
        | GrantEnd::TooManyRequests
        | GrantEnd::Failed => Some(if approvable {
            MAY_STILL_COME
        } else {
            NO_DEVICE
        }),
    }
}

pub(crate) const NO_DEVICE: &str = "No device was added.";

/// Said where the login may have been approved before it ended.
pub const MAY_STILL_COME: &str = "If you approved the login in the browser already, the new \
     device may still get in, without your keys. It then stands in the list of sessions, where \
     you can sign it out.";

/// Whether "new code" is a way on from `end`.
pub fn may_try_again(end: GrantEnd) -> bool {
    !matches!(
        end,
        GrantEnd::NoKeys | GrantEnd::NotOffered | GrantEnd::NeedsBrowserLogin
    )
}

/// The two digits the other device shows, as they are typed.
#[derive(Clone)]
pub struct Digits {
    pub field: LineEdit,
    /// They are with the worker, which waits for the other device.
    pub sent: bool,
    pub error: Option<&'static str>,
}

impl Digits {
    pub const COUNT: usize = 2;

    pub(crate) fn new() -> Self {
        Self {
            // Its `Debug` tells how many bytes it holds, and nothing of them.
            field: LineEdit::new(),
            sent: false,
            error: None,
        }
    }

    /// Changes the field with `edit`; only digits stay, and no more than two.
    pub fn edit(&mut self, edit: impl FnOnce(&mut LineEdit) -> EditOutcome) -> EditOutcome {
        let outcome = edit(&mut self.field);
        if outcome.changed() {
            self.changed();
        }
        outcome
    }

    /// Another text is in the field: only digits stay, and no more than two.
    pub fn changed(&mut self) {
        self.error = None;
        let kept: String = self
            .field
            .as_str()
            .chars()
            .filter(char::is_ascii_digit)
            .take(Self::COUNT)
            .collect();
        if kept != self.field.as_str() {
            self.field.set(kept);
        }
    }

    /// The number typed, once both digits are there.
    pub fn number(&self) -> Option<u8> {
        let typed = self.field.as_str();
        (typed.len() == Self::COUNT)
            .then(|| typed.parse().ok())
            .flatten()
    }

    /// "Send": the number, on its way to the worker from here on. If it cannot be sent
    /// (now), why stands beside the field.
    pub fn send(&mut self, connected: bool) -> Option<u8> {
        if self.sent {
            return None;
        }
        let Some(number) = self.number() else {
            self.error = Some("Type both digits the other device shows.");
            return None;
        };
        if !connected {
            self.error = Some("Not connected; try again once reconnected.");
            return None;
        }
        self.sent = true;
        self.field.clear();
        Some(number)
    }
}

/// The step the popup shows.
#[derive(Clone)]
pub enum Step {
    /// Asking whether the server offers it: goes on by itself when it does.
    Asking,
    Refused(Refusal),
    /// The server is asked for a code.
    Making,
    Code(Modules),
    Digits(Digits),
    Approve {
        address: String,
        at_login_server: bool,
        /// The button with the keyboard focus.
        focus: usize,
        opened: bool,
    },
    /// The new device gets the keys.
    Keys,
    Done,
    Ended(GrantEnd),
    /// The user left it after the login could be approved.
    Left,
}

/// Adding a device, from the question to the server to the new device.
#[derive(Clone)]
pub struct Grant {
    /// The request the worker is busy with: the question what the server offers, or the
    /// exchange itself.
    pub request: Option<u64>,
    pub step: Step,
    /// The login could be approved from here on: an end does not undo that.
    pub approvable: bool,
    /// When this step began: its buttons take Enter only after
    /// [`crate::verify::GUARD`], so that an Enter meant for the step before does not
    /// open a browser or make a new code.
    pub since: Instant,
}

/// Never prints the code, the digits or the address.
impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let step = match &self.step {
            Step::Asking => "asking",
            Step::Refused(_) => "refused",
            Step::Making => "making",
            Step::Code(_) => "code",
            Step::Digits(_) => "digits",
            Step::Approve { .. } => "approve",
            Step::Keys => "keys",
            Step::Done => "done",
            Step::Ended(_) => "ended",
            Step::Left => "left",
        };
        f.debug_struct("Grant")
            .field("request", &self.request)
            .field("step", &step)
            .field("approvable", &self.approvable)
            .finish_non_exhaustive()
    }
}

impl Grant {
    pub fn new(request: Option<u64>, step: Step) -> Self {
        Self {
            request,
            step,
            approvable: false,
            since: Instant::now(),
        }
    }

    /// Goes to `step`.
    pub fn go(&mut self, step: Step) {
        self.step = step;
        self.since = Instant::now();
    }

    /// Goes to the step in which the digits are typed.
    pub fn ask_digits(&mut self) {
        self.go(Step::Digits(Digits::new()));
    }

    /// The exchange with the other device is under way: only Esc or its button ends it,
    /// not a tap beside the popup or a click on a notification.
    pub fn running(&self) -> bool {
        match self.step {
            Step::Making | Step::Code(_) | Step::Digits(_) | Step::Approve { .. } | Step::Keys => {
                true
            }
            Step::Asking | Step::Refused(_) | Step::Done | Step::Ended(_) | Step::Left => false,
        }
    }

    /// The buttons take Enter.
    pub fn armed(&self) -> bool {
        self.since.elapsed() >= crate::verify::GUARD
    }

    /// The field for the digits, while it takes them.
    pub fn digits_mut(&mut self) -> Option<&mut Digits> {
        if let Step::Digits(digits) = &mut self.step
            && !digits.sent
        {
            Some(digits)
        } else {
            None
        }
    }

    /// [`Self::digits_mut`], to read.
    pub fn digits(&self) -> Option<&Digits> {
        if let Step::Digits(digits) = &self.step
            && !digits.sent
        {
            Some(digits)
        } else {
            None
        }
    }
}
