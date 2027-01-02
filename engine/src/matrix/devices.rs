//! This account's sessions (devices), the key backup as the server has it, and room keys to and
//! from a file.
//!
//! The worker owns every SDK object here. The UI sees plain data: the list of sessions while its
//! popup is open, and the outcome of what it asked for.
//!
//! | File | Holds |
//! |---|---|
//! | `commands.rs` | what the app asks for, and the answers |
//! | `list.rs` | the list of sessions and the backup, kept up to date while the popup is open |
//! | `sign_out.rs` | signing out another session, and what the server wants for it |
//! | `recovery_key.rs` | making a recovery key, and the hint that one can be made |
//! | `key_files.rs` | room keys to and from a file |
//!
//! Here: what the UI sees, and [`Devices`], which its parts share.

mod commands;
mod key_files;
mod list;
mod recovery_key;
mod sign_out;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::event_handler::EventHandlerDropGuard;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use zeroize::Zeroizing;

use super::dehydrated::{CatchCmd, CatchOutcome, Catcher, Catching, Fetching};
use super::direct::Door;
use super::grant::{GrantStep, GrantSupport};
use super::recovery::RecoveryOutcome;
use super::sync_back::SyncBack;
use crate::rt::{AbortHandle, JoinHandle, JoinSet};

#[cfg(test)]
pub(super) use list::{Keyless, list};
#[cfg(test)]
pub(super) use recovery_key::{new_recovery_key, set_up_recovery};
pub(super) use sign_out::{offered, password_offered};

// ----- what the UI sees ---------------------------------------------------------------

/// Whether the account's cross-signing identity vouches for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTrust {
    /// Signed by the account's cross-signing identity.
    Verified,
    /// Has encryption keys, but they are not signed.
    Unverified,
    /// The server lists the session, but it has published no encryption keys: it
    /// cannot be verified (and cannot read encrypted messages).
    NoKeys,
}

/// One login of this account, as the server lists it.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    pub device_id: String,
    /// The name its owner (or its program) gave it. Anyone with access to the
    /// account can set it: it proves nothing.
    pub name: Option<String>,
    /// When the server last heard from it, in milliseconds since 1970.
    pub last_seen: Option<u64>,
    pub last_ip: Option<String>,
    /// The session this program runs in.
    pub current: bool,
    pub trust: SessionTrust,
}

/// Never prints the name or the address.
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session(current: {}, {:?})", self.current, self.trust)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SessionList {
    /// This session first, then the others, most recently seen first.
    pub sessions: Vec<Session>,
    /// This device trusts the account's cross-signing identity, so "verified" above
    /// was checked here. Without, it only repeats what the server says.
    pub vouched: bool,
}

impl std::fmt::Debug for SessionList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SessionList({} sessions, vouched: {})",
            self.sessions.len(),
            self.vouched
        )
    }
}

/// The backup of message keys, as the server has it (whether or not this device can
/// use it).
#[derive(Clone, PartialEq, Eq, Default)]
pub enum ServerBackup {
    /// Not asked yet, or the server could not be reached: nothing is known.
    #[default]
    Unknown,
    Missing,
    Present {
        /// How many message keys it holds.
        keys: u64,
        /// Which backup it is. (Which one this device uploads to cannot be compared
        /// with it: matrix-sdk 0.21.0 keeps its backup version to itself.)
        version: String,
    },
}

/// Which backup it is and how much it holds says something about the account: not
/// for a log.
impl std::fmt::Debug for ServerBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Missing => "Missing",
            Self::Present { .. } => "Present",
        })
    }
}

/// What this device's uploads to the backup are doing, as far as was seen while the
/// popup was open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackupUpload {
    /// Nothing was reported yet.
    #[default]
    Unknown,
    /// Nothing waits to be uploaded.
    Idle,
    Uploading {
        done: usize,
        total: usize,
    },
    /// The last upload failed; the SDK tries again later.
    Failed,
}

pub enum DevicesCmd {
    /// The sessions popup (or the key backup popup) opened (with a number, which the
    /// news for it quotes) or closed. While open, [`DevicesEvent::List`] and
    /// [`DevicesEvent::Backup`] are sent, at once and on every change.
    Watch(Option<u64>),
    Rename {
        request: u64,
        device_id: String,
        name: String,
    },
    /// Sign out another session. Tried without a password first; servers then say
    /// what they want.
    SignOut {
        request: u64,
        device_id: String,
        password: Option<Zeroizing<String>>,
    },
    /// Write all message keys of this device to a new file, encrypted with the
    /// passphrase.
    ExportKeys {
        request: u64,
        path: PathBuf,
        passphrase: Zeroizing<String>,
    },
    ImportKeys {
        request: u64,
        path: PathBuf,
        passphrase: Zeroizing<String>,
    },
    /// Set up key backup and recovery, with the account's cross-signing identity if it
    /// has none. Tried without a password first; servers then say what they want.
    SetUpRecovery {
        request: u64,
        password: Option<Zeroizing<String>>,
    },
    /// Make a new recovery key (on a verified device that has every secret).
    ResetRecoveryKey {
        request: u64,
        /// Said yes to losing the messages caught while logged out that this device cannot
        /// fetch ([`RecoveryOutcome::LosesCaught`]).
        may_lose: bool,
    },
    /// Catch messages while logged out: turn it on or off, or fetch them now.
    Catch { request: u64, command: CatchCmd },
    /// Whether what is sent after a logout is caught: asked with the question before one.
    CatchesAfterLogout { request: u64 },
    /// Write the recovery key file, `text` whole, into `dir` under `name` (or a free
    /// name next to it): private, never over another file.
    SaveRecoveryKey {
        request: u64,
        dir: PathBuf,
        name: String,
        text: Zeroizing<String>,
    },
    /// Whether this login can add a device with a QR code.
    GrantSupport { request: u64 },
    /// Make a QR code that logs in another device, and see that through. One at a time:
    /// one under way ends.
    Grant { request: u64 },
    /// The two digits the other device shows, as the user typed them.
    GrantDigits { request: u64, digits: u8 },
    /// End it. (An approval already given in the browser stands.)
    GrantCancel { request: u64 },
    /// The hint to set up recovery was answered: not offered again on this login.
    DismissRecoveryHint,
    /// The user said the recovery key is saved (or that they have it): the next start
    /// no longer offers a new one.
    KeyConfirmed,
}

/// Never prints a password, a passphrase, a path, a name, a recovery key or the digits
/// that let a device in.
impl std::fmt::Debug for DevicesCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Watch(watch) => write!(f, "Watch({watch:?})"),
            Self::Rename { request, .. } => write!(f, "Rename({request})"),
            Self::SignOut {
                request, password, ..
            } => write!(f, "SignOut({request}, password: {})", password.is_some()),
            Self::ExportKeys { request, .. } => write!(f, "ExportKeys({request})"),
            Self::ImportKeys { request, .. } => write!(f, "ImportKeys({request})"),
            Self::SetUpRecovery { request, password } => write!(
                f,
                "SetUpRecovery({request}, password: {})",
                password.is_some()
            ),
            Self::ResetRecoveryKey { request, may_lose } => {
                write!(f, "ResetRecoveryKey({request}, may lose: {may_lose})")
            }
            Self::Catch { request, command } => write!(f, "Catch({request}, {command:?})"),
            Self::CatchesAfterLogout { request } => write!(f, "CatchesAfterLogout({request})"),
            Self::SaveRecoveryKey { request, .. } => write!(f, "SaveRecoveryKey({request})"),
            Self::GrantSupport { request } => write!(f, "GrantSupport({request})"),
            Self::Grant { request } => write!(f, "Grant({request})"),
            Self::GrantDigits { request, .. } => write!(f, "GrantDigits({request})"),
            Self::GrantCancel { request } => write!(f, "GrantCancel({request})"),
            Self::DismissRecoveryHint => f.write_str("DismissRecoveryHint"),
            Self::KeyConfirmed => f.write_str("KeyConfirmed"),
        }
    }
}

/// How signing out another session went.
#[derive(Clone, PartialEq, Eq)]
pub enum SignOutOutcome {
    Done,
    /// The server wants the account password.
    NeedsPassword,
    /// The password given was not accepted. Nothing was tried again.
    WrongPassword,
    /// The server takes no password for this (single sign-on, or an account managed
    /// by an authentication service). `url` is its page for ending that session, if
    /// it names one.
    Web {
        url: Option<String>,
    },
    Failed(String),
}

impl std::fmt::Debug for SignOutOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Done => f.write_str("Done"),
            Self::NeedsPassword => f.write_str("NeedsPassword"),
            Self::WrongPassword => f.write_str("WrongPassword"),
            Self::Web { url } => write!(f, "Web(url: {})", url.is_some()),
            // The reason can name a session or a server.
            Self::Failed(_) => f.write_str("Failed"),
        }
    }
}

pub enum DevicesEvent {
    List {
        /// The [`DevicesCmd::Watch`] this is news for.
        watch: u64,
        list: Result<SessionList, String>,
    },
    Backup {
        watch: u64,
        server: ServerBackup,
        upload: BackupUpload,
    },
    /// Whether messages are caught while logged out: for the open popup, as the two above.
    Catching { watch: u64, state: Catching },
    /// The answer to [`DevicesCmd::Catch`].
    Catch { request: u64, outcome: CatchOutcome },
    /// The answer to [`DevicesCmd::CatchesAfterLogout`]: false also where the server could
    /// not be asked.
    CatchesAfterLogout { request: u64, caught: bool },
    /// News of what was caught being fetched.
    Fetching(Fetching),
    Renamed {
        request: u64,
        result: Result<(), String>,
    },
    SignedOut {
        request: u64,
        outcome: SignOutOutcome,
    },
    /// How many keys were written, and where.
    Exported {
        request: u64,
        result: Result<(usize, PathBuf), String>,
    },
    /// How many keys were new to this device, and how many the file held.
    Imported {
        request: u64,
        result: Result<(usize, usize), String>,
    },
    /// The answer to [`DevicesCmd::SetUpRecovery`] or [`DevicesCmd::ResetRecoveryKey`].
    Recovery {
        request: u64,
        outcome: RecoveryOutcome,
    },
    /// Where the recovery key file was written.
    RecoveryKeySaved {
        request: u64,
        result: Result<PathBuf, String>,
    },
    /// The answer to [`DevicesCmd::GrantSupport`].
    GrantSupport { request: u64, support: GrantSupport },
    /// How far the [`DevicesCmd::Grant`] has come.
    Grant { request: u64, step: GrantStep },
    /// The account has neither recovery nor a key backup, and the hint to set them up
    /// was not put away on this login: the app may offer it. At most once a session.
    RecoveryHint,
    /// Recovery was set up (or a new key made) on this login, and the app ended before
    /// the user said the key was saved: the app offers a new key. At most once a
    /// session.
    KeyUnconfirmed,
}

/// Never prints a path or a name.
impl std::fmt::Debug for DevicesEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::List {
                watch,
                list: Ok(list),
            } => write!(f, "List({watch}, {list:?})"),
            Self::List { watch, .. } => write!(f, "List({watch}, failed)"),
            Self::Backup {
                watch,
                server,
                upload,
            } => {
                let server = match server {
                    ServerBackup::Unknown => "unknown",
                    ServerBackup::Missing => "missing",
                    ServerBackup::Present { .. } => "present",
                };
                write!(f, "Backup({watch}, {server}, {upload:?})")
            }
            Self::Catching { watch, state } => write!(f, "Catching({watch}, {state:?})"),
            Self::Catch { request, outcome } => write!(f, "Catch({request}, {outcome:?})"),
            Self::CatchesAfterLogout { request, caught } => {
                write!(f, "CatchesAfterLogout({request}, {caught})")
            }
            Self::Fetching(news) => write!(f, "Fetching({news:?})"),
            Self::Renamed { request, result } => {
                write!(f, "Renamed({request}, ok: {})", result.is_ok())
            }
            Self::SignedOut { request, outcome } => write!(f, "SignedOut({request}, {outcome:?})"),
            Self::Exported { request, result } => {
                write!(f, "Exported({request}, ok: {})", result.is_ok())
            }
            Self::Imported { request, result } => {
                write!(f, "Imported({request}, ok: {})", result.is_ok())
            }
            Self::Recovery { request, outcome } => write!(f, "Recovery({request}, {outcome:?})"),
            Self::RecoveryKeySaved { request, result } => {
                write!(f, "RecoveryKeySaved({request}, ok: {})", result.is_ok())
            }
            Self::GrantSupport { request, support } => {
                write!(f, "GrantSupport({request}, {support:?})")
            }
            Self::Grant { request, step } => write!(f, "Grant({request}, {step:?})"),
            Self::RecoveryHint => f.write_str("RecoveryHint"),
            Self::KeyUnconfirmed => f.write_str("KeyUnconfirmed"),
        }
    }
}

// ----- the worker side ----------------------------------------------------------------

/// Lives as long as a session.
pub struct Devices {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    watcher: Option<JoinHandle<()>>,
    /// Asks the watcher to look again.
    refresh: Arc<Notify>,
    tasks: JoinSet<()>,
    imported_tx: UnboundedSender<()>,
    imported_rx: UnboundedReceiver<()>,
    /// Looks after the device that catches messages while the account is logged out.
    /// Not for `serve` ([`WorkerOptions::catch_messages`](super::WorkerOptions::catch_messages)).
    catcher: Option<Catcher>,
    /// Hears of changes to it that were made elsewhere.
    listening: Option<EventHandlerDropGuard>,
    /// How long one request the popup waits on may take ([`super::requests::STEP`];
    /// shorter in tests). The browser's SDK bounds none of them.
    budget: Duration,
    /// The device that is being added with a QR code.
    granting: Option<Granting>,
    /// How long its code is good for ([`grant::PATIENCE`]; shorter in tests).
    ///
    /// [`grant::PATIENCE`]: super::grant::PATIENCE
    patience: Duration,
    /// Closed while another page has the stores: nobody asks for keys then.
    door: Door,
    /// Tells the watcher that the sync is back.
    sync_back: SyncBack,
}

/// An exchange with another device that is under way (or has ended by itself).
struct Granting {
    request: u64,
    task: AbortHandle,
    digits: UnboundedSender<u8>,
}

#[cfg(test)]
mod on_a_server;

#[cfg(test)]
mod tests;
