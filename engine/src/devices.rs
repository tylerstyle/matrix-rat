//! What the UI knows about the account's sessions (devices) and its message keys: the
//! two popups ("Sessions", "Key backup and recovery") and the words they use.

use std::path::{Path, PathBuf};

use crate::lineedit::LineEdit;
use crate::lists::Place;
use crate::matrix::{
    BackupStatus, BackupUpload, DeviceTrust, GrantSupport, OwnKeys, RecoveryStatus, Security,
    ServerBackup, Session, SessionList, SessionTrust,
};
use crate::model::UtdWhy;
use crate::text::sanitize_line;

/// The controls of the two popups. Keys and clicks both resolve to these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// Select a session in the list.
    Row(usize),
    Rename,
    /// Verify the selected session (or get verified by it).
    Verify,
    SignOut,
    /// Show or hide the addresses the sessions were last seen at.
    Addresses,
    /// Yes to what the popup asks: sign out, send the password, rename, export, import.
    Confirm,
    /// Step back to the list (or status), or close the popup from there.
    Cancel,
    /// Open the account's web page for ending a session, or for approving the login of a
    /// device that is being added.
    OpenWeb,
    /// Enter the recovery key.
    RecoveryKey,
    Export,
    Import,
    /// Set up key backup and recovery. From anywhere, it opens the key backup popup
    /// there.
    SetUpRecovery,
    /// Make a new recovery key. From anywhere, it opens the key backup popup there.
    ResetRecoveryKey,
    /// The recovery key that is shown: to the clipboard.
    CopyKey,
    /// The recovery key that is shown: into a file (the browser downloads it).
    SaveKey,
    /// "I've saved it": the only way out of the page that shows the recovery key.
    KeySaved,
    /// Catch messages while logged out: the switch. From anywhere, it opens the key backup
    /// popup there.
    Catch,
    /// Turn that off: asked once more.
    CatchOff,
    /// Add a device with a QR code. From anywhere, it opens the sessions popup there.
    AddDevice,
    /// Start that again with a new code.
    NewCode,
    /// The address that approves the new device's login: to the clipboard.
    CopyAddress,
}

/// What the app keeps for both popups. The list and the backup's state are only kept
/// current while one of the popups is open.
#[derive(Default)]
pub struct DevicesState {
    /// `None` until the worker has answered.
    pub list: Option<Result<SessionList, String>>,
    pub backup: ServerBackup,
    pub upload: BackupUpload,
    /// The number of the watch the worker runs for the open popup. News that quotes
    /// another number is from a popup that was closed, and dropped.
    pub watch: Option<u64>,
    pub next_watch: u64,
    /// Numbers the requests; answers quote theirs back.
    pub next_request: u64,
    /// Messages "try again" was asked for and has not been answered: by event id,
    /// why each could not be decrypted.
    pub retried: std::collections::HashMap<String, UtdWhy>,
    /// The recovery key was entered, and the worker has not said yet how it went: also while
    /// its window is closed.
    pub key_at_work: bool,
    /// Setting up recovery, or making a new key, is under way: its request.
    pub recovery_request: Option<u64>,
    /// Whether that is a new key.
    pub recovery_reset: bool,
    /// The worker said the hint to set up recovery may be offered, and it has not been
    /// shown yet.
    pub recovery_hint: bool,
    /// The worker said a recovery key made on this login was never said to be saved,
    /// and the offer of a new one has not been shown yet.
    pub key_unconfirmed: bool,
    /// The same, until the user says that the key is saved: the status page does not call
    /// recovery good meanwhile, whatever became of the offer.
    pub key_unsaved: bool,
    /// A new recovery key that came while another popup was open: shown as soon as
    /// none is.
    pub pending_key: Option<crate::recovery::ShownKey>,
    /// The user dismissed the recovery hint while disconnected; flush
    /// `DismissRecoveryHint` once `LoggedIn` arrives so the hint does not return.
    pub pending_dismiss_hint: bool,
    /// The user tried to leave while recovery was under way (refused, with the word
    /// that a second try goes ahead): how, and when.
    pub leave_asked: Option<(crate::recovery::Leave, crate::time::Instant)>,
    /// The user chose to leave anyway: nothing holds it up any more (not the browser's
    /// question on closing the page either).
    pub leaving_anyway: bool,
    /// Whether messages are caught while the account is logged out, as the server had it
    /// last. `None` until the worker has answered the open popup.
    pub catching: Option<crate::matrix::Catching>,
    /// Turning that on or off, or fetching what was caught, is under way: its request.
    pub catch_request: Option<u64>,
    /// Whether that is another try to fetch.
    pub catch_again: bool,
    /// What was caught is being fetched: how far it got.
    pub fetching: Option<crate::catching::Fetched>,
    /// Whether the server lets this login add a device with a QR code, as it last
    /// answered.
    pub grant_support: Option<GrantSupport>,
    /// The question is under way: its request.
    pub grant_asked: Option<u64>,
    /// A device is being added: the request the worker is busy with.
    pub grant: Option<u64>,
}

/// Session ids, event ids and the reasons of failures stay out of a log: counts and
/// kinds only.
impl std::fmt::Debug for DevicesState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let list = match &self.list {
            None => "none",
            Some(Ok(_)) => "listed",
            Some(Err(_)) => "failed",
        };
        f.debug_struct("DevicesState")
            .field("list", &list)
            .field("backup", &self.backup)
            .field("upload", &self.upload)
            .field("watch", &self.watch)
            .field("retried", &self.retried.len())
            .field("key_at_work", &self.key_at_work)
            .field("recovery_request", &self.recovery_request)
            .field("recovery_hint", &self.recovery_hint)
            .field("key_unconfirmed", &self.key_unconfirmed)
            .field("key_unsaved", &self.key_unsaved)
            .field("pending_key", &self.pending_key.is_some())
            .field("pending_dismiss_hint", &self.pending_dismiss_hint)
            .field("leave_asked", &self.leave_asked.map(|(how, _)| how))
            .field("leaving_anyway", &self.leaving_anyway)
            .field("catching", &self.catching)
            .field("catch_request", &self.catch_request)
            .field("fetching", &self.fetching)
            .field("grant_support", &self.grant_support)
            .field("grant", &self.grant)
            .finish_non_exhaustive()
    }
}

impl DevicesState {
    /// The most retries that are remembered at a time.
    pub const RETRIES: usize = 32;

    /// The session ended.
    pub fn reset_session(&mut self) {
        *self = Self {
            // They count on: a late answer is not the next session's.
            next_watch: self.next_watch,
            next_request: self.next_request,
            ..Self::default()
        };
    }

    pub fn sessions(&self) -> &[Session] {
        match &self.list {
            Some(Ok(list)) => &list.sessions,
            _ => &[],
        }
    }
}

/// A name for a session: what it calls itself (if anything) and its id.
pub fn label(session: &Session) -> String {
    match session
        .name
        .as_deref()
        .map(sanitize_line)
        .filter(|name| !name.trim().is_empty())
    {
        Some(name) => format!("{name} ({})", sanitize_line(&session.device_id)),
        None => sanitize_line(&session.device_id),
    }
}

/// What a row says about a session's keys. With `vouched` this device checked the
/// signature itself; without, it can only repeat the server.
pub fn trust_text(trust: SessionTrust, vouched: bool) -> &'static str {
    match (trust, vouched) {
        (SessionTrust::Verified, true) => "verified",
        (SessionTrust::Unverified, true) => "not verified",
        (SessionTrust::Verified, false) => "says verified",
        (SessionTrust::Unverified, false) => "says not verified",
        (SessionTrust::NoKeys, _) => "no encryption keys",
    }
}

/// How a session's row says it stands: of this one, the store alone does not know that the
/// server has lost its keys.
pub fn trust_here(session: &Session, own: OwnKeys) -> SessionTrust {
    if session.current && own.missing() {
        SessionTrust::NoKeys
    } else {
        session.trust
    }
}

/// How a row's trust is to be read: only what this device checked is good news.
pub fn trust_tone(trust: SessionTrust, vouched: bool) -> Tone {
    match (trust, vouched) {
        (SessionTrust::Verified, true) => Tone::Good,
        // (That the server has no keys of a session is nothing that would have to be checked.)
        (_, true) | (SessionTrust::NoKeys, false) => Tone::Warn,
        (_, false) => Tone::Plain,
    }
}

fn unverified(list: &SessionList) -> usize {
    list.sessions
        .iter()
        .filter(|session| session.trust != SessionTrust::Verified)
        .count()
}

/// The line above the list: how many sessions the account's identity does not vouch
/// for. `None` while there is nothing to say.
pub fn warning(list: &SessionList) -> Option<String> {
    match unverified(list) {
        0 => None,
        1 => Some(
            "1 session is not verified. If you do not recognise it, sign it out and change \
             your password."
                .to_owned(),
        ),
        n => Some(format!(
            "{n} sessions are not verified. Sign out any you do not recognise, and change \
             your password."
        )),
    }
}

/// What stands above the list of sessions. "Verified" is only said (and only then
/// in a good tone) when this device checked it; otherwise the server's account is
/// given as that, with the reason.
pub fn session_lines(list: &SessionList, own: OwnKeys) -> Vec<(Tone, String)> {
    if list.sessions.is_empty() {
        return vec![(Tone::Plain, "The server lists no sessions.".to_owned())];
    }
    if own.missing() {
        let mut lines = vec![(
            Tone::Warn,
            "Others cannot encrypt for this device: Settings → Encryption says more.".to_owned(),
        )];
        // (Of the others, where this one can tell.)
        let others = warning(list).filter(|_| list.vouched);
        lines.extend(others.map(|text| (Tone::Warn, text)));
        return lines;
    }
    if !list.vouched {
        let total = list.sessions.len();
        let claim = match unverified(list) {
            0 => "The server shows all of them as verified.".to_owned(),
            1 => "The server shows 1 of them as not verified.".to_owned(),
            n => format!("The server shows {n} of them as not verified."),
        };
        return vec![
            (
                Tone::Warn,
                "This device is not verified, so it cannot check your other sessions. \
                 Verify it first; until then nothing below is confirmed."
                    .to_owned(),
            ),
            (
                Tone::Plain,
                format!(
                    "{total} {} listed. {claim}",
                    if total == 1 {
                        "session is"
                    } else {
                        "sessions are"
                    }
                ),
            ),
        ];
    }
    match warning(list) {
        Some(text) => vec![(Tone::Warn, text)],
        None => vec![(
            Tone::Good,
            match list.sessions.len() {
                1 => "This is the only session, and it is verified.".to_owned(),
                n => format!("All {n} sessions are verified."),
            },
        )],
    }
}

/// When a session was last seen, as a date in local time.
pub fn last_seen(session: &Session) -> String {
    session
        .last_seen
        .and_then(|ms| crate::time::Zone::Local.at_millis(ms))
        .map(|at| at.strftime("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "never seen".to_owned())
}

// ----- the sessions popup -------------------------------------------------------------

/// Signing out another session, from the question to the server's last word.
#[derive(Clone)]
pub struct SignOut {
    pub device_id: String,
    pub label: String,
    /// The request the worker is busy with.
    pub request: Option<u64>,
    /// The account password, once the server has asked for it.
    pub password: Option<LineEdit>,
    /// The server takes no password: its web page does this (if it names one).
    pub web: Option<Option<String>>,
    pub error: Option<String>,
    /// The button with the keyboard focus (when the field does not have it).
    pub on_confirm: bool,
}

/// Never prints the password, the name or the address.
impl std::fmt::Debug for SignOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignOut")
            .field("busy", &self.request.is_some())
            .field("password_field", &self.password.is_some())
            .field("web", &self.web.is_some())
            .finish_non_exhaustive()
    }
}

impl SignOut {
    /// The password field is shown and takes what is typed.
    pub fn typing(&self) -> bool {
        self.password.is_some() && self.request.is_none() && self.web.is_none()
    }
}

#[derive(Clone)]
pub struct Rename {
    pub device_id: String,
    pub name: LineEdit,
    pub request: Option<u64>,
    pub error: Option<String>,
}

impl std::fmt::Debug for Rename {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rename")
            .field("busy", &self.request.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub enum SessionStage {
    #[default]
    List,
    Rename(Rename),
    SignOut(SignOut),
    /// Adding a device with a QR code.
    Grant(Box<crate::grant::Grant>),
}

#[derive(Clone, Default)]
pub struct SessionsPopup {
    pub stage: SessionStage,
    /// The device id of the selected session; kept across updates of the list.
    pub selected: Option<String>,
    /// Its row is the one highlighted, wherever that is by now: see [`Self::selected_index`].
    pub place: Place,
    pub show_addresses: bool,
}

/// Which session is selected is not for a log.
impl std::fmt::Debug for SessionsPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionsPopup")
            .field("stage", &self.stage)
            .field("selected", &self.selected.is_some())
            .field("show_addresses", &self.show_addresses)
            .finish_non_exhaustive()
    }
}

impl SessionsPopup {
    /// Bytes a session name may have.
    pub const NAME_MAX_BYTES: usize = 100;

    /// The position of the selected session (the first one if it is gone).
    pub fn selected_index(&self, sessions: &[Session]) -> usize {
        self.selected
            .as_deref()
            .and_then(|id| sessions.iter().position(|s| s.device_id == id))
            .unwrap_or(0)
    }

    pub fn selected_session<'a>(&self, sessions: &'a [Session]) -> Option<&'a Session> {
        sessions.get(self.selected_index(sessions))
    }

    /// The highlight has moved, to where [`Self::place`] says.
    pub fn moved(&mut self, sessions: &[Session]) {
        self.select(sessions, self.place.selected);
    }

    pub fn select(&mut self, sessions: &[Session], index: usize) {
        if let Some(session) = sessions.get(index) {
            self.selected = Some(session.device_id.clone());
            self.place.select(index);
        }
    }
}

// ----- the key backup popup -----------------------------------------------------------

/// The fewest characters a passphrase for a key file may have.
pub const PASSPHRASE_MIN: usize = 8;

pub use crate::platform::BROWSER_KEYS_UNAVAILABLE;

/// Writing the message keys to a file.
#[derive(Clone)]
pub struct ExportForm {
    pub path: LineEdit,
    pub passphrase: LineEdit,
    pub again: LineEdit,
    /// 0–2 are the fields, 3 and 4 the buttons.
    pub focus: usize,
    pub request: Option<u64>,
    pub error: Option<String>,
}

impl ExportForm {
    pub const FIELDS: usize = 3;
    pub const CONFIRM: usize = 3;
    pub const CANCEL: usize = 4;
    pub const SLOTS: usize = 5;

    pub fn new(path: &Path) -> Self {
        Self {
            path: LineEdit::from(crate::files::display(path)),
            passphrase: LineEdit::secret(),
            again: LineEdit::secret(),
            focus: 1,
            request: None,
            error: None,
        }
    }

    pub fn field_mut(&mut self, slot: usize) -> Option<&mut LineEdit> {
        match slot {
            0 => Some(&mut self.path),
            1 => Some(&mut self.passphrase),
            2 => Some(&mut self.again),
            _ => None,
        }
    }

    /// [`Self::field_mut`], to read.
    pub fn field(&self, slot: usize) -> Option<&LineEdit> {
        match slot {
            0 => Some(&self.path),
            1 => Some(&self.passphrase),
            2 => Some(&self.again),
            _ => None,
        }
    }
}

/// Reading message keys from a file.
#[derive(Clone)]
pub struct ImportForm {
    pub path: LineEdit,
    pub passphrase: LineEdit,
    /// 0 and 1 are the fields, 2 and 3 the buttons.
    pub focus: usize,
    pub request: Option<u64>,
    pub error: Option<String>,
}

impl ImportForm {
    pub const FIELDS: usize = 2;
    pub const CONFIRM: usize = 2;
    pub const CANCEL: usize = 3;
    pub const SLOTS: usize = 4;

    pub fn new() -> Self {
        Self {
            path: LineEdit::new(),
            passphrase: LineEdit::secret(),
            focus: 0,
            request: None,
            error: None,
        }
    }

    pub fn field_mut(&mut self, slot: usize) -> Option<&mut LineEdit> {
        match slot {
            0 => Some(&mut self.path),
            1 => Some(&mut self.passphrase),
            _ => None,
        }
    }

    /// [`Self::field_mut`], to read.
    pub fn field(&self, slot: usize) -> Option<&LineEdit> {
        match slot {
            0 => Some(&self.path),
            1 => Some(&self.passphrase),
            _ => None,
        }
    }
}

// Hand-written: neither a passphrase nor the path of a key file belongs in a log.
impl std::fmt::Debug for ExportForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportForm")
            .field("focus", &self.focus)
            .field("busy", &self.request.is_some())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ImportForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportForm")
            .field("focus", &self.focus)
            .field("busy", &self.request.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub enum KeysStage {
    #[default]
    Status,
    Export(ExportForm),
    Import(ImportForm),
    /// Setting up recovery, or making a new key: the steps before the key.
    SetUp(crate::recovery::SetUpForm),
    /// The new recovery key, until the user says it is saved.
    Key(crate::recovery::ShownKey),
    /// Catching messages while logged out: the pages behind the switch.
    Catch(crate::catching::CatchForm),
}

/// The buttons of the status page, in order. The first is what recovery needs next:
/// set it up, enter its key on this device, or make a new key.
pub fn status_buttons(security: Option<Security>) -> [Click; 5] {
    let first = match security.map(|security| security.recovery) {
        Some(RecoveryStatus::NotSetUp) => Click::SetUpRecovery,
        Some(RecoveryStatus::Ready) => Click::ResetRecoveryKey,
        Some(RecoveryStatus::NeedsKey | RecoveryStatus::Unknown) | None => Click::RecoveryKey,
    };
    [
        first,
        Click::Catch,
        Click::Export,
        Click::Import,
        Click::Cancel,
    ]
}

#[derive(Debug, Clone, Default)]
pub struct KeysPopup {
    pub stage: KeysStage,
    /// Index into [`status_buttons`]; `None` means "Close".
    pub focus: Option<usize>,
}

impl KeysPopup {
    pub fn focused(&self, security: Option<Security>) -> Click {
        self.focus
            .and_then(|at| status_buttons(security).get(at).copied())
            .unwrap_or(Click::Cancel)
    }

    pub fn step_for(&mut self, delta: isize, platform: crate::platform::Platform) {
        // The first button changes with the state, the places stay.
        let buttons = status_buttons(None);
        let count = buttons.len() as isize;
        let mut at = self.focus.unwrap_or(buttons.len() - 1) as isize;
        for _ in 0..buttons.len() {
            at = (at + delta).rem_euclid(count);
            let click = buttons[at as usize];
            if !platform.has_key_files() && matches!(click, Click::Export | Click::Import) {
                continue;
            }
            self.focus = Some(at as usize);
            break;
        }
    }

    /// The page shows a recovery key that the user has not said is saved.
    pub fn shows_key(&self) -> bool {
        matches!(self.stage, KeysStage::Key(_))
    }
}

/// What is wrong with the passphrases typed for an export, if anything.
pub fn check_passphrase(passphrase: &str, again: &str) -> Result<(), &'static str> {
    if passphrase.is_empty() {
        return Err(
            "Enter a passphrase: the file holds the keys to your messages, and the \
             passphrase is all that protects it.",
        );
    }
    if passphrase.chars().count() < PASSPHRASE_MIN {
        return Err("That passphrase is too short: use at least 8 characters.");
    }
    if passphrase != again {
        return Err("The two passphrases differ. Type them again.");
    }
    Ok(())
}

/// Where a key file typed by the user is: `~` is the home folder, and a bare name
/// goes to (or comes from) the download folder.
pub fn key_file_path(typed: &str, download_dir: &Path) -> Option<PathBuf> {
    let typed = typed.trim();
    if typed.is_empty() || typed.contains('\0') {
        return None;
    }
    let path = if typed == "~" || typed.starts_with("~/") || Path::new(typed).is_absolute() {
        crate::files::resolve_dir(typed)
    } else {
        download_dir.join(typed)
    };
    // A folder is not a file name.
    (!typed.ends_with('/') && path.file_name().is_some()).then_some(path)
}

/// The file an export is offered to go to: named after the day, and not there yet.
pub fn default_export_path(
    download_dir: &Path,
    date: &str,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    let first = download_dir.join(format!("matrix-rat-keys-{date}.txt"));
    if !exists(&first) {
        return first;
    }
    (2..100)
        .map(|n| download_dir.join(format!("matrix-rat-keys-{date}-{n}.txt")))
        .find(|path| !exists(path))
        .unwrap_or(first)
}

// ----- the words for the key backup ---------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Plain,
}

/// Recovery stands, and the user has its key.
const RECOVERY_READY: &str =
    "Recovery is set up: your recovery key unlocks all this on a new device.";

/// Recovery stands, but the app ended before the user said that its key is saved: takes the
/// place of what [`backup_lines`] says of recovery then.
pub fn unsaved_key(lines: &mut [(Tone, String)]) {
    if let Some(line) = lines.iter_mut().find(|(_, text)| text == RECOVERY_READY) {
        *line = (
            Tone::Warn,
            "Recovery is set up, but you have not said that you saved its key. If you do not \
             have it, make a new one with Reset recovery key."
                .to_owned(),
        );
    }
}

/// What the settings menu shows on its key backup row, and how it is to be read:
/// a warning only for what needs doing, plain for what is in progress or unknown.
pub fn backup_setting(security: Option<Security>) -> (&'static str, Tone) {
    let Some(security) = security else {
        return ("unknown", Tone::Plain);
    };
    match (security.backup, security.recovery) {
        (_, RecoveryStatus::NeedsKey) => ("this device needs the recovery key", Tone::Warn),
        (BackupStatus::Enabled, RecoveryStatus::NotSetUp) => {
            ("on, but recovery is not set up", Tone::Warn)
        }
        (BackupStatus::Enabled, _) => ("on", Tone::Good),
        (BackupStatus::Enabling, _) => ("turning on…", Tone::Plain),
        (BackupStatus::Downloading, _) => ("downloading keys…", Tone::Plain),
        (BackupStatus::Disabling, _) => ("turning off…", Tone::Plain),
        (BackupStatus::Inactive, RecoveryStatus::NotSetUp) => ("not set up", Tone::Plain),
        (BackupStatus::Inactive, _) => ("not in use on this device", Tone::Plain),
    }
}

pub fn backup_setting_text(security: Option<Security>) -> &'static str {
    backup_setting(security).0
}

/// The recovery key can be entered: the account has one and this device still lacks
/// what it unlocks.
pub fn wants_recovery_key(security: Option<Security>) -> bool {
    security.is_some_and(|security| security.recovery == RecoveryStatus::NeedsKey)
}

/// Why the recovery key cannot be entered right now.
pub fn no_recovery_key_reason(security: Option<Security>) -> &'static str {
    match security.map(|security| security.recovery) {
        Some(RecoveryStatus::Ready) => {
            "Nothing to unlock: this device already has everything the recovery key gives."
        }
        Some(RecoveryStatus::NotSetUp) => {
            "Your account has no recovery key yet: set up recovery first."
        }
        _ => "The state of recovery is not known yet. Try again in a moment.",
    }
}

fn keys_count(keys: u64) -> String {
    match keys {
        1 => "1 message key".to_owned(),
        n => format!("{n} message keys"),
    }
}

/// The state of the key backup and of recovery, in plain words: what there is, what
/// this device can do with it, and what to do about what is missing.
///
/// Three things are known, from three places, and none is taken for another:
/// `server` is what `GET /room_keys/version` answered just now (`Unknown` when it
/// did not answer: then nothing is said about the server's side); the backup state
/// in `security` is this device's own, kept without asking the server; `upload` is
/// what the SDK reported of its uploads while the popup was open. Which backup this
/// device uploads to cannot be compared with the server's (matrix-sdk 0.21.0 does
/// not tell its version), and that is said where it matters.
pub fn backup_lines(
    security: Option<Security>,
    server: &ServerBackup,
    upload: BackupUpload,
) -> Vec<(Tone, String)> {
    let Some(security) = security else {
        return vec![(Tone::Plain, "Checking…".to_owned())];
    };
    let mut lines = Vec::new();
    // What the server has.
    match server {
        ServerBackup::Present { keys, version } => lines.push((
            Tone::Plain,
            format!(
                "The server has a key backup (version {}): {}.",
                crate::text::truncate(&sanitize_line(version), 16),
                keys_count(*keys)
            ),
        )),
        ServerBackup::Missing => lines.push((
            Tone::Warn,
            "There is no key backup on the server: message keys exist only on your devices."
                .to_owned(),
        )),
        ServerBackup::Unknown => lines.push((
            Tone::Plain,
            "Could not ask the server whether a key backup is there.".to_owned(),
        )),
    }
    // What this device does with it.
    match (security.backup, server) {
        (BackupStatus::Enabled, ServerBackup::Present { .. }) => {
            lines.push((
                Tone::Good,
                "This device has a backup key: it saves new message keys to its backup and \
                 can read old ones from it."
                    .to_owned(),
            ));
            match upload {
                BackupUpload::Idle => {
                    lines.push((Tone::Good, "No keys are waiting to be uploaded.".to_owned()))
                }
                BackupUpload::Uploading { done, total } => lines.push((
                    Tone::Plain,
                    format!("Uploading keys: {done} of {total} are in the backup so far."),
                )),
                BackupUpload::Failed => lines.push((
                    Tone::Warn,
                    "The last upload of keys failed. It is tried again by itself.".to_owned(),
                )),
                BackupUpload::Unknown => lines.push((
                    Tone::Plain,
                    "Whether all keys have been uploaded has not been reported yet.".to_owned(),
                )),
            }
        }
        (BackupStatus::Enabled, ServerBackup::Unknown) => lines.push((
            Tone::Plain,
            "This device is set up to save its message keys to a backup; whether the \
             server still has that backup could not be checked."
                .to_owned(),
        )),
        (BackupStatus::Enabled, ServerBackup::Missing) => lines.push((
            Tone::Warn,
            "This device still expects a backup to save its keys to. It was probably \
             deleted from another device; check the key storage in Element."
                .to_owned(),
        )),
        (BackupStatus::Enabling, _) => lines.push((
            Tone::Plain,
            "This device is connecting to the backup…".to_owned(),
        )),
        (BackupStatus::Downloading, _) => lines.push((
            Tone::Plain,
            "This device is downloading keys from the backup…".to_owned(),
        )),
        (BackupStatus::Disabling, _) => {
            lines.push((Tone::Plain, "The backup is being turned off…".to_owned()))
        }
        (BackupStatus::Inactive, ServerBackup::Missing) => lines.push((
            Tone::Plain,
            if security.recovery == RecoveryStatus::NotSetUp {
                "Setting up recovery makes one."
            } else {
                "This device is not using a key backup."
            }
            .to_owned(),
        )),
        (BackupStatus::Inactive, ServerBackup::Unknown) => lines.push((
            Tone::Plain,
            "This device is not using a key backup.".to_owned(),
        )),
        (BackupStatus::Inactive, ServerBackup::Present { .. }) => lines.push((
            Tone::Warn,
            if security.recovery == RecoveryStatus::NeedsKey {
                "This device cannot read the backup: enter your recovery key."
            } else if security.device != DeviceTrust::Verified {
                "This device cannot read the backup: verify it with another of your devices."
            } else if security.recovery == RecoveryStatus::NotSetUp {
                "This device is not using the backup, which another app made without \
                 recovery. Connect it there (Element: Settings → Encryption), or verify \
                 this device with one that uses it."
            } else {
                "This device is not using the backup. Check the key storage in Element \
                 (Settings → Encryption)."
            }
            .to_owned(),
        )),
    }
    // Recovery: getting at all this from a new device.
    let said_above =
        security.backup == BackupStatus::Inactive && matches!(server, ServerBackup::Present { .. });
    match security.recovery {
        RecoveryStatus::Ready => lines.push((Tone::Good, RECOVERY_READY.to_owned())),
        RecoveryStatus::NeedsKey if said_above => {}
        RecoveryStatus::NeedsKey => lines.push((
            Tone::Warn,
            "This device does not have all of your account's keys: enter your recovery key."
                .to_owned(),
        )),
        RecoveryStatus::NotSetUp => lines.push((
            Tone::Warn,
            "Recovery is not set up: there is no recovery key that would unlock your keys \
             on a new device."
                .to_owned(),
        )),
        RecoveryStatus::Unknown => {
            lines.push((Tone::Plain, "Checking recovery…".to_owned()));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matrix::Identity;

    fn security(backup: BackupStatus, recovery: RecoveryStatus, device: DeviceTrust) -> Security {
        Security {
            device,
            identity: Identity::Present,
            backup,
            recovery,
            ..Security::default()
        }
    }

    fn texts(lines: &[(Tone, String)]) -> String {
        lines
            .iter()
            .map(|(tone, text)| format!("{tone:?}: {text}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn present(keys: u64) -> ServerBackup {
        ServerBackup::Present {
            keys,
            version: "7".into(),
        }
    }

    #[test]
    fn backup_status_in_plain_words() {
        use BackupStatus as B;
        use BackupUpload as U;
        use DeviceTrust as D;
        use RecoveryStatus as R;
        let well = security(B::Enabled, R::Ready, D::Verified);
        // All is well, and seen to be: the server has a backup, this device uses one,
        // and its uploads are through.
        assert_eq!(
            texts(&backup_lines(Some(well), &present(1234), U::Idle)),
            "Plain: The server has a key backup (version 7): 1234 message keys.\n\
             Good: This device has a backup key: it saves new message keys to its backup and \
             can read old ones from it.\n\
             Good: No keys are waiting to be uploaded.\n\
             Good: Recovery is set up: your recovery key unlocks all this on a new device."
        );
        assert_eq!(backup_setting(Some(well)), ("on", Tone::Good));
        // Uploads not finished, failed, or not heard of: said, never passed over.
        let lines = texts(&backup_lines(
            Some(well),
            &present(10),
            U::Uploading { done: 3, total: 40 },
        ));
        assert!(
            lines.contains("Plain: Uploading keys: 3 of 40 are in the backup so far."),
            "{lines}"
        );
        assert!(!lines.contains("No keys are waiting"), "{lines}");
        let lines = texts(&backup_lines(Some(well), &present(10), U::Failed));
        assert!(
            lines.contains("Warn: The last upload of keys failed."),
            "{lines}"
        );
        let lines = texts(&backup_lines(Some(well), &present(10), U::Unknown));
        assert!(
            lines.contains("Plain: Whether all keys have been uploaded"),
            "{lines}"
        );
        // The server did not answer: nothing good is said about its side, and nothing
        // is taken to exist.
        let lines = backup_lines(Some(well), &ServerBackup::Unknown, U::Idle);
        let text = texts(&lines);
        assert!(
            text.starts_with("Plain: Could not ask the server"),
            "{text}"
        );
        assert!(
            text.contains(
                "Plain: This device is set up to save its message keys to a backup; whether"
            ),
            "{text}"
        );
        assert_eq!(
            lines.iter().filter(|(tone, _)| *tone == Tone::Good).count(),
            1,
            "only recovery, which is known locally: {text}"
        );
        // Enabled here, gone there.
        let text = texts(&backup_lines(Some(well), &ServerBackup::Missing, U::Idle));
        assert!(
            text.starts_with("Warn: There is no key backup on the server"),
            "{text}"
        );
        assert!(
            text.contains("Warn: This device still expects a backup"),
            "{text}"
        );

        // A new device that has not been given the keys.
        let new = security(B::Inactive, R::NeedsKey, D::Unverified);
        assert_eq!(
            texts(&backup_lines(Some(new), &present(1), U::Unknown)),
            "Plain: The server has a key backup (version 7): 1 message key.\n\
             Warn: This device cannot read the backup: enter your recovery key."
        );
        assert!(wants_recovery_key(Some(new)));
        assert_eq!(
            backup_setting(Some(new)),
            ("this device needs the recovery key", Tone::Warn)
        );
        // The same device while the server cannot be asked: no backup is assumed, and
        // the recovery key is asked for on its own grounds.
        let text = texts(&backup_lines(Some(new), &ServerBackup::Unknown, U::Unknown));
        assert!(!text.contains("cannot read the backup"), "{text}");
        assert!(
            text.contains("Plain: This device is not using a key backup."),
            "{text}"
        );
        assert!(
            text.ends_with("Warn: This device does not have all of your account's keys: enter your recovery key."),
            "{text}"
        );
        // Backup in use, but one of the other keys is missing here.
        let partial = security(B::Enabled, R::NeedsKey, D::Verified);
        let text = texts(&backup_lines(Some(partial), &present(5), U::Idle));
        assert!(
            text.ends_with(
                "Warn: This device does not have all of your account's keys: enter your \
                 recovery key."
            ),
            "{text}"
        );
        // An account without backup and recovery: both are made here.
        let bare = security(B::Inactive, R::NotSetUp, D::Verified);
        let lines = texts(&backup_lines(
            Some(bare),
            &ServerBackup::Missing,
            U::Unknown,
        ));
        assert_eq!(
            lines,
            "Warn: There is no key backup on the server: message keys exist only on your \
             devices.\n\
             Plain: Setting up recovery makes one.\n\
             Warn: Recovery is not set up: there is no recovery key that would unlock your \
             keys on a new device."
        );
        assert!(!lines.contains("Element"), "{lines}");
        assert!(!wants_recovery_key(Some(bare)));
        assert!(no_recovery_key_reason(Some(bare)).contains("no recovery key"));
        // A backup that another app made without recovery: where to connect it.
        let lines = texts(&backup_lines(Some(bare), &present(4), U::Unknown));
        assert!(
            lines.contains("Warn: This device is not using the backup, which another app made"),
            "{lines}"
        );
        // Not in use, in progress, unknown: nothing to be alarmed about by itself.
        assert_eq!(backup_setting(Some(bare)), ("not set up", Tone::Plain));
        assert_eq!(
            backup_setting(Some(security(B::Inactive, R::Ready, D::Verified))),
            ("not in use on this device", Tone::Plain)
        );
        for backup in [B::Enabling, B::Downloading, B::Disabling] {
            let (_, tone) = backup_setting(Some(security(backup, R::Ready, D::Verified)));
            assert_eq!(tone, Tone::Plain, "{backup:?}");
        }
        assert_eq!(backup_setting(None), ("unknown", Tone::Plain));
        assert_eq!(
            backup_setting(Some(security(B::Enabled, R::NotSetUp, D::Verified))).1,
            Tone::Warn
        );
        // A backup exists, there is no recovery, and this device is not verified.
        let unverified = security(B::Inactive, R::NotSetUp, D::Unverified);
        let lines = texts(&backup_lines(Some(unverified), &present(9), U::Unknown));
        assert!(
            lines.contains("This device cannot read the backup: verify it"),
            "{lines}"
        );
        let lines = texts(&backup_lines(
            Some(security(B::Inactive, R::Unknown, D::Unknown)),
            &ServerBackup::Unknown,
            U::Unknown,
        ));
        assert!(lines.ends_with("Plain: Checking recovery…"), "{lines}");
        // A version from the server is shown harmless and short.
        let odd = ServerBackup::Present {
            keys: 2,
            version: format!("9\u{1b}[31m{}", "9".repeat(60)),
        };
        let text = texts(&backup_lines(Some(well), &odd, U::Idle));
        assert!(
            !text.contains('\u{1b}') && text.lines().next().unwrap().len() < 90,
            "{text}"
        );
        // Nothing known at all.
        assert_eq!(
            texts(&backup_lines(None, &ServerBackup::Unknown, U::Unknown)),
            "Plain: Checking…"
        );
        assert!(!wants_recovery_key(None));
    }

    #[test]
    fn passphrases_are_checked() {
        assert!(check_passphrase("", "").unwrap_err().contains("Enter a"));
        assert!(
            check_passphrase("short", "short")
                .unwrap_err()
                .contains("too short")
        );
        assert!(
            check_passphrase("long enough", "long enoug")
                .unwrap_err()
                .contains("differ")
        );
        assert_eq!(check_passphrase("long enough", "long enough"), Ok(()));
        // Characters, not bytes.
        assert_eq!(check_passphrase("äöüäöüäö", "äöüäöüäö"), Ok(()));
    }

    #[test]
    fn key_file_names() {
        let downloads = Path::new("/home/me/Downloads");
        assert_eq!(
            key_file_path("keys.txt", downloads),
            Some(downloads.join("keys.txt"))
        );
        assert_eq!(
            key_file_path(" /tmp/keys.txt ", downloads),
            Some(PathBuf::from("/tmp/keys.txt"))
        );
        assert_eq!(key_file_path("", downloads), None);
        assert_eq!(key_file_path("  ", downloads), None);
        assert_eq!(key_file_path("/tmp/", downloads), None);
        assert_eq!(key_file_path("/", downloads), None);
        let home = key_file_path("~/keys.txt", downloads).unwrap();
        assert!(home.is_absolute() && home.ends_with("keys.txt"), "{home:?}");
        // The default name carries the day and never names a file that is there.
        assert_eq!(
            default_export_path(downloads, "2026-11-14", |_| false),
            downloads.join("matrix-rat-keys-2026-11-14.txt")
        );
        let taken = downloads.join("matrix-rat-keys-2026-11-14.txt");
        assert_eq!(
            default_export_path(downloads, "2026-11-14", |path| path == taken),
            downloads.join("matrix-rat-keys-2026-11-14-2.txt")
        );
    }

    fn session(id: &str, trust: SessionTrust) -> Session {
        Session {
            device_id: id.into(),
            name: None,
            last_seen: None,
            last_ip: None,
            current: false,
            trust,
        }
    }

    #[test]
    fn unverified_sessions_are_counted_and_named() {
        let mut list = SessionList {
            sessions: vec![session("A", SessionTrust::Verified)],
            vouched: true,
        };
        assert_eq!(warning(&list), None);
        list.sessions.push(session("B", SessionTrust::Unverified));
        assert!(warning(&list).unwrap().starts_with("1 session is not"));
        // A session without keys cannot be verified, so it counts too.
        list.sessions.push(session("C", SessionTrust::NoKeys));
        assert!(warning(&list).unwrap().starts_with("2 sessions are not"));

        // Checked here: good news may be called that.
        let all = |sessions: Vec<Session>, vouched| SessionList { sessions, vouched };
        let verified = || session("A", SessionTrust::Verified);
        assert_eq!(
            session_lines(&all(vec![verified(), verified()], true), OwnKeys::There),
            [(Tone::Good, "All 2 sessions are verified.".to_owned())]
        );
        assert_eq!(session_lines(&list, OwnKeys::There)[0].0, Tone::Warn);
        // The server has lost the keys of this device: neither is it verified, nor are all.
        let mut this = verified();
        this.current = true;
        let there = all(vec![this.clone(), verified()], true);
        for own in [OwnKeys::Gone, OwnKeys::Lost] {
            let lines = session_lines(&there, own);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert_eq!(lines[0].0, Tone::Warn);
            assert_eq!(session_lines(&list, own).len(), 2);
            assert_eq!(trust_here(&this, own), SessionTrust::NoKeys);
            assert_eq!(trust_here(&verified(), own), SessionTrust::Verified);
        }
        assert_eq!(
            trust_here(&this, OwnKeys::SentAgain),
            SessionTrust::Verified
        );
        assert_eq!(trust_text(SessionTrust::Verified, true), "verified");
        assert_eq!(trust_tone(SessionTrust::Verified, true), Tone::Good);
        assert_eq!(trust_tone(SessionTrust::NoKeys, true), Tone::Warn);
        // Not checked here: the server's word, as that, and nothing in a good tone.
        for sessions in [
            vec![verified(), verified()],
            vec![verified(), session("B", SessionTrust::Unverified)],
            vec![verified()],
        ] {
            let lines = session_lines(&all(sessions, false), OwnKeys::There);
            assert!(
                lines.iter().all(|(tone, _)| *tone != Tone::Good),
                "{lines:?}"
            );
            assert!(
                lines[0].1.starts_with("This device is not verified"),
                "{lines:?}"
            );
            assert!(lines[1].1.contains("The server shows"), "{lines:?}");
            assert!(
                !lines.iter().any(|(_, text)| text.contains("are verified.")),
                "{lines:?}"
            );
        }
        assert_eq!(trust_text(SessionTrust::Verified, false), "says verified");
        assert_eq!(
            trust_text(SessionTrust::Unverified, false),
            "says not verified"
        );
        for trust in [SessionTrust::Verified, SessionTrust::Unverified] {
            assert_eq!(trust_tone(trust, false), Tone::Plain);
        }
        assert_eq!(trust_tone(SessionTrust::NoKeys, false), Tone::Warn);
        // No sessions at all (whatever went wrong): never "all 0 are verified".
        for vouched in [true, false] {
            assert_eq!(
                session_lines(&all(Vec::new(), vouched), OwnKeys::There),
                [(Tone::Plain, "The server lists no sessions.".to_owned())]
            );
        }

        let mut named = session("PHONE", SessionTrust::Verified);
        assert_eq!(label(&named), "PHONE");
        named.name = Some("My\u{1b}[31m phone\n".into());
        let shown = label(&named);
        assert!(shown.ends_with("(PHONE)") && !shown.contains('\u{1b}') && !shown.contains('\n'));
        named.name = Some("  ".into());
        assert_eq!(label(&named), "PHONE");
        assert_eq!(last_seen(&named), "never seen");
        named.last_seen = Some(1_700_000_000_000);
        assert!(
            last_seen(&named).starts_with("2023-11-1"),
            "{}",
            last_seen(&named)
        );
    }

    #[test]
    fn selection_follows_the_session_not_the_row() {
        let mut sessions = vec![
            session("A", SessionTrust::Verified),
            session("B", SessionTrust::Unverified),
            session("C", SessionTrust::Unverified),
        ];
        let mut popup = SessionsPopup::default();
        assert_eq!(popup.selected_index(&sessions), 0);
        popup.select(&sessions, 1);
        assert_eq!(popup.selected.as_deref(), Some("B"));
        // The list changes under it: still B.
        sessions.remove(0);
        assert_eq!(popup.selected_index(&sessions), 0);
        assert_eq!(popup.selected_session(&sessions).unwrap().device_id, "B");
        // B is gone: the first one.
        sessions.remove(0);
        assert_eq!(popup.selected_session(&sessions).unwrap().device_id, "C");
        popup.select(&[], 1);
        assert!(popup.selected_session(&[]).is_none());
    }

    #[test]
    fn debug_output_hides_what_was_typed() {
        let mut export = ExportForm::new(Path::new("/home/someone/keys.txt"));
        export.passphrase.set("hunter2");
        export.again.set("hunter2");
        let mut import = ImportForm::new();
        import.path.set("/home/someone/keys.txt");
        import.passphrase.set("hunter2");
        let mut password = LineEdit::secret();
        password.set("hunter2");
        let sign_out = SignOut {
            device_id: "PHONE".into(),
            label: "secret name".into(),
            request: None,
            password: Some(password),
            web: Some(Some("https://account.example.org".into())),
            error: None,
            on_confirm: false,
        };
        let rename = Rename {
            device_id: "PHONE".into(),
            name: LineEdit::from("secret name"),
            request: None,
            error: None,
        };
        // The popups and what the app keeps for them: which session is selected,
        // which messages were retried, why a list could not be had.
        let sessions = SessionsPopup {
            selected: Some("PHONE".into()),
            stage: SessionStage::SignOut(sign_out.clone()),
            ..SessionsPopup::default()
        };
        let keys = KeysPopup {
            stage: KeysStage::Export(export.clone()),
            ..KeysPopup::default()
        };
        let mut state = DevicesState {
            list: Some(Err("no answer from example.org".into())),
            backup: ServerBackup::Present {
                keys: 7,
                version: "backup-version-9".into(),
            },
            ..DevicesState::default()
        };
        state
            .retried
            .insert("$event-one:example.org".into(), UtdWhy::NoKey);
        // The recovery key while it is shown, and the password on the way to it.
        let shown = KeysPopup {
            stage: KeysStage::Key(crate::recovery::ShownKey::new(
                crate::matrix::RecoveryKey::new("EsTx Secr etKe y123".into()),
                false,
                false,
            )),
            ..KeysPopup::default()
        };
        let mut set_up = crate::recovery::SetUpForm::new(false, false);
        let mut typed = LineEdit::secret();
        typed.set("hunter2");
        set_up.step = crate::recovery::SetUpStep::Password {
            field: typed,
            rejected: true,
        };
        let set_up = KeysPopup {
            stage: KeysStage::SetUp(set_up),
            ..KeysPopup::default()
        };
        let text = format!(
            "{export:?}{import:?}{sign_out:?}{rename:?}{sessions:?}{keys:?}{state:?}{shown:?}\
             {set_up:?}"
        );
        for secret in [
            "EsTx",
            "Secr",
            "hunter2",
            "someone",
            "secret name",
            "example.org",
            "PHONE",
            "$event-one",
            "backup-version-9",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}
