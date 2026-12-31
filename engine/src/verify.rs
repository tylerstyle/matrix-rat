//! What the UI knows about encryption: this device's status, a running device
//! verification, and the state of the popup that shows it.

use std::time::Duration;

use crate::devices::Tone;
use crate::lineedit::LineEdit;
use crate::matrix::{
    BackupStatus, DeviceTrust, Identity, OwnKeys, RecoveryStatus, SET_UP_ELSEWHERE, Security,
    THIS_DEVICE_FIRST, VerifyStage, VerifyUpdate,
};
use crate::time::Instant;

/// After the popup's buttons appear or change, clicks and Enter are ignored this long,
/// so that a key or click meant for what was there before cannot answer what is there
/// now (a "Cancel" click landing on "They match" as the comparison appears).
pub const GUARD: Duration = Duration::from_millis(700);

/// A verification request that arrives while the user types waits until they have
/// paused this long, instead of taking over the keyboard mid-sentence.
pub const TYPING_PAUSE: Duration = Duration::from_secs(2);

/// A verification request is over this long after it came, also for the other side.
pub const REQUEST_LASTS: Duration = Duration::from_secs(10 * 60);

/// After this device's verification ends, its other device sends the signing keys it
/// lacks; that normally takes seconds. Only when they have not come this long after
/// does the app say they are missing.
pub const KEYS_GRACE: Duration = Duration::from_secs(30);

/// What stands in place of the emoji to compare where the window has no room for all of them.
pub const TOO_SMALL: &str = "The window is too small to show all seven emoji. Make it larger to \
                             compare them, or cancel.";

#[derive(Debug, Default)]
pub struct VerifyState {
    /// `None` until the worker reports (and always in demo mode).
    pub security: Option<Security>,
    /// The latest news of the running (or just finished) verification.
    pub flow: Option<VerifyUpdate>,
    /// A verification the user cancelled; its remaining updates are not shown.
    pub dismissed: Option<u64>,
    /// The newest verification seen. Updates of older ones are late and dropped.
    pub newest: u64,
    /// Waiting for the outcome of setting up cross-signing.
    pub setting_up: bool,
    /// When the user last pressed a key anywhere in the app.
    pub last_key: Option<Instant>,
    /// A request came in while something was typed; its popup opens once nothing is.
    pub deferred: bool,
    /// The verification that ended without the other device's signature on this one, which the
    /// user was told. What still becomes of it shows in its window; without one, the status of
    /// the device says it.
    pub unsigned: Option<u64>,
    /// When the first news of `flow` came.
    pub came_at: Option<Instant>,
    /// When a verification of this device last reached Done. A new one of this device clears
    /// it. Until [`KEYS_GRACE`] after it, missing signing keys are not mentioned.
    pub done_at: Option<Instant>,
    /// The screen was redrawn once for the end of that grace time.
    pub keys_warned: bool,
}

/// How this device stands with its account and for others: what is worst about it, which is what
/// has to be done first. Whatever says so, or takes a device that is fine, asks for this and not
/// for the parts it is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The server does not have this device's own keys: nobody can encrypt for it, nor check
    /// what it signs.
    OwnKeysGone,
    /// The account has no cross-signing identity.
    NotSetUp,
    /// The account's identity is another one than this device had verified.
    Replaced,
    Unverified,
    /// It is verified, but lacks the signing keys.
    KeysMissing,
    Verified,
    /// Not known yet.
    Checking,
}

impl Security {
    pub fn standing(&self) -> Standing {
        match (self.identity, self.device) {
            _ if self.own_keys.missing() => Standing::OwnKeysGone,
            (Identity::Missing, _) => Standing::NotSetUp,
            _ if self.replaced => Standing::Replaced,
            _ if keys_missing(self) => Standing::KeysMissing,
            (_, DeviceTrust::Verified) => Standing::Verified,
            (Identity::Present, DeviceTrust::Unverified) => Standing::Unverified,
            _ => Standing::Checking,
        }
    }
}

/// Why this device cannot verify another person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeopleRefusal {
    /// Others cannot encrypt for this device, nor check what it signs.
    OwnKeysGone,
    /// The account has no cross-signing identity.
    NotSetUp,
    /// This device is not verified itself.
    Unverified,
    /// It lacks the signing keys.
    KeysMissing,
}

impl PeopleRefusal {
    /// What to do first, for the one line there is under a greyed action: what it is comes
    /// before where, for a narrow window.
    pub fn short(self) -> &'static str {
        match self {
            Self::OwnKeysGone => "Others cannot encrypt for this device (Settings → Encryption).",
            Self::NotSetUp => "Set up encryption (Settings → Encryption) first.",
            Self::Unverified => "Verify this device (Settings → Encryption) first.",
            Self::KeysMissing => "Get your signing keys (Settings → Encryption) first.",
        }
    }

    /// Why, and what to do.
    pub fn long(self) -> &'static str {
        match self {
            Self::OwnKeysGone => {
                "Others cannot encrypt for this device, so it cannot verify other people. \
                 Settings → Encryption says more."
            }
            Self::NotSetUp => {
                "Your account has no keys to verify others with. Set up encryption first \
                 (Settings → Encryption)."
            }
            Self::Unverified => THIS_DEVICE_FIRST,
            Self::KeysMissing => {
                "This device lacks your signing keys, so it cannot verify other people yet. Get \
                 them first (Settings → Encryption)."
            }
        }
    }
}

/// Someone asks to verify the user, on a device that is not verified itself. What matters comes
/// first: a narrow window does not show all of it.
pub fn asked_unverified(who: &str) -> String {
    format!(
        "This device is not verified, and {who} asks to verify you. Answer on a verified \
         device, or verify this one and let them ask again."
    )
}

/// The same on a device that lacks the signing keys.
pub fn asked_without_keys(who: &str) -> String {
    format!(
        "This device lacks your signing keys, and {who} asks to verify you. Answer on a device \
         that has them, or get them (Settings → Encryption) and let them ask again."
    )
}

/// What the status line suggests, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    /// A verification is waiting for the user, behind another popup.
    Pending {
        requested: bool,
    },
    /// The server does not have this device's own keys.
    OwnKeysGone,
    Unverified,
    /// The account's identity is another one than this device had verified.
    Replaced,
    /// This device is verified but lacks the signing keys.
    KeysMissing,
    /// The account has no cross-signing identity yet.
    NotSetUp,
}

impl VerifyState {
    /// The running verification, if it is not over yet.
    pub fn active(&self) -> Option<&VerifyUpdate> {
        self.flow.as_ref().filter(|f| !f.stage.is_final())
    }

    pub fn hint(&self, popup_open: bool, now: Instant) -> Option<Hint> {
        if let Some(flow) = self.active()
            && !popup_open
        {
            return Some(Hint::Pending {
                requested: flow.stage == VerifyStage::Requested,
            });
        }
        match self.security?.standing() {
            Standing::OwnKeysGone => Some(Hint::OwnKeysGone),
            Standing::NotSetUp => Some(Hint::NotSetUp),
            Standing::Replaced => Some(Hint::Replaced),
            Standing::Unverified => Some(Hint::Unverified),
            Standing::KeysMissing => self.keys_missing(now).then_some(Hint::KeysMissing),
            Standing::Verified | Standing::Checking => None,
        }
    }

    /// A request that nobody has answered here is over by now, whether or not the worker has
    /// said so.
    pub fn ran_out(&self, now: Instant) -> bool {
        self.flow
            .as_ref()
            .is_some_and(|flow| flow.stage == VerifyStage::Requested)
            && self
                .came_at
                .is_some_and(|came| now.saturating_duration_since(came) >= REQUEST_LASTS)
    }

    /// Why this device cannot verify another person now. Only what is known: nothing while the
    /// status is still loading, or while the signing keys may still come.
    pub fn people_refusal(&self, now: Instant) -> Option<PeopleRefusal> {
        match self.security?.standing() {
            Standing::OwnKeysGone => Some(PeopleRefusal::OwnKeysGone),
            Standing::NotSetUp => Some(PeopleRefusal::NotSetUp),
            // (The identity that this device had verified is not the account's any more.)
            Standing::Replaced | Standing::Unverified => Some(PeopleRefusal::Unverified),
            Standing::KeysMissing if self.keys_may_come(now) => None,
            Standing::KeysMissing => Some(PeopleRefusal::KeysMissing),
            Standing::Verified | Standing::Checking => None,
        }
    }

    /// The verification that runs is with another person, and this device cannot verify them:
    /// why.
    pub fn person_refused(&self, now: Instant) -> Option<PeopleRefusal> {
        self.active().filter(|flow| !flow.own)?;
        self.people_refusal(now)
    }

    /// Someone asks, and that was not answered here yet.
    pub fn requested(&self) -> bool {
        self.active()
            .is_some_and(|flow| flow.stage == VerifyStage::Requested)
    }

    /// Another person asks, and this device cannot answer that.
    pub fn request_refused(&self, now: Instant) -> Option<PeopleRefusal> {
        self.active()
            .filter(|flow| flow.stage == VerifyStage::Requested)?;
        self.person_refused(now)
    }

    /// This device was verified less than [`KEYS_GRACE`] ago.
    fn keys_may_come(&self, now: Instant) -> bool {
        self.done_at
            .is_some_and(|at| now.saturating_duration_since(at) < KEYS_GRACE)
    }

    /// This device lacks the signing keys, and it is time to say so: no verification
    /// runs, and the last one of this device ended more than [`KEYS_GRACE`] ago.
    pub fn keys_missing(&self, now: Instant) -> bool {
        self.security.as_ref().is_some_and(keys_missing)
            && self.active().is_none()
            && !self.keys_may_come(now)
    }

    /// The finished verification of this device is on screen (or would be), and the
    /// signing keys have not come after all: its Done screen says so and offers the
    /// ways out. Only from the tick that noticed ([`keys_warned`](Self::keys_warned)),
    /// which also starts the buttons' guard time again.
    pub fn keys_warning(&self, now: Instant) -> bool {
        self.flow
            .as_ref()
            .is_some_and(|f| f.stage == VerifyStage::Done && f.own && f.this_device)
            && self.keys_warned
            && self.keys_missing(now)
    }

    /// The user is typing (pressed a key a moment ago).
    pub fn typing(&self) -> bool {
        self.last_key.is_some_and(|at| at.elapsed() < TYPING_PAUSE)
    }
}

/// This device is unverified, and nothing can change that from here: no other device
/// can vouch for it and there is no recovery key to enter.
pub fn stuck(security: &Security) -> bool {
    security.identity == Identity::Present
        && security.device == DeviceTrust::Unverified
        && !security.other_devices
        && security.recovery != RecoveryStatus::NeedsKey
}

/// This device is verified, but it did not get the signing keys (for example when the
/// other device went offline or never sends them), so it cannot verify others.
pub fn keys_missing(security: &Security) -> bool {
    security.identity == Identity::Present
        && security.device == DeviceTrust::Verified
        && !security.signing_keys
}

/// The ways out of [`keys_missing`] that this device offers: verifying again with
/// another device, and the recovery key. Close comes last.
fn fix_buttons(security: &Security) -> &'static [Button] {
    use Button as B;
    match (
        security.other_devices,
        security.recovery == RecoveryStatus::NeedsKey,
    ) {
        (true, true) => &[B::VerifyAgain, B::RecoveryKey, B::Close],
        (true, false) => &[B::VerifyAgain, B::Close],
        (false, true) => &[B::RecoveryKey, B::Close],
        (false, false) => &[B::Close],
    }
}

/// What the popup says of an identity of the user's own account that is not the one this
/// device had verified ([`Security::replaced`]). What it can mean at worst, and what to do then,
/// comes before the way on for somebody who did it: a low window shows only the beginning.
/// `buttons`: the ones shown with it.
pub fn replaced(buttons: &[Button]) -> [&'static str; 3] {
    [
        "Your account has another encryption identity than the one this device had verified.",
        "If you neither reset it nor set up encryption in another app, someone else may have \
         access to your account. First look at your sessions (Settings → Sessions) and change \
         your password.",
        match (
            buttons.contains(&Button::VerifyAgain),
            buttons.contains(&Button::RecoveryKey),
        ) {
            (true, true) => {
                "If it was you, verify this device again: with a device that is verified, or \
                 with your new recovery key. After that, verify again the people you had \
                 verified."
            }
            (true, false) => {
                "If it was you, verify this device again, with a device that is verified. \
                 After that, verify again the people you had verified."
            }
            (false, true) => {
                "If it was you, verify this device again: enter your new recovery key. After \
                 that, verify again the people you had verified."
            }
            (false, false) => {
                "If it was you, verify this device again: start a verification of this session \
                 on the device where you did that. After that, verify again the people you had \
                 verified."
            }
        },
    ]
}

/// The same for a request of another device that comes meanwhile.
pub const REPLACED_ASKED: &str = "Your account's encryption identity was replaced since this \
                                  device verified it. Accept only if that was you.";

/// What to say when a comparison between two of the user's devices verified nothing
/// ([`VerifyStage::Unconfirmed`]): the headline and what to do. There are harmless reasons
/// for it (the other device is not verified itself, or the encryption was reset a moment
/// ago), and they all look the same from here: so nothing is said of an attack.
/// `buttons`: the ones shown with it.
pub fn unconfirmed(flow: &VerifyUpdate, buttons: &[Button]) -> (String, String) {
    let peer = &flow.peer;
    if !flow.this_device {
        return (
            format!("Your device “{peer}” is not verified."),
            "The emoji matched, but this device does not know the other one by the same keys \
             any more: it was signed out, or its keys are new. Verify it again."
                .to_owned(),
        );
    }
    let way = match (
        buttons.contains(&Button::VerifyAgain),
        buttons.contains(&Button::RecoveryKey),
    ) {
        (true, true) => "Verify again with a device that is verified, or enter your recovery key.",
        (true, false) => "Verify again with a device that is verified.",
        (false, true) => "Enter your recovery key.",
        (false, false) => "Start a verification of this session on a device that is verified.",
    };
    (
        "The emoji matched, but that did not confirm your account's identity.".to_owned(),
        format!(
            "This happens when “{peer}” is not verified itself, or when your encryption was \
             reset a short time ago. {way}"
        ),
    )
}

/// What to say while the other device has not signed this one after a comparison that went well
/// ([`VerifyStage::Unsigned`]): the headline and what to do. `buttons`: the ones shown with it.
/// The minute is the SDK's (0.21): a comparison of which the other device hears nothing for
/// longer than that is over for it, and it signs nothing.
pub fn unsigned(flow: &VerifyUpdate, buttons: &[Button]) -> (String, String) {
    let peer = &flow.peer;
    let way = match (
        buttons.contains(&Button::VerifyAgain),
        buttons.contains(&Button::RecoveryKey),
    ) {
        (true, true) => "verify again, or enter your recovery key.",
        (true, false) => "verify again.",
        (false, true) => "enter your recovery key.",
        (false, false) => "start a verification of this session on that device.",
    };
    (
        format!("Not verified yet: your device “{peer}” has not confirmed this one."),
        format!(
            "The emoji matched. “{peer}” may have lost its connection just then: if it is back \
             within a minute, this can still turn into “verified” by itself. Otherwise, {way}"
        ),
    )
}

/// The same in one line, for when the popup is closed.
fn unconfirmed_note(flow: &VerifyUpdate) -> String {
    if flow.this_device {
        "The comparison did not confirm your account's identity".to_owned()
    } else {
        format!(
            "Your device “{}” is not verified: verify it again",
            flow.peer
        )
    }
}

/// What a verification that ended while its popup was closed leaves as a note; `None` while
/// it goes on.
pub fn end_note(flow: &VerifyUpdate) -> Option<String> {
    match &flow.stage {
        VerifyStage::Done if flow.this_device => {
            Some("Verified: this device is now trusted".to_owned())
        }
        VerifyStage::Done if flow.own => Some(format!("Verified your device “{}”", flow.peer)),
        VerifyStage::Done => Some(format!("Verified {}", flow.peer)),
        VerifyStage::Unsigned => Some(format!(
            "Not verified yet: “{}” has not confirmed this device",
            flow.peer
        )),
        VerifyStage::Unconfirmed => Some(unconfirmed_note(flow)),
        VerifyStage::Cancelled { reason } => Some(format!("Verification ended: {reason}")),
        VerifyStage::Requested
        | VerifyStage::Invited
        | VerifyStage::Waiting
        | VerifyStage::Ready
        | VerifyStage::Starting
        | VerifyStage::Compare { .. }
        | VerifyStage::Confirmed
        | VerifyStage::Saving => None,
    }
}

/// Said once the server has this device's keys again, which it had lost.
pub const KEYS_SENT_AGAIN: &str = "This device had been signed out, and others could not encrypt \
                                   for it. That is mended now. Messages sent meanwhile stay \
                                   unreadable here unless your key backup has their keys.";

/// Said when it does not take them again, or has others in their place. (A logout deletes the
/// keys that this device has: what is in no backup cannot be read after it.)
pub const KEYS_LOST: &str = "Others cannot encrypt for this device: your server does not give out \
                             its keys. Only a new login helps: Settings → Log out, then log in. \
                             Messages that are not in your key backup are lost with that, so have \
                             your recovery key ready first.";

/// What there is to say of keys that the server does not have, in the status popup.
pub fn missing_keys_note(security: &Security) -> Option<&'static str> {
    match security.own_keys {
        OwnKeys::There | OwnKeys::SentAgain => None,
        OwnKeys::Gone => Some(
            "Your server has lost this device's keys. matrix-rat sends them again, now or at its \
             next start. New messages can stay unreadable here until then.",
        ),
        OwnKeys::Lost => Some(KEYS_LOST),
    }
}

/// It is not known yet how this device stands, or whether the account has an identity: there
/// is nothing to ask of another device ("checking…" in the settings).
pub fn still_checking(security: &Security) -> bool {
    match security.identity {
        Identity::Missing => false,
        Identity::Present => security.device == DeviceTrust::Unknown,
        Identity::Unknown => security.device != DeviceTrust::Verified,
    }
}

/// What the settings menu shows on its encryption row, and how it is to be read, as
/// [`crate::devices::backup_setting`] says it of the key backup: a warning for what the user
/// has to do, plain for what is not known yet.
pub fn setting(security: Option<Security>) -> (&'static str, Tone) {
    let Some(security) = security else {
        return ("unknown", Tone::Plain);
    };
    match security.standing() {
        Standing::OwnKeysGone => (
            "others cannot encrypt for it, Enter for details",
            Tone::Warn,
        ),
        Standing::NotSetUp => ("not set up, Enter to set up", Tone::Warn),
        Standing::Replaced => ("your identity was replaced, Enter for details", Tone::Warn),
        Standing::KeysMissing => (
            "verified, but without the signing keys, Enter to fix",
            Tone::Warn,
        ),
        Standing::Verified => ("this device is verified", Tone::Good),
        Standing::Unverified if stuck(&security) => ("not verified, Enter for details", Tone::Warn),
        Standing::Unverified => ("not verified, Enter to verify", Tone::Warn),
        Standing::Checking => ("checking…", Tone::Plain),
    }
}

pub fn setting_text(security: Option<Security>) -> &'static str {
    setting(security).0
}

/// The encryption status as label and value rows, for the status popup (and settings).
pub fn describe(security: &Security) -> [(&'static str, &'static str); 4] {
    let own_keys_gone = security.standing() == Standing::OwnKeysGone;
    let device = match security.device {
        _ if own_keys_gone => "others cannot encrypt for it",
        DeviceTrust::Verified => "verified",
        DeviceTrust::Unverified => "not verified",
        DeviceTrust::Unknown => "checking…",
    };
    let identity = match security.identity {
        Identity::Present if security.replaced => "replaced since this device verified it",
        Identity::Present if own_keys_gone || security.device != DeviceTrust::Verified => "set up",
        Identity::Present if security.signing_keys => "set up, and this device can verify others",
        Identity::Present => "set up, but this device lacks the signing keys",
        Identity::Missing => "not set up",
        Identity::Unknown => "checking…",
    };
    let recovery = match security.recovery {
        RecoveryStatus::Ready => "set up",
        RecoveryStatus::NeedsKey => "set up, but this device needs the recovery key",
        RecoveryStatus::NotSetUp => "not set up",
        RecoveryStatus::Unknown => "checking…",
    };
    let backup = match security.backup {
        BackupStatus::Enabled => "on",
        BackupStatus::Enabling => "turning on…",
        BackupStatus::Downloading => "downloading keys…",
        BackupStatus::Disabling => "turning off…",
        BackupStatus::Inactive => "not in use on this device",
    };
    [
        ("This device", device),
        ("Cross-signing", identity),
        ("Recovery", recovery),
        ("Key backup", backup),
    ]
}

/// The controls of the verification popup. Keys and clicks both resolve to these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Accept,
    Decline,
    /// Begin the emoji comparison instead of waiting for the other side.
    Start,
    Match,
    Mismatch,
    Cancel,
    Close,
    /// Bring the popup back for a verification that waits behind another popup.
    Show,
    /// Create the account's cross-signing keys.
    SetUp,
    /// Open the account's web page, where that is approved.
    OpenPage,
    /// It was approved there: create them now.
    TryAgain,
    /// Send our unanswered request again.
    Retry,
    /// Verify this device once more, to get the signing keys it lacks.
    VerifyAgain,
    /// Enter the recovery key, for the same.
    RecoveryKey,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Self::Accept => " Accept ",
            Self::Decline => " Decline ",
            Self::Start => " Compare emoji ",
            Self::Match => " They match ",
            Self::Mismatch => " They don't match ",
            Self::Cancel => " Cancel ",
            Self::Close => " Close ",
            Self::Show => " Show ",
            Self::SetUp => " Set up ",
            Self::OpenPage => " Open in browser ",
            Self::TryAgain => " Try again ",
            Self::Retry => " Ask again ",
            Self::VerifyAgain => " Verify again ",
            Self::RecoveryKey => " Enter recovery key ",
        }
    }

    /// Says yes to something. Such a button never has the focus by default, so a
    /// stray Enter cannot choose it.
    pub fn affirmative(self) -> bool {
        matches!(
            self,
            Self::Accept
                | Self::Start
                | Self::Match
                | Self::SetUp
                | Self::OpenPage
                | Self::TryAgain
                | Self::Retry
                | Self::VerifyAgain
                | Self::RecoveryKey
        )
    }
}

/// Which of these things the popup shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    /// The running verification (`VerifyState::flow`).
    Flow,
    /// An offer to create the account's cross-signing keys.
    SetUp,
    /// The encryption status, when there is nothing to verify (or no way to).
    Status,
    /// This device is verified but lacks the signing keys: the ways to get them.
    KeysMissing,
    /// The account's identity is another one than this device had verified: what that
    /// means, before anything is verified.
    Replaced,
    /// In place of the offer to set encryption up, once another app has done it.
    SetUpElsewhere,
    /// In place of the question for the recovery key, once this device has its keys.
    KeysHere,
}

/// Said in place of the question for the recovery key, once this device has its keys.
pub const KEYS_HERE: &str = "This device has its keys now: no recovery key is needed.";

impl PopupKind {
    /// What stands where a field was, when there is nothing left to type in it.
    pub fn in_place_of_a_field(self) -> Option<&'static str> {
        match self {
            Self::SetUpElsewhere => Some(SET_UP_ELSEWHERE),
            Self::KeysHere => Some(KEYS_HERE),
            Self::Flow | Self::SetUp | Self::Status | Self::KeysMissing | Self::Replaced => None,
        }
    }
}

/// Where setting up cross-signing is approved.
#[derive(Clone, PartialEq, Eq)]
pub enum Approval {
    /// On this web page of the account.
    Page(String),
    /// The server names no page: another app has to do it.
    Nowhere,
}

#[derive(Clone)]
pub struct VerifyPopup {
    pub kind: PopupKind,
    /// The button with the keyboard focus; `None` (or one that is not shown) means
    /// the default, which is never an affirmative one.
    pub focus: Option<Button>,
    /// The password field has the focus (when it is shown).
    pub field_focused: bool,
    /// The account password, when the server asks for it to set up cross-signing.
    /// `Some` shows the (masked) field.
    pub password: Option<LineEdit>,
    /// Why the last password did not work.
    pub password_error: Option<&'static str>,
    /// Setting up cross-signing is not done with a password, but approved elsewhere.
    pub approval: Option<Approval>,
    /// Set by the last draw: every emoji (or digit) of the comparison is on screen.
    /// Until then "They match" is not offered.
    pub compare_shown: bool,
    /// When the buttons last appeared or changed, or something was typed that no field here
    /// takes; see [`GUARD`].
    pub armed_at: Instant,
    /// Close waits for the guard time, too: what is typed is meant for a field that is not
    /// here (any more).
    pub close_waits: bool,
    /// The first line of the words that is on screen.
    pub scroll: usize,
    /// The words stay at their end, where the message is, until the user scrolls them.
    pub at_the_end: bool,
    /// Set by the last draw: the last line that can be the first (0 where all of them fit),
    /// and how many are on screen.
    pub most: usize,
    pub page: usize,
}

/// Never prints the password.
impl std::fmt::Debug for VerifyPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifyPopup")
            .field("kind", &self.kind)
            .field("focus", &self.focus)
            .field("password_field", &self.password.is_some())
            .field("approval", &self.approval.is_some())
            .field("compare_shown", &self.compare_shown)
            .finish_non_exhaustive()
    }
}

impl VerifyPopup {
    fn new(kind: PopupKind) -> Self {
        Self {
            kind,
            focus: None,
            field_focused: false,
            password: None,
            password_error: None,
            approval: None,
            compare_shown: false,
            armed_at: Instant::now(),
            close_waits: kind.in_place_of_a_field().is_some(),
            scroll: 0,
            at_the_end: false,
            most: 0,
            page: 0,
        }
    }

    pub fn flow() -> Self {
        Self::new(PopupKind::Flow)
    }

    pub fn set_up() -> Self {
        Self::new(PopupKind::SetUp)
    }

    pub fn status() -> Self {
        Self::new(PopupKind::Status)
    }

    pub fn keys_missing() -> Self {
        Self::new(PopupKind::KeysMissing)
    }

    pub fn replaced() -> Self {
        Self::new(PopupKind::Replaced)
    }

    pub fn set_up_elsewhere() -> Self {
        Self::new(PopupKind::SetUpElsewhere)
    }

    pub fn keys_here() -> Self {
        Self::new(PopupKind::KeysHere)
    }

    /// Something was typed that no field here takes: it was meant for what was there before this
    /// popup, and so is the Enter after it. The buttons count after a moment without it.
    pub fn still_typed(&mut self) {
        self.armed_at = Instant::now();
        self.close_waits = true;
    }

    /// Whether `button` counts now, clicked or chosen with Enter. (Close does at once, but for
    /// [`Self::close_waits`].)
    pub fn takes(&self, button: Button) -> bool {
        self.armed() || button == Button::Close && !self.close_waits
    }

    /// The buttons changed: start the guard time again and forget the focus. The words are
    /// others, too: they begin at the top.
    pub fn rearm(&mut self) {
        self.armed_at = Instant::now();
        self.close_waits = self.kind.in_place_of_a_field().is_some();
        self.focus = None;
        self.scroll = 0;
        self.at_the_end = false;
    }

    /// Says why the password was not taken. That comes last among the words, so they show their
    /// end where not all of them fit, or as much of it as there is room for from its beginning
    /// on. They keep to it: how many fit is only known when they are drawn, and changes when a
    /// phone's keyboard opens for the field.
    pub fn say_why_not(&mut self, reason: &'static str) {
        self.password_error = Some(reason);
        self.at_the_end = true;
    }

    /// Moves the words, where they do not fit.
    pub fn scroll_by(&mut self, lines: isize) {
        let to = self.scroll.saturating_add_signed(lines).min(self.most);
        if to != self.scroll {
            self.at_the_end = false;
        }
        self.scroll = to;
    }

    /// Clicks and Enter count (the guard time is over).
    pub fn armed(&self) -> bool {
        self.armed_at.elapsed() >= GUARD
    }

    /// The buttons shown right now, in order.
    pub fn buttons(&self, state: &VerifyState) -> &'static [Button] {
        use Button as B;
        match self.kind {
            PopupKind::SetUp if state.setting_up => &[],
            PopupKind::SetUp => match self.approval {
                None => &[B::SetUp, B::Close],
                Some(Approval::Page(_)) => &[B::OpenPage, B::TryAgain, B::Close],
                Some(Approval::Nowhere) => &[B::Close],
            },
            PopupKind::Status | PopupKind::SetUpElsewhere | PopupKind::KeysHere => &[B::Close],
            PopupKind::KeysMissing | PopupKind::Replaced => {
                fix_buttons(&state.security.unwrap_or_default())
            }
            PopupKind::Flow if state.keys_warning(Instant::now()) => {
                fix_buttons(&state.security.unwrap_or_default())
            }
            PopupKind::Flow => match state.flow.as_ref().map(|f| &f.stage) {
                None => &[B::Close],
                Some(VerifyStage::Requested) if state.request_refused(Instant::now()).is_some() => {
                    &[B::Close]
                }
                Some(VerifyStage::Requested) => &[B::Accept, B::Decline],
                Some(VerifyStage::Ready) => &[B::Start, B::Cancel],
                // Only once the user can see everything there is to compare.
                Some(VerifyStage::Compare { .. }) if self.compare_shown => &[B::Match, B::Mismatch],
                Some(VerifyStage::Compare { .. }) => &[B::Cancel],
                Some(VerifyStage::Waiting) => &[B::Retry, B::Cancel],
                Some(VerifyStage::Invited | VerifyStage::Starting | VerifyStage::Confirmed) => {
                    &[B::Cancel]
                }
                // This device is where it was: the ways to verify it.
                Some(VerifyStage::Unsigned) => fix_buttons(&state.security.unwrap_or_default()),
                Some(VerifyStage::Unconfirmed)
                    if state.flow.as_ref().is_some_and(|flow| flow.this_device) =>
                {
                    fix_buttons(&state.security.unwrap_or_default())
                }
                Some(VerifyStage::Unconfirmed) => &[B::Close],
                // It goes on without the popup.
                Some(VerifyStage::Saving | VerifyStage::Done | VerifyStage::Cancelled { .. }) => {
                    &[B::Close]
                }
            },
        }
    }

    /// The password field is shown and can take the focus.
    pub fn has_field(&self, state: &VerifyState) -> bool {
        // (What is approved elsewhere is not typed here.)
        let asked = self.password.is_some() && self.approval.is_none();
        self.kind == PopupKind::SetUp && asked && !state.setting_up
    }

    /// What Esc does: cancel or close, whichever fits. (A request that was not answered here is
    /// only closed: to decline it would end it for the user's other devices, too.)
    pub fn escape(&self, state: &VerifyState) -> Button {
        match (self.kind, state.active().map(|f| &f.stage)) {
            (PopupKind::Flow, Some(VerifyStage::Requested | VerifyStage::Saving)) => Button::Close,
            (PopupKind::Flow, Some(_)) => Button::Cancel,
            _ => Button::Close,
        }
    }

    /// The button Enter would press: the chosen one if it is shown, else the first
    /// one that does not say yes. `None` while the password field has the focus.
    pub fn focused(&self, state: &VerifyState) -> Option<Button> {
        if self.field_focused && self.has_field(state) {
            return None;
        }
        let buttons = self.buttons(state);
        match self.focus {
            Some(button) if buttons.contains(&button) => Some(button),
            _ => buttons.iter().copied().find(|b| !b.affirmative()),
        }
    }

    /// Moves the keyboard focus through the field (if shown) and the buttons,
    /// wrapping around.
    pub fn step(&mut self, state: &VerifyState, delta: isize) {
        let mut slots: Vec<Option<Button>> = Vec::new();
        if self.has_field(state) {
            slots.push(None);
        }
        slots.extend(self.buttons(state).iter().map(|b| Some(*b)));
        if slots.is_empty() {
            return;
        }
        let current = if self.field_focused && self.has_field(state) {
            None
        } else {
            self.focused(state)
        };
        let at = slots.iter().position(|s| *s == current).unwrap_or(0) as isize;
        let next = slots[(at + delta).rem_euclid(slots.len() as isize) as usize];
        self.field_focused = next.is_none();
        if next.is_some() {
            self.focus = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(stage: VerifyStage) -> VerifyState {
        VerifyState {
            flow: Some(VerifyUpdate {
                flow: 1,
                peer: "phone".into(),
                own: true,
                one_device: false,
                this_device: true,
                peer_verified: true,
                stage,
            }),
            ..VerifyState::default()
        }
    }

    #[test]
    fn buttons_follow_the_stage_and_default_to_no() {
        let mut popup = VerifyPopup::flow();
        let state = flow(VerifyStage::Requested);
        assert_eq!(popup.buttons(&state), [Button::Accept, Button::Decline]);
        assert_eq!(popup.focused(&state), Some(Button::Decline));
        assert_eq!(popup.escape(&state), Button::Close);
        popup.step(&state, 1);
        assert_eq!(popup.focused(&state), Some(Button::Accept));

        let state = flow(VerifyStage::Compare {
            emoji: Vec::new(),
            decimals: (1, 2, 3),
        });
        // Nothing drawn yet: only cancelling is possible.
        let mut popup = VerifyPopup::flow();
        assert_eq!(popup.buttons(&state), [Button::Cancel]);
        popup.compare_shown = true;
        assert_eq!(popup.buttons(&state), [Button::Match, Button::Mismatch]);
        assert_eq!(popup.focused(&state), Some(Button::Mismatch));
        assert_eq!(popup.escape(&state), Button::Cancel);

        // Both have confirmed: there is nothing to cancel any more.
        let state = flow(VerifyStage::Saving);
        assert_eq!(popup.buttons(&state), [Button::Close]);
        assert_eq!(popup.escape(&state), Button::Close);

        let state = flow(VerifyStage::Cancelled {
            reason: "Timed out".into(),
        });
        assert_eq!(popup.buttons(&state), [Button::Close]);
        assert_eq!(popup.focused(&state), Some(Button::Close));
        assert_eq!(popup.escape(&state), Button::Close);
    }

    /// The ways out follow what this device has, and so do the words; Close is the default.
    #[test]
    fn a_comparison_that_verified_nothing_offers_what_this_device_can_do() {
        use Button as B;
        let popup = VerifyPopup::flow();
        let mut state = flow(VerifyStage::Unconfirmed);
        let cases = [
            (
                true,
                RecoveryStatus::NeedsKey,
                &[B::VerifyAgain, B::RecoveryKey, B::Close][..],
                "Verify again with a device that is verified, or enter your recovery key.",
            ),
            (
                true,
                RecoveryStatus::NotSetUp,
                &[B::VerifyAgain, B::Close][..],
                "Verify again with a device that is verified.",
            ),
            (
                false,
                RecoveryStatus::NeedsKey,
                &[B::RecoveryKey, B::Close][..],
                "Enter your recovery key.",
            ),
            (
                false,
                RecoveryStatus::NotSetUp,
                &[B::Close][..],
                "Start a verification of this session on a device that is verified.",
            ),
        ];
        for (other_devices, recovery, buttons, way) in cases {
            state.security = Some(Security {
                identity: Identity::Present,
                device: DeviceTrust::Unverified,
                other_devices,
                recovery,
                ..Security::default()
            });
            assert_eq!(popup.buttons(&state), buttons);
            assert_eq!(popup.focused(&state), Some(B::Close));
            assert_eq!(popup.escape(&state), B::Close);
            let (headline, detail) = unconfirmed(state.flow.as_ref().unwrap(), buttons);
            assert!(detail.ends_with(way), "{detail}");
            for word in ["attack", "listening", "interfer", "✓"] {
                assert!(!headline.contains(word) && !detail.contains(word), "{word}");
            }
        }
        // The other device was to be verified: nothing about this one changes that.
        if let Some(flow) = &mut state.flow {
            flow.this_device = false;
        }
        assert_eq!(popup.buttons(&state), [B::Close]);
    }

    #[test]
    fn set_up_focus_moves_through_the_password_field() {
        let mut offer = VerifyPopup::set_up();
        let mut state = VerifyState::default();
        assert_eq!(offer.focused(&state), Some(Button::Close));
        offer.step(&state, -1);
        assert_eq!(offer.focused(&state), Some(Button::SetUp));
        // The server wants the password: the field joins the cycle.
        offer.password = Some(LineEdit::secret());
        offer.field_focused = true;
        assert_eq!(offer.focused(&state), None);
        offer.step(&state, 1);
        assert_eq!(offer.focused(&state), Some(Button::SetUp));
        offer.step(&state, 1);
        assert_eq!(offer.focused(&state), Some(Button::Close));
        offer.step(&state, 1);
        assert!(offer.field_focused);
        state.setting_up = true;
        assert!(offer.buttons(&state).is_empty());
        assert!(!offer.has_field(&state));
        offer.step(&state, 1);
        assert_eq!(offer.focused(&state), None);
        state.setting_up = false;
        assert!(offer.has_field(&state));
        offer.approval = Some(Approval::Nowhere);
        assert!(!offer.has_field(&state));
        offer.password = Some({
            let mut pw = LineEdit::secret();
            pw.set("hunter2");
            pw
        });
        assert!(!format!("{offer:?}").contains("hunter2"));
        assert!(!format!("{:?}", offer.password).contains("hunter2"));
    }

    /// A replaced identity goes before everything but a verification that runs, wherever the
    /// status is told; the words begin with the user having done it.
    #[test]
    fn a_replaced_identity_is_told_wherever_the_status_is() {
        use Button as B;
        let now = Instant::now();
        let mut security = Security {
            identity: Identity::Present,
            device: DeviceTrust::Unverified,
            replaced: true,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        };
        let mut state = VerifyState {
            security: Some(security),
            ..Default::default()
        };
        assert_eq!(state.hint(false, now), Some(Hint::Replaced));
        assert_eq!(
            setting_text(Some(security)),
            "your identity was replaced, Enter for details"
        );
        assert!(
            describe(&security)
                .iter()
                .any(|(_, value)| *value == "replaced since this device verified it")
        );
        let popup = VerifyPopup::replaced();
        assert_eq!(
            popup.buttons(&state),
            [B::VerifyAgain, B::RecoveryKey, B::Close]
        );
        assert_eq!(popup.focused(&state), Some(B::Close));
        for (other_devices, recovery) in [
            (true, RecoveryStatus::NeedsKey),
            (true, RecoveryStatus::NotSetUp),
            (false, RecoveryStatus::NeedsKey),
            (false, RecoveryStatus::NotSetUp),
        ] {
            security.other_devices = other_devices;
            security.recovery = recovery;
            state.security = Some(security);
            let buttons = popup.buttons(&state);
            let [_, otherwise, reset] = replaced(buttons);
            assert!(reset.starts_with("If it was you, verify this device again"));
            assert!(reset.ends_with("verify again the people you had verified."));
            assert_eq!(
                reset.contains("recovery key"),
                buttons.contains(&B::RecoveryKey)
            );
            assert!(otherwise.starts_with("If you neither reset it nor set up encryption"));
        }
        // A request that waits comes first.
        state.flow = flow(VerifyStage::Requested).flow;
        assert_eq!(
            state.hint(false, now),
            Some(Hint::Pending { requested: true })
        );
    }

    /// Another person is only refused where this device is known not to be able to.
    #[test]
    fn verifying_people_is_refused_only_where_the_status_is_known_to_be_bad() {
        let now = Instant::now();
        let mut state = VerifyState::default();
        let mut refused = |security: Security| {
            state.security = Some(security);
            state.people_refusal(now)
        };
        assert_eq!(VerifyState::default().people_refusal(now), None);
        for identity in [Identity::Unknown, Identity::Present] {
            assert_eq!(
                refused(Security {
                    identity,
                    device: DeviceTrust::Unknown,
                    ..Security::default()
                }),
                None
            );
        }
        // (Whether the account has an identity at all is not known.)
        assert_eq!(
            refused(Security {
                identity: Identity::Unknown,
                device: DeviceTrust::Unverified,
                ..Security::default()
            }),
            None
        );
        let present = Security {
            identity: Identity::Present,
            ..Security::default()
        };
        let unverified = Security {
            device: DeviceTrust::Unverified,
            ..present
        };
        assert_eq!(refused(unverified), Some(PeopleRefusal::Unverified));
        let missing = Security {
            identity: Identity::Missing,
            ..unverified
        };
        assert_eq!(refused(missing), Some(PeopleRefusal::NotSetUp));
        let without_keys = Security {
            device: DeviceTrust::Verified,
            ..present
        };
        assert_eq!(refused(without_keys), Some(PeopleRefusal::KeysMissing));
        assert_eq!(
            refused(Security {
                signing_keys: true,
                ..without_keys
            }),
            None
        );
        // Just verified: the keys are on their way.
        state.security = Some(without_keys);
        state.done_at = Some(now);
        assert_eq!(state.people_refusal(now), None);
        assert!(state.people_refusal(now + KEYS_GRACE).is_some());
    }

    #[test]
    fn hints_and_setting_text() {
        let now = Instant::now();
        let mut state = VerifyState::default();
        // Nothing known yet (or demo mode): no hint.
        assert_eq!(state.hint(false, now), None);
        assert_eq!(setting_text(None), "unknown");
        let mut security = Security {
            identity: Identity::Present,
            device: DeviceTrust::Unverified,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        };
        state.security = Some(security);
        assert_eq!(state.hint(false, now), Some(Hint::Unverified));
        assert_eq!(
            setting_text(Some(security)),
            "not verified, Enter to verify"
        );
        security.other_devices = false;
        security.recovery = RecoveryStatus::NotSetUp;
        assert!(stuck(&security));
        assert_eq!(
            setting_text(Some(security)),
            "not verified, Enter for details"
        );
        security.device = DeviceTrust::Verified;
        security.signing_keys = true;
        state.security = Some(security);
        assert_eq!(state.hint(false, now), None);
        assert_eq!(setting_text(Some(security)), "this device is verified");
        security.identity = Identity::Missing;
        security.device = DeviceTrust::Unverified;
        state.security = Some(security);
        assert_eq!(state.hint(false, now), Some(Hint::NotSetUp));
        assert_eq!(setting_text(Some(security)), "not set up, Enter to set up");
        // A request waiting behind another popup comes first, unless its popup is open.
        state.flow = flow(VerifyStage::Requested).flow;
        assert_eq!(
            state.hint(false, now),
            Some(Hint::Pending { requested: true })
        );
        assert_eq!(state.hint(true, now), Some(Hint::NotSetUp));
    }

    /// What is not known yet is said to be so in every line, and only a verified device is
    /// said to verify others.
    #[test]
    fn while_the_server_has_not_answered_no_line_claims_more_than_another() {
        let mut security = Security {
            identity: Identity::Unknown,
            device: DeviceTrust::Unknown,
            signing_keys: true,
            ..Security::default()
        };
        for identity in [Identity::Missing, Identity::Present, Identity::Unknown] {
            for device in [
                DeviceTrust::Verified,
                DeviceTrust::Unverified,
                DeviceTrust::Unknown,
            ] {
                let any = Security {
                    identity,
                    device,
                    ..security
                };
                assert_eq!(
                    setting_text(Some(any)) == "checking…",
                    still_checking(&any),
                    "{any:?}"
                );
            }
        }
        assert!(still_checking(&security));
        let rows = describe(&security);
        assert_eq!(rows[0], ("This device", "checking…"));
        assert_eq!(rows[1], ("Cross-signing", "checking…"));
        security.identity = Identity::Present;
        for device in [DeviceTrust::Unknown, DeviceTrust::Unverified] {
            security.device = device;
            assert_eq!(describe(&security)[1], ("Cross-signing", "set up"));
        }
        security.device = DeviceTrust::Verified;
        assert_eq!(
            describe(&security)[1],
            ("Cross-signing", "set up, and this device can verify others")
        );
    }

    fn without_keys() -> Security {
        Security {
            identity: Identity::Present,
            device: DeviceTrust::Verified,
            signing_keys: false,
            master_key: false,
            other_devices: true,
            recovery: RecoveryStatus::NeedsKey,
            ..Security::default()
        }
    }

    #[test]
    fn missing_keys_are_mentioned_only_when_no_verification_can_still_bring_them() {
        let now = Instant::now();
        let mut state = VerifyState {
            security: Some(without_keys()),
            ..VerifyState::default()
        };
        assert!(keys_missing(&without_keys()));
        assert!(state.keys_missing(now));
        assert_eq!(state.hint(false, now), Some(Hint::KeysMissing));
        // Not while a verification runs: it may be the one that brings them.
        state.flow = flow(VerifyStage::Ready).flow;
        assert!(!state.keys_missing(now));
        assert_eq!(state.hint(true, now), None);
        assert_eq!(
            state.hint(false, now),
            Some(Hint::Pending { requested: false })
        );
        // Nor in the grace time after this device's verification ended.
        state.flow = flow(VerifyStage::Done).flow;
        state.done_at = Some(now);
        assert!(!state.keys_missing(now));
        assert_eq!(state.hint(false, now), None);
        assert!(!state.keys_missing(now + KEYS_GRACE / 2));
        assert!(state.keys_missing(now + KEYS_GRACE));
        assert_eq!(state.hint(false, now + KEYS_GRACE), Some(Hint::KeysMissing));
        // The Done screen says so only once the tick has noticed.
        assert!(!state.keys_warning(now + KEYS_GRACE));
        state.keys_warned = true;
        assert!(state.keys_warning(now + KEYS_GRACE));
        // Once they came, nothing to say.
        let mut security = without_keys();
        security.signing_keys = true;
        state.security = Some(security);
        assert!(!state.keys_missing(now + KEYS_GRACE));
        assert!(!state.keys_warning(now + KEYS_GRACE));
        assert_eq!(state.hint(false, now + KEYS_GRACE), None);
        // Only a verified device of an account with cross-signing can lack them.
        for security in [
            Security {
                device: DeviceTrust::Unverified,
                ..without_keys()
            },
            Security {
                identity: Identity::Missing,
                ..without_keys()
            },
            Security {
                identity: Identity::Unknown,
                ..without_keys()
            },
        ] {
            assert!(!keys_missing(&security), "{security:?}");
        }
    }

    #[test]
    fn missing_keys_in_the_settings_and_the_status() {
        let security = without_keys();
        assert_eq!(
            setting_text(Some(security)),
            "verified, but without the signing keys, Enter to fix"
        );
        let rows = describe(&security);
        assert_eq!(rows[0], ("This device", "verified"));
        assert_eq!(
            rows[1],
            (
                "Cross-signing",
                "set up, but this device lacks the signing keys"
            )
        );
        assert_eq!(
            rows[2],
            ("Recovery", "set up, but this device needs the recovery key")
        );
        // An unverified device without them is just unverified.
        let unverified = Security {
            device: DeviceTrust::Unverified,
            ..security
        };
        assert_eq!(describe(&unverified)[1], ("Cross-signing", "set up"));
    }

    #[test]
    fn the_ways_to_the_keys_follow_what_this_device_has() {
        use Button as B;
        let mut state = VerifyState {
            security: Some(without_keys()),
            ..VerifyState::default()
        };
        let popup = VerifyPopup::keys_missing();
        let cases = [
            (
                true,
                RecoveryStatus::NeedsKey,
                &[B::VerifyAgain, B::RecoveryKey, B::Close][..],
            ),
            (
                true,
                RecoveryStatus::NotSetUp,
                &[B::VerifyAgain, B::Close][..],
            ),
            (
                false,
                RecoveryStatus::NeedsKey,
                &[B::RecoveryKey, B::Close][..],
            ),
            (false, RecoveryStatus::NotSetUp, &[B::Close][..]),
        ];
        for (other_devices, recovery, buttons) in cases {
            state.security = Some(Security {
                other_devices,
                recovery,
                ..without_keys()
            });
            assert_eq!(popup.buttons(&state), buttons);
            // Saying yes takes a choice: the default is Close, and so is Esc.
            assert_eq!(popup.focused(&state), Some(B::Close));
            assert_eq!(popup.escape(&state), B::Close);
        }
        assert!(B::VerifyAgain.affirmative() && B::RecoveryKey.affirmative());

        // The Done screen of this device's verification, once the keys are overdue,
        // offers the same.
        state.security = Some(without_keys());
        state.flow = flow(VerifyStage::Done).flow;
        state.keys_warned = true;
        let done = VerifyPopup::flow();
        assert_eq!(
            done.buttons(&state),
            [B::VerifyAgain, B::RecoveryKey, B::Close]
        );
        state.keys_warned = false;
        state.done_at = Some(Instant::now());
        assert_eq!(done.buttons(&state), [B::Close]);
        // Not the Done screen of another device's verification.
        state.done_at = None;
        state.keys_warned = true;
        if let Some(flow) = &mut state.flow {
            flow.this_device = false;
        }
        assert_eq!(done.buttons(&state), [B::Close]);
    }
}
