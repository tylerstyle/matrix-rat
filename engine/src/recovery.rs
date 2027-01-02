//! Setting up key backup and recovery from here, and making a new recovery key: why
//! either is not on offer, the steps of the key backup popup on the way, and the
//! recovery key while it is shown (once, until the user says it is saved).

use std::time::Duration;

use zeroize::Zeroizing;

use crate::lineedit::LineEdit;
use crate::matrix::{
    BackupStatus, DeviceTrust, Identity, RecoveryKey, RecoveryStatus, Security, ServerBackup,
};
use crate::time::Instant;

/// "I've saved it" counts only this long after the key appeared: an Enter or a tap
/// meant for what was there before must not throw the key away unseen.
pub const KEY_GUARD: Duration = Duration::from_secs(1);

/// Why recovery cannot be set up, or a new recovery key made, from here right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The encryption state of the account is not known yet.
    Unknown,
    /// The same, and nothing reaches the server now.
    Unreached,
    /// Setting up: the account has recovery already, and this device its keys.
    SetUpAlready,
    /// The account has recovery, and this device still needs the recovery key.
    NeedsKey,
    /// A new key: there is no recovery to make one for.
    NotSetUp,
    /// A key backup is on the server that this device does not use (made by another
    /// app, or an older one, without recovery).
    OlderBackup,
    /// This device is not verified.
    Unverified,
    /// This device lacks some of the account's private signing keys (the master key,
    /// mostly: some apps keep it to themselves).
    MissingKeys,
    /// One is under way.
    Busy,
}

impl Refusal {
    /// In a few words: what a greyed entry says.
    pub fn short(self) -> &'static str {
        match self {
            Self::Unknown => "status not known yet",
            Self::Unreached => crate::logsafe::NOT_REACHED,
            Self::SetUpAlready => "set up already",
            Self::NeedsKey => "enter your recovery key first",
            Self::NotSetUp => "recovery is not set up",
            Self::OlderBackup => "a backup from another app is there",
            Self::Unverified => "this device is not verified",
            Self::MissingKeys => "this device lacks signing keys",
            Self::Busy => "under way",
        }
    }

    /// Whole: what the user is told on trying.
    pub fn long(self) -> &'static str {
        match self {
            Self::Unknown => {
                "Not known yet, try again shortly: your homeserver has not said how your \
                 encryption stands."
            }
            Self::Unreached => crate::not_yet::UNREACHED,
            Self::SetUpAlready => {
                "Recovery is set up for your account, and this device has its keys."
            }
            Self::NeedsKey => {
                "Your account has recovery already: enter your recovery key on this device. \
                 Lost it? Make a new one from a device that is verified and has all keys."
            }
            Self::NotSetUp => "Recovery is not set up for your account yet: set it up first.",
            Self::OlderBackup => {
                "Your server has a key backup that this device does not use, made by \
                 another app without recovery. matrix-rat does not replace it: connect it \
                 in that app (Element: Settings → Encryption), or verify this device with \
                 one that uses it."
            }
            Self::Unverified => {
                "This device is not verified. Verify it with another of your devices first \
                 (Settings → Encryption)."
            }
            Self::MissingKeys => {
                "This device does not hold all of your account's signing keys, so recovery \
                 cannot be set up from here. Set it up in the app that created your \
                 encryption identity (Element: Settings → Encryption)."
            }
            Self::Busy => "That is under way already.",
        }
    }
}

/// Why recovery cannot be set up from here, if it cannot. `server` is what the key
/// backup popup last heard of the server's backup (`Unknown` when it has not asked:
/// the worker asks then).
pub fn set_up_refusal(security: Option<Security>, server: &ServerBackup) -> Option<Refusal> {
    let Some(security) = security else {
        return Some(Refusal::Unknown);
    };
    match security.recovery {
        RecoveryStatus::Unknown => return Some(Refusal::Unknown),
        RecoveryStatus::Ready => return Some(Refusal::SetUpAlready),
        RecoveryStatus::NeedsKey => return Some(Refusal::NeedsKey),
        RecoveryStatus::NotSetUp => {}
    }
    // A backup this device takes part in is kept, and its key stored with recovery.
    if matches!(server, ServerBackup::Present { .. }) && security.backup != BackupStatus::Enabled {
        return Some(Refusal::OlderBackup);
    }
    match security.identity {
        Identity::Unknown => Some(Refusal::Unknown),
        // Made on the way.
        Identity::Missing => None,
        Identity::Present if security.device != DeviceTrust::Verified => Some(Refusal::Unverified),
        Identity::Present if !(security.signing_keys && security.master_key) => {
            Some(Refusal::MissingKeys)
        }
        Identity::Present => None,
    }
}

/// Why a new recovery key cannot be made from here, if it cannot: only on a verified
/// device that has everything recovery stores.
pub fn reset_refusal(security: Option<Security>) -> Option<Refusal> {
    let Some(security) = security else {
        return Some(Refusal::Unknown);
    };
    match security.recovery {
        RecoveryStatus::Unknown => Some(Refusal::Unknown),
        RecoveryStatus::NotSetUp => Some(Refusal::NotSetUp),
        RecoveryStatus::NeedsKey => Some(Refusal::NeedsKey),
        RecoveryStatus::Ready if security.device != DeviceTrust::Verified => {
            Some(Refusal::Unverified)
        }
        RecoveryStatus::Ready => None,
    }
}

// ----- the steps before the key -------------------------------------------------------

/// Said with the address of the page, here and where encryption is set up without recovery.
pub const APPROVE: &str = "Approve your new encryption identity on your account's web page, then \
                           choose “Try again” here.";
/// The toast once that page was opened.
pub const APPROVE_OPENED: &str = "Opened in your browser. Approve it there, then choose Try again.";

/// What the page for the account password says when the last one was not accepted.
pub const NOT_ACCEPTED: &str = "That password was not accepted. Nothing was changed.";

/// What stands beside a new key where the old one may still open something.
pub const OLD_KEY_LEFT: &str = "The copies of your keys locked with the old recovery key could \
                                not all be removed: the old key may still open them. Make a new \
                                key again later.";

/// Where setting up recovery (or making a new key) stands, before the key is shown.
#[derive(Clone)]
pub enum SetUpStep {
    /// What it does, and the question.
    Ask,
    /// A new key for one that is there: asked once more, for the old one stops working.
    Sure,
    /// The server wants the account password to publish the new cross-signing
    /// identity; `rejected` if the last one was not accepted.
    Password {
        field: LineEdit,
        rejected: bool,
    },
    /// The server takes no password for that: approved on a web page, then tried
    /// again.
    Web {
        url: Option<String>,
    },
    /// A key backup is on the server that this device does not use: nothing was done.
    BackupExists,
    /// A new key would lose the messages that were caught while the account was logged out
    /// and that this device cannot fetch: nothing was done yet.
    LosesCaught,
    Failed(String),
}

#[derive(Clone)]
pub struct SetUpForm {
    /// A new key for recovery that is set up, rather than setting it up.
    pub reset: bool,
    /// Opened by the hint after login: its way out is "Not now", which puts the hint
    /// away for good, and it closes the popup instead of stepping back.
    pub from_hint: bool,
    /// Opened at a start after a recovery key was made here and never said to be saved
    /// (the app ended in between): it offers a new key, "I have it", or later (asked
    /// again at the next start). It closes the popup instead of stepping back.
    pub unconfirmed: bool,
    pub step: SetUpStep,
    /// The button with the focus, in the order drawn.
    pub focus: usize,
    /// The request under way.
    pub request: Option<u64>,
    /// The buttons count from this moment on: the hint appears by itself, and the
    /// buttons change when the server answers; a key pressed for what was there before
    /// must not answer the question that took its place.
    pub armed_at: Option<Instant>,
}

impl SetUpForm {
    pub fn new(reset: bool, from_hint: bool) -> Self {
        Self {
            reset,
            from_hint,
            unconfirmed: false,
            step: SetUpStep::Ask,
            // What takes the place of a key does not count at once: the page is a single
            // letter away from the status page.
            focus: Self::ask_focus(reset, false),
            request: None,
            armed_at: (from_hint || reset).then(|| Instant::now() + crate::verify::GUARD),
        }
    }

    /// A new key, offered at a start because the one made before was never said to be
    /// saved. It appears by itself: its buttons count after the guard time, and an Enter
    /// falls on "Later".
    pub fn unconfirmed() -> Self {
        Self {
            unconfirmed: true,
            focus: Self::ask_focus(true, true),
            ..Self::new(true, false)
        }
    }

    /// The button of the question that an Enter falls on: "Later", or not the one for a key
    /// that takes the place of another.
    fn ask_focus(reset: bool, unconfirmed: bool) -> usize {
        if unconfirmed { 2 } else { usize::from(reset) }
    }

    /// Shows `step` in place of the page before. An Enter falls on what changes nothing where
    /// the other button cannot be undone, and no button counts in the first moment.
    pub fn show(&mut self, step: SetUpStep) {
        self.focus = match step {
            SetUpStep::LosesCaught => 1,
            SetUpStep::Failed(_) => usize::from(self.reset),
            SetUpStep::Ask => Self::ask_focus(self.reset, self.unconfirmed),
            SetUpStep::Sure
            | SetUpStep::Password { .. }
            | SetUpStep::Web { .. }
            | SetUpStep::BackupExists => 0,
        };
        self.step = step;
        self.rearm();
    }

    /// The buttons changed: a moment before they count.
    pub fn rearm(&mut self) {
        self.armed_at = Some(Instant::now() + crate::verify::GUARD);
    }

    /// The buttons count (the guard time is over).
    pub fn armed(&self) -> bool {
        self.armed_at.is_none_or(|at| Instant::now() >= at)
    }

    /// The password is being typed.
    pub fn typing(&self) -> bool {
        self.request.is_none() && matches!(self.step, SetUpStep::Password { .. })
    }

    pub fn password_mut(&mut self) -> Option<&mut LineEdit> {
        match &mut self.step {
            SetUpStep::Password { field, .. } if self.request.is_none() => Some(field),
            SetUpStep::Ask
            | SetUpStep::Sure
            | SetUpStep::Password { .. }
            | SetUpStep::Web { .. }
            | SetUpStep::BackupExists
            | SetUpStep::LosesCaught
            | SetUpStep::Failed(_) => None,
        }
    }

    pub fn password(&self) -> Option<&LineEdit> {
        match &self.step {
            SetUpStep::Password { field, .. } if self.request.is_none() => Some(field),
            SetUpStep::Ask
            | SetUpStep::Sure
            | SetUpStep::Password { .. }
            | SetUpStep::Web { .. }
            | SetUpStep::BackupExists
            | SetUpStep::LosesCaught
            | SetUpStep::Failed(_) => None,
        }
    }

    /// The buttons of this step, in order, with what each does: none while a request
    /// is under way.
    pub fn buttons(&self) -> Vec<(&'static str, crate::devices::Click)> {
        use crate::devices::Click;
        if self.request.is_some() {
            return Vec::new();
        }
        let cancel = if self.from_hint {
            " Not now "
        } else {
            " Cancel "
        };
        match &self.step {
            SetUpStep::Ask if self.unconfirmed => vec![
                (" Make a new key ", Click::Confirm),
                (" I have it ", Click::KeySaved),
                (" Later ", Click::Cancel),
            ],
            SetUpStep::Ask if self.reset => vec![
                (" Make a new key ", Click::Confirm),
                (cancel, Click::Cancel),
            ],
            SetUpStep::Ask => vec![(" Set up ", Click::Confirm), (cancel, Click::Cancel)],
            // (The other way round than the page before: a second tap at the same place is
            // no answer to this one.)
            SetUpStep::Sure => vec![
                (" Keep the old key ", Click::Cancel),
                (" Make a new key ", Click::Confirm),
            ],
            SetUpStep::Password { .. } => {
                vec![(" Continue ", Click::Confirm), (cancel, Click::Cancel)]
            }
            SetUpStep::LosesCaught => {
                vec![
                    (" Make a new key ", Click::Confirm),
                    (cancel, Click::Cancel),
                ]
            }
            SetUpStep::Web { url: Some(_) } => vec![
                (" Open in browser ", Click::OpenWeb),
                (" Try again ", Click::Confirm),
                (cancel, Click::Cancel),
            ],
            SetUpStep::Web { url: None } | SetUpStep::BackupExists => {
                vec![(" Back ", Click::Cancel)]
            }
            SetUpStep::Failed(_) => {
                vec![(" Try again ", Click::Confirm), (" Back ", Click::Cancel)]
            }
        }
    }

    /// The control the focus is on, if there is one.
    pub fn focused(&self) -> Option<crate::devices::Click> {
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

/// Neither the password nor the server's words go into a log.
impl std::fmt::Debug for SetUpForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let step = match &self.step {
            SetUpStep::Ask => "Ask",
            SetUpStep::Sure => "Sure",
            SetUpStep::Password { .. } => "Password",
            SetUpStep::Web { .. } => "Web",
            SetUpStep::BackupExists => "BackupExists",
            SetUpStep::LosesCaught => "LosesCaught",
            SetUpStep::Failed(_) => "Failed",
        };
        f.debug_struct("SetUpForm")
            .field("reset", &self.reset)
            .field("from_hint", &self.from_hint)
            .field("unconfirmed", &self.unconfirmed)
            .field("step", &step)
            .field("busy", &self.request.is_some())
            .finish_non_exhaustive()
    }
}

// ----- the key ------------------------------------------------------------------------

/// The buttons of the key page, in order.
pub const KEY_BUTTONS: [crate::devices::Click; 3] = [
    crate::devices::Click::CopyKey,
    crate::devices::Click::SaveKey,
    crate::devices::Click::KeySaved,
];

/// Naming the file the key is saved into (the terminal; the browser downloads it).
#[derive(Clone)]
pub struct SaveForm {
    pub path: LineEdit,
    /// 0 is the field, 1 and 2 the buttons.
    pub focus: usize,
    pub request: Option<u64>,
    pub error: Option<String>,
}

impl SaveForm {
    pub const CONFIRM: usize = 1;
    pub const CANCEL: usize = 2;
    pub const SLOTS: usize = 3;
}

/// The recovery key, shown until the user says it is saved: the only way out of the
/// page. Wiped from memory when the page goes.
#[derive(Clone)]
pub struct ShownKey {
    key: RecoveryKey,
    /// A new key, rather than the first.
    pub reset: bool,
    /// The secrets locked with the old key could not all be taken off the server.
    pub old_key_left: bool,
    /// Index into [`KEY_BUTTONS`].
    pub focus: usize,
    pub shown_at: Instant,
    pub save: Option<SaveForm>,
    /// What the last copy or save did.
    pub note: Option<String>,
}

impl ShownKey {
    pub fn new(key: RecoveryKey, reset: bool, old_key_left: bool) -> Self {
        Self {
            key,
            reset,
            old_key_left,
            focus: 0,
            shown_at: Instant::now(),
            save: None,
            note: None,
        }
    }

    pub fn key(&self) -> &RecoveryKey {
        &self.key
    }

    /// "I've saved it" counts (the guard time is over).
    pub fn armed(&self) -> bool {
        self.shown_at.elapsed() >= KEY_GUARD
    }

    pub fn focused(&self) -> crate::devices::Click {
        KEY_BUTTONS[self.focus.min(KEY_BUTTONS.len() - 1)]
    }
}

/// Neither the key nor where it was saved.
impl std::fmt::Debug for ShownKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShownKey")
            .field("reset", &self.reset)
            .field("focus", &self.focus)
            .field("saving", &self.save.is_some())
            .finish_non_exhaustive()
    }
}

/// The key's groups, as many to a row as fit in `width` columns (always one at
/// least): pieces of the key itself, so that no copy of it is made to draw it.
pub fn key_rows(key: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    let mut start = None;
    let mut end = 0;
    for (at, group) in groups_at(key) {
        let begin = *start.get_or_insert(at);
        let row_end = at + group.len();
        if row_end - begin > width && end > begin {
            rows.push(&key[begin..end]);
            start = Some(at);
        }
        end = row_end;
    }
    if let Some(begin) = start {
        rows.push(&key[begin..end]);
    }
    rows
}

/// Where each group of the key starts, and the group.
fn groups_at(key: &str) -> impl Iterator<Item = (usize, &str)> {
    key.split(' ')
        .scan(0usize, |at, group| {
            let start = *at;
            *at += group.len() + 1;
            Some((start, group))
        })
        .filter(|(_, group)| !group.is_empty())
}

/// The name the key file is offered under.
pub fn key_file_name(date: &str) -> String {
    format!("matrix-rat-recovery-key-{date}.txt")
}

/// How soon a second Quit (or Reload) counts as meaning it.
pub const LEAVE_AGAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// What the key file says: the key, whose it is, and what it is for. Wiped from
/// memory when dropped.
pub fn key_file_text(key: &RecoveryKey, user_id: &str, date: &str) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::with_capacity(key.as_str().len() + 600));
    text.push_str("Matrix recovery key\n\n");
    text.push_str("Account: ");
    text.push_str(&crate::text::sanitize_line(user_id));
    text.push_str("\nMade by matrix-rat on ");
    text.push_str(date);
    text.push_str("\n\n");
    text.push_str(key.as_str());
    text.push_str(
        "\n\nThis key unlocks your encrypted messages and your encryption identity on a \
         new device: enter it there when asked for the recovery key. Keep it somewhere \
         safe and private, away from your devices. Anyone who has it and can log in to \
         your account can read your encrypted messages.\n",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC";

    #[test]
    fn the_question_has_the_same_button_whether_it_opens_or_is_shown_again() {
        for (mut form, focus) in [
            (SetUpForm::new(false, false), 0),
            (SetUpForm::new(false, true), 0),
            (SetUpForm::new(true, false), 1),
            (SetUpForm::unconfirmed(), 2),
        ] {
            assert_eq!(form.focus, focus, "{form:?}");
            form.show(SetUpStep::Sure);
            form.show(SetUpStep::Ask);
            assert_eq!(form.focus, focus, "{form:?}");
            assert!(!form.armed());
        }
    }

    fn security(
        recovery: RecoveryStatus,
        identity: Identity,
        device: DeviceTrust,
        keys: (bool, bool),
    ) -> Security {
        Security {
            device,
            identity,
            replaced: false,
            signing_keys: keys.0,
            master_key: keys.1,
            other_devices: true,
            devices: 2,
            recovery,
            backup: BackupStatus::Inactive,
            own_keys: crate::matrix::OwnKeys::There,
        }
    }

    fn present() -> ServerBackup {
        ServerBackup::Present {
            keys: 3,
            version: "1".into(),
        }
    }

    #[test]
    fn recovery_is_set_up_only_where_nothing_is_lost_or_replaced() {
        use DeviceTrust::{Unverified, Verified};
        use Identity::{Missing, Present};
        use RecoveryStatus::{NeedsKey, NotSetUp, Ready};
        let none = ServerBackup::Missing;
        // A fresh account: the identity is made on the way.
        let fresh = security(NotSetUp, Missing, Unverified, (false, false));
        assert_eq!(set_up_refusal(Some(fresh), &none), None);
        assert_eq!(set_up_refusal(Some(fresh), &ServerBackup::Unknown), None);
        // A verified device with all three signing keys.
        let full = security(NotSetUp, Present, Verified, (true, true));
        assert_eq!(set_up_refusal(Some(full), &none), None);
        // Not without the master key, and not on an unverified device.
        let partial = security(NotSetUp, Present, Verified, (true, false));
        assert_eq!(
            set_up_refusal(Some(partial), &none),
            Some(Refusal::MissingKeys)
        );
        let unverified = security(NotSetUp, Present, Unverified, (false, false));
        assert_eq!(
            set_up_refusal(Some(unverified), &none),
            Some(Refusal::Unverified)
        );
        // Never next to a backup this device does not use...
        assert_eq!(
            set_up_refusal(Some(full), &present()),
            Some(Refusal::OlderBackup)
        );
        // ...but with the one it uses.
        let backing_up = Security {
            backup: BackupStatus::Enabled,
            ..full
        };
        assert_eq!(set_up_refusal(Some(backing_up), &present()), None);
        // Not again, and not while nothing is known.
        assert_eq!(
            set_up_refusal(
                Some(security(Ready, Present, Verified, (true, true))),
                &none
            ),
            Some(Refusal::SetUpAlready)
        );
        assert_eq!(
            set_up_refusal(
                Some(security(NeedsKey, Present, Verified, (true, false))),
                &none
            ),
            Some(Refusal::NeedsKey)
        );
        assert_eq!(set_up_refusal(None, &none), Some(Refusal::Unknown));
        let unknown = security(RecoveryStatus::Unknown, Present, Verified, (true, true));
        assert_eq!(set_up_refusal(Some(unknown), &none), Some(Refusal::Unknown));
    }

    #[test]
    fn a_new_key_is_made_only_on_a_verified_device_that_has_everything() {
        use DeviceTrust::{Unverified, Verified};
        use Identity::Present;
        use RecoveryStatus::{NeedsKey, NotSetUp, Ready};
        assert_eq!(
            reset_refusal(Some(security(Ready, Present, Verified, (true, true)))),
            None
        );
        assert_eq!(
            reset_refusal(Some(security(Ready, Present, Unverified, (true, true)))),
            Some(Refusal::Unverified)
        );
        assert_eq!(
            reset_refusal(Some(security(NeedsKey, Present, Verified, (true, false)))),
            Some(Refusal::NeedsKey)
        );
        assert_eq!(
            reset_refusal(Some(security(NotSetUp, Present, Verified, (true, true)))),
            Some(Refusal::NotSetUp)
        );
        assert_eq!(reset_refusal(None), Some(Refusal::Unknown));
        assert_eq!(Refusal::Unverified.short(), "this device is not verified");
    }

    #[test]
    fn the_key_is_shown_in_whole_groups_without_a_copy() {
        assert_eq!(
            key_rows(KEY, 80),
            ["EsTx Test Key1 2345 6789 abcd efgh ijkm nopq rstu vwxy zABC"]
        );
        assert_eq!(
            key_rows(KEY, 34),
            [
                "EsTx Test Key1 2345 6789 abcd efgh",
                "ijkm nopq rstu vwxy zABC"
            ]
        );
        assert_eq!(
            key_rows(KEY, 10),
            [
                "EsTx Test",
                "Key1 2345",
                "6789 abcd",
                "efgh ijkm",
                "nopq rstu",
                "vwxy zABC"
            ]
        );
        // Narrower than a group: one group a row, whole.
        assert_eq!(key_rows("EsTx Test", 2), ["EsTx", "Test"]);
        assert!(key_rows("", 10).is_empty());
        // Every row is a piece of the key itself.
        for row in key_rows(KEY, 20) {
            let at = row.as_ptr() as usize - KEY.as_ptr() as usize;
            assert!(at + row.len() <= KEY.len());
        }
    }

    #[test]
    fn the_key_file_says_what_the_key_is_for() {
        let key = RecoveryKey::new(KEY.to_owned());
        let text = key_file_text(&key, "@alice:example.org\u{1b}[2J", "2026-12-11");
        assert!(text.contains(KEY));
        assert!(text.contains("Account: @alice:example.org[2J"));
        assert!(!text.contains('\u{1b}'));
        assert!(text.contains("2026-12-11"));
        assert_eq!(
            key_file_name("2026-12-11"),
            "matrix-rat-recovery-key-2026-12-11.txt"
        );
    }

    #[test]
    fn the_debug_output_holds_no_key_and_no_password() {
        let mut shown = ShownKey::new(RecoveryKey::new(KEY.to_owned()), false, false);
        shown.note = Some("Saved to /home/someone/key.txt".into());
        let mut form = SetUpForm::new(false, true);
        let mut field = LineEdit::secret();
        field.paste("hunter2");
        form.step = SetUpStep::Password {
            field,
            rejected: false,
        };
        let text = format!("{shown:?}{form:?}");
        for secret in ["EsTx", "Test", "hunter2", "someone"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        let failed = SetUpForm {
            step: SetUpStep::Failed("example.org said no".into()),
            ..SetUpForm::new(false, false)
        };
        assert!(!format!("{failed:?}").contains("example.org"));
    }
}
