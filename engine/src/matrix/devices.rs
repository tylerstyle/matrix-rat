//! This account's sessions (devices), the key backup as the server has it, and room
//! keys to and from a file.
//!
//! The worker owns every SDK object here. The UI sees plain data: the list of sessions
//! while its popup is open, and the outcome of what it asked for.

use std::collections::HashSet;
#[cfg(not(target_family = "wasm"))]
use std::ffi::OsStr;
use std::future::{Future, pending};
#[cfg(not(target_family = "wasm"))]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::config::RequestConfig;
use matrix_sdk::encryption::backups::UploadState;
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::encryption::{KeyExportError, RoomKeyImportError};
use matrix_sdk::event_handler::EventHandlerDropGuard;
use matrix_sdk::ruma::api::client::backup::get_latest_backup_info;
use matrix_sdk::ruma::api::client::device::delete_devices;
use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::{
    AccountManagementActionData, DeviceDeleteData,
};
use matrix_sdk::ruma::api::client::uiaa::{
    AuthData, AuthType, MatrixUserIdentifier, Password, UiaaInfo, UserIdentifier,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::{DeviceId, OwnedDeviceId};
use matrix_sdk::{AuthApi, Client, HttpError, SendOutsideWasm};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zeroize::Zeroizing;

use super::answer::{self, Listener as _, afterwards, answer, caught};
use super::crypto_handle::CryptoHandle;
use super::dehydrated::{BeforeNewKey, CatchCmd, CatchOutcome, Catcher, Catching, Fetching, Rest};
use super::direct::{Blocked, Door, Unsaid};
use super::grant::{self, GrantEnd, GrantStep, GrantSupport};
use super::recovery::new_key::{self, Made, Which};
use super::recovery::{self, RecoveryKey, RecoveryOutcome};
use super::{MatrixEvent, WorkerOptions, requests};
use crate::rt::{self, AbortHandle, JoinHandle, JoinSet};
use crate::time::Instant;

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

/// While the popup is open the list is also fetched this often: nothing tells when a
/// session was last seen, and a session that was removed elsewhere is only noticed
/// at once when the SDK reports it by itself (see [`watch`]).
const POLL: Duration = Duration::from_secs(30);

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
    /// Not for `serve` ([`WorkerOptions::catch_messages`]).
    catcher: Option<Catcher>,
    /// Hears of changes to it that were made elsewhere.
    listening: Option<EventHandlerDropGuard>,
    /// How long one request the popup waits on may take ([`super::requests::STEP`];
    /// shorter in tests). The browser's SDK bounds none of them.
    budget: Duration,
    /// The device that is being added with a QR code.
    granting: Option<Granting>,
    /// How long its code is good for ([`grant::PATIENCE`]; shorter in tests).
    patience: Duration,
    /// Closed while another page has the stores: nobody asks for keys then.
    door: Door,
}

/// An exchange with another device that is under way (or has ended by itself).
struct Granting {
    request: u64,
    task: AbortHandle,
    digits: UnboundedSender<u8>,
}

impl Devices {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        let (imported_tx, imported_rx) = unbounded_channel();
        Self {
            client,
            events,
            watcher: None,
            refresh: Arc::new(Notify::new()),
            tasks: JoinSet::new(),
            imported_tx,
            imported_rx,
            catcher: None,
            listening: None,
            budget: requests::STEP,
            granting: None,
            patience: grant::PATIENCE,
            door: Door::default(),
        }
    }

    /// With the session's door (the default never closes).
    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    /// Looks after the device that catches messages while the account is logged out, from
    /// now to the end of the session. Off (nothing is asked of the server) until the user
    /// turns it on.
    pub fn catch_messages(&mut self, crypto: &CryptoHandle, options: &WorkerOptions) {
        if !options.catch_messages {
            return;
        }
        let catcher = Catcher::new(
            self.client.clone(),
            self.door.clone(),
            crypto.clone(),
            self.events.clone(),
            self.refresh.clone(),
            self.imported_tx.clone(),
        );
        self.listening = Some(catcher.listen());
        self.catcher = Some(catcher.clone());
        self.tasks.spawn(async move {
            crate::reply_guard::supervise_background_loop(
                "devices::look_after_catcher",
                move || catcher.clone().look_after(),
            )
            .await;
        });
    }

    /// To be run once the recovery key was accepted on this device: fetches what was
    /// caught while the account was logged out, if it has that on.
    pub(super) fn after_recovery(
        &self,
        recovery_key: RecoveryKey,
    ) -> impl Future<Output = ()> + SendOutsideWasm + use<> {
        let catcher = self.catcher.clone();
        async move {
            if let Some(catcher) = catcher {
                catcher.after_recovery(&recovery_key).await;
            }
        }
    }

    /// Resolves each time keys were imported from a file: what is on screen may be
    /// readable now.
    pub async fn next_imported(&mut self) {
        if self.imported_rx.recv().await.is_none() {
            pending::<()>().await;
        }
    }

    pub fn handle(&mut self, command: DevicesCmd) {
        while self.tasks.try_join_next().is_some() {}
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let (door, budget) = (self.door.clone(), self.budget);
        match command {
            DevicesCmd::Watch(watch_id) => {
                if let Some(old) = self.watcher.take() {
                    old.abort();
                }
                if let Some(id) = watch_id {
                    let ended = DevicesEvent::List {
                        watch: id,
                        list: Err("Session updates stopped unexpectedly.".to_owned()),
                    };
                    self.watcher = Some(rt::spawn(answer::watch(
                        "devices::watch",
                        events.clone(),
                        MatrixEvent::Devices(ended),
                        watch(
                            client,
                            door,
                            self.catcher.clone(),
                            events,
                            refresh,
                            id,
                            budget,
                        ),
                    )));
                }
            }
            DevicesCmd::Rename {
                request,
                device_id,
                name,
            } => {
                let failed = |why: String| Err(format!("Could not rename the session: {why}"));
                self.change(
                    "devices::rename",
                    move |result| DevicesEvent::Renamed { request, result },
                    Err("Could not rename the session".to_owned()),
                    async move {
                        let device: OwnedDeviceId = device_id.into();
                        let renaming = client.rename_device(&device, name.trim());
                        let result = match rt::timeout(budget, renaming).await {
                            Ok(Ok(_)) => Ok(()),
                            Ok(Err(err)) => failed(err.to_string()),
                            Err(_) => failed(requests::TOO_SLOW.to_owned()),
                        };
                        // (What went wrong is told to the user; its text can name
                        // sessions and servers and stays out of the log.)
                        if result.is_err() {
                            tracing::warn!("a session could not be renamed");
                        }
                        result
                    },
                );
            }
            DevicesCmd::SignOut {
                request,
                device_id,
                password,
            } => {
                self.change(
                    "devices::sign_out",
                    move |outcome| DevicesEvent::SignedOut { request, outcome },
                    SignOutOutcome::Failed("Could not sign out the session".to_owned()),
                    async move {
                        // Natively each request ends with the client's timeout; the
                        // browser's SDK has none, so the wait is bounded here: the two
                        // requests of a sign-out with a password.
                        let outcome = rt::timeout(
                            budget.saturating_mul(2),
                            sign_out(&client, &device_id, password),
                        )
                        .await
                        .unwrap_or_else(|_| {
                            SignOutOutcome::Failed(format!(
                                "Could not sign the session out: {}",
                                requests::TOO_SLOW
                            ))
                        });
                        if matches!(outcome, SignOutOutcome::Failed(_)) {
                            tracing::warn!("a session could not be signed out");
                        }
                        if outcome == SignOutOutcome::Done {
                            // The crypto store forgets the device when the keys are
                            // fetched again.
                            own_keys_again(&client, &door, budget).await;
                        }
                        outcome
                    },
                );
            }
            DevicesCmd::ExportKeys {
                request,
                path,
                passphrase,
            } => {
                self.answer(
                    "devices::export_keys",
                    move |result| DevicesEvent::Exported { request, result },
                    Err("Could not export the message keys".to_owned()),
                    async move {
                        let result = export_keys(&client, path, passphrase).await;
                        // (The reason names the file; it is shown, not logged.)
                        if result.is_err() {
                            tracing::warn!("the message keys could not be exported");
                        }
                        result
                    },
                );
            }
            DevicesCmd::ImportKeys {
                request,
                path,
                passphrase,
            } => {
                let imported = self.imported_tx.clone();
                // (Looked at again: a backup takes the new keys up.)
                self.change(
                    "devices::import_keys",
                    move |result| DevicesEvent::Imported { request, result },
                    Err("Could not import the message keys".to_owned()),
                    async move {
                        let result = import_keys(&client, path, passphrase).await;
                        match &result {
                            Ok(_) => {
                                let _ = imported.send(());
                            }
                            Err(_) => {
                                tracing::warn!("the message keys could not be imported")
                            }
                        }
                        result
                    },
                );
            }
            DevicesCmd::SetUpRecovery { request, password } => {
                let catcher = self.catcher.clone();
                self.new_key(request, async move {
                    set_up_recovery(&client, &door, catcher.as_ref(), password).await
                });
            }
            DevicesCmd::ResetRecoveryKey { request, may_lose } => {
                let catcher = self.catcher.clone();
                self.new_key(request, async move {
                    new_recovery_key(&client, catcher.as_ref(), may_lose).await
                });
            }
            DevicesCmd::Catch { request, command } => {
                let catcher = self.catcher.clone();
                self.change(
                    "devices::catch",
                    move |outcome| DevicesEvent::Catch { request, outcome },
                    CatchOutcome::Failed(CATCH_FAILED.to_owned()),
                    async move {
                        match catcher {
                            Some(catcher) => catcher.handle(command).await,
                            None => CatchOutcome::Failed(CATCH_FAILED.to_owned()),
                        }
                    },
                );
            }
            DevicesCmd::CatchesAfterLogout { request } => {
                let catcher = self.catcher.clone();
                self.answer(
                    "devices::catches_after_logout",
                    move |caught| DevicesEvent::CatchesAfterLogout { request, caught },
                    false,
                    async move {
                        match catcher {
                            Some(catcher) => catcher.catches().await,
                            None => false,
                        }
                    },
                );
            }
            DevicesCmd::SaveRecoveryKey {
                request,
                dir,
                name,
                text,
            } => {
                self.answer(
                    "devices::save_recovery_key",
                    move |result| DevicesEvent::RecoveryKeySaved { request, result },
                    Err("Could not save the recovery key.".to_owned()),
                    recovery::save_key(dir, name, text),
                );
            }
            DevicesCmd::GrantSupport { request } => {
                self.answer(
                    "devices::grant_support",
                    move |support| DevicesEvent::GrantSupport { request, support },
                    GrantSupport::Unknown,
                    async move { grant::support(&client, budget).await },
                );
            }
            DevicesCmd::Grant { request } => {
                self.stop_granting();
                let (digits, typed) = unbounded_channel();
                let patience = self.patience;
                let task = self.change(
                    "devices::grant",
                    move |step| DevicesEvent::Grant { request, step },
                    GrantStep::Ended(GrantEnd::Failed),
                    async move {
                        // Each step on the way; the last one is the answer.
                        let tell = |step| {
                            events.tell(MatrixEvent::Devices(DevicesEvent::Grant { request, step }))
                        };
                        let end = grant::run(&client, typed, budget, patience, &tell).await;
                        if end == GrantStep::Done {
                            tracing::info!("a device was added with a QR code");
                            // So that the list shows the new device's keys.
                            own_keys_again(&client, &door, budget).await;
                        }
                        end
                    },
                );
                self.granting = Some(Granting {
                    request,
                    task,
                    digits,
                });
            }
            DevicesCmd::GrantDigits { request, digits } => {
                if let Some(granting) = &self.granting
                    && granting.request == request
                {
                    let _ = granting.digits.send(digits);
                }
            }
            DevicesCmd::GrantCancel { request } => {
                if self
                    .granting
                    .as_ref()
                    .is_some_and(|granting| granting.request == request)
                {
                    self.stop_granting();
                    // It may have come in all the same.
                    refresh.notify_one();
                }
            }
            DevicesCmd::DismissRecoveryHint => {
                self.tasks.spawn(async move {
                    recovery::dismiss_hint(&client).await;
                });
            }
            DevicesCmd::KeyConfirmed => {
                self.tasks.spawn(async move {
                    recovery::key_confirmed(&client).await;
                });
            }
        }
    }

    /// A shorter time for the code to be used in.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn set_patience(&mut self, patience: Duration) {
        self.patience = patience;
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn is_granting(&self) -> bool {
        self.granting.is_some()
    }

    /// Drops the exchange with another device, if one is under way: the SDK's future with
    /// it, wherever it was.
    fn stop_granting(&mut self) {
        if let Some(granting) = self.granting.take() {
            granting.task.abort();
        }
    }

    /// Does `work` in a task of its own, and tells what came of it.
    fn answer<R: SendOutsideWasm + 'static>(
        &mut self,
        label: &'static str,
        event: impl FnOnce(R) -> DevicesEvent + SendOutsideWasm + 'static,
        panicked: R,
        work: impl Future<Output = R> + SendOutsideWasm + 'static,
    ) -> AbortHandle {
        let event = |result| MatrixEvent::Devices(event(result));
        let events = self.events.clone();
        self.tasks
            .spawn(answer(label, events, event, panicked, work))
    }

    /// [`Self::answer`] for work that changes something: the list of sessions and the state of
    /// the recovery are looked at again then. Whatever came of it, as a change that failed or
    /// panicked may have reached the server.
    fn change<R: SendOutsideWasm + 'static>(
        &mut self,
        label: &'static str,
        event: impl FnOnce(R) -> DevicesEvent + SendOutsideWasm + 'static,
        panicked: R,
        work: impl Future<Output = R> + SendOutsideWasm + 'static,
    ) -> AbortHandle {
        let event = |result| MatrixEvent::Devices(event(result));
        let answered = answer(label, self.events.clone(), event, panicked, work);
        let refresh = self.refresh.clone();
        self.tasks.spawn(async move {
            answered.await;
            refresh.notify_one();
        })
    }

    /// Has `making` make a recovery key, and gives it to the user. What is left to do for the
    /// messages caught while the account is logged out comes after that: nobody waits for it,
    /// and a panic there answers nothing a second time, over the key on the screen.
    ///
    /// The limits and the catches are inside of `making`, where they cannot come between the user
    /// and a key that is made already ([`recovery::new_key`]): none belongs here.
    fn new_key(
        &mut self,
        request: u64,
        making: impl Future<Output = Made<Rest>> + SendOutsideWasm + 'static,
    ) {
        let (events, refresh) = (self.events.clone(), self.refresh.clone());
        let catcher = self.catcher.clone();
        self.tasks.spawn(async move {
            let (outcome, rest) = making.await.told();
            events.tell(MatrixEvent::Devices(DevicesEvent::Recovery {
                request,
                outcome,
            }));
            refresh.notify_one();
            if let (Some(catcher), Some(rest)) = (catcher, rest) {
                caught("devices::after_recovery_key", (), catcher.finish(rest)).await;
            }
        });
    }

    /// Finds out, once, whether the app may offer to set up recovery: tells it with
    /// [`DevicesEvent::RecoveryHint`] if so. Not for a worker without a screen
    /// (`serve`'s, [`WorkerOptions::recovery_hint`]): it neither asks nor waits.
    pub fn offer_recovery_hint(&mut self, options: &WorkerOptions) {
        if !options.recovery_hint {
            return;
        }
        let client = self.client.clone();
        let events = self.events.clone();
        self.tasks.spawn(async move {
            // A key nobody may have comes first: the hint is for an account without
            // recovery.
            if recovery::key_unconfirmed(&client).await {
                let _ = events.send(MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed));
            } else if recovery::hint_wanted(&client).await {
                let _ = events.send(MatrixEvent::Devices(DevicesEvent::RecoveryHint));
            }
        });
    }

    pub fn stop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.tasks.abort_all();
        self.listening = None;
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Fetches the keys of the account's devices, one of which has gone or come. That it has is told
/// whatever becomes of this.
async fn own_keys_again(client: &Client, door: &Door, budget: Duration) {
    let fetching = async {
        if let Some(user) = client.user_id() {
            let _ = door.ask_for_identity(client, user, budget).await;
        }
    };
    afterwards("devices::own_keys_again", budget, fetching).await;
}

const CATCH_FAILED: &str = "Something went wrong on this device.";

/// Sets up key backup and recovery, and has what an earlier recovery left of the messages caught
/// while the account is logged out cleared away once the user has the key.
pub(super) async fn set_up_recovery(
    client: &Client,
    door: &Door,
    catcher: Option<&Catcher>,
    password: Option<Zeroizing<String>>,
) -> Made<Rest> {
    let before = recovery::ready_to_set_up(client, door, password);
    new_key::make(client, Which::First, before, |_, ()| async move {
        let rest = match catcher {
            Some(catcher) => Some(catcher.after_set_up().await),
            None => None,
        };
        (true, rest)
    })
    .await
}

/// Makes a new recovery key, with what it means for the messages caught while the account
/// is logged out: the secret that opens them goes under the new key and off the old one.
/// Where this device cannot open them, they are only given up if `may_lose` says so.
pub(super) async fn new_recovery_key(
    client: &Client,
    catcher: Option<&Catcher>,
    may_lose: bool,
) -> Made<Rest> {
    let before = async {
        let caught = match catcher {
            Some(catcher) => catcher.before_new_key().await,
            None => Ok(BeforeNewKey::Off),
        };
        let caught = match caught {
            Ok(BeforeNewKey::Lose { holds: true }) if !may_lose => {
                return Err(RecoveryOutcome::LosesCaught);
            }
            Ok(caught) => caught,
            Err(failed) => return Err(RecoveryOutcome::Failed(failed.to_owned())),
        };
        recovery::ready_for_another(client).await?;
        Ok(caught)
    };
    new_key::make(client, Which::Another, before, |key, caught| async move {
        let Some(catcher) = catcher else {
            return (true, None);
        };
        let (done, rest) = catcher.after_new_key(&key, caught).await;
        if !done {
            tracing::warn!(
                "the secret of the stored device is not under the new recovery key alone"
            );
        }
        (done, rest)
    })
    .await
}

/// Sends the list of sessions and the state of the backup, now and whenever they may
/// have changed, until it is aborted. Everything it sends carries `id`.
///
/// What makes it look again: news about this account's devices from the SDK; a
/// change of the backup's state; a request from this module after it changed
/// something; and the clock ([`POLL`]). The SDK's device stream has no entry for a
/// device that was removed: a removal shows there, if at all, as an update that
/// names no device (`DeviceChanges::deleted` is not passed on), so such an update
/// makes it look too. A removal that arrives together with other people's device
/// news is not recognisable and waits for the clock.
async fn watch(
    client: Client,
    door: Door,
    catcher: Option<Catcher>,
    events: crate::matrix::MatrixEventTx,
    refresh: Arc<Notify>,
    id: u64,
    budget: Duration,
) {
    let Some(user_id) = client.user_id().map(ToOwned::to_owned) else {
        return;
    };
    let encryption = client.encryption();
    let backups = encryption.backups();
    let mut devices = encryption.devices_stream().await.ok().map(Box::pin);
    let mut backup_states = Box::pin(backups.state_stream());
    let mut uploads = Box::pin(backups.wait_for_steady_state().subscribe_to_progress());
    let mut keyless = Keyless::default();
    let mut last_list = None;
    let mut last_backup = None;
    let mut last_catching = None;
    let mut server = ServerBackup::Unknown;
    let mut upload = BackupUpload::Unknown;
    let mut fetch = true;
    loop {
        if fetch {
            // Each look within its budget: one that is never answered would leave the
            // popup at "loading" for good (in the browser nothing else ends it).
            let now = rt::timeout(budget, list(&client, &door, &mut keyless, budget))
                .await
                .unwrap_or_else(|_| {
                    Err(format!(
                        "Could not load the sessions: {}",
                        requests::TOO_SLOW
                    ))
                });
            if last_list.as_ref() != Some(&now) {
                let _ = events.send(MatrixEvent::Devices(DevicesEvent::List {
                    watch: id,
                    list: now.clone(),
                }));
                last_list = Some(now);
            }
            server = rt::timeout(budget, server_backup(&client))
                .await
                .unwrap_or_default();
            if let Some(catcher) = &catcher {
                let now = rt::timeout(budget, catcher.state())
                    .await
                    .unwrap_or_default();
                if last_catching != Some(now) {
                    let _ = events.send(MatrixEvent::Devices(DevicesEvent::Catching {
                        watch: id,
                        state: now,
                    }));
                    last_catching = Some(now);
                }
            }
        }
        let now = (server.clone(), upload);
        if last_backup.as_ref() != Some(&now) {
            let _ = events.send(MatrixEvent::Devices(DevicesEvent::Backup {
                watch: id,
                server: server.clone(),
                upload,
            }));
            last_backup = Some(now);
        }
        let poll = rt::sleep(POLL);
        tokio::pin!(poll);
        fetch = loop {
            tokio::select! {
                Some(updates) = async {
                    match devices.as_mut() {
                        Some(stream) => stream.next().await,
                        None => pending().await,
                    }
                } => {
                    let ours = updates.new.contains_key(&user_id)
                        || updates.changed.contains_key(&user_id);
                    let maybe_removal = updates.new.is_empty() && updates.changed.is_empty();
                    if ours || maybe_removal {
                        break true;
                    }
                }
                Some(_) = backup_states.next() => break true,
                Some(state) = uploads.next() => {
                    let now = match state {
                        Ok(UploadState::Idle | UploadState::Done) => BackupUpload::Idle,
                        Ok(UploadState::Uploading(counts)) => BackupUpload::Uploading {
                            done: counts.backed_up,
                            total: counts.total,
                        },
                        Ok(UploadState::Error) => BackupUpload::Failed,
                        // Reports were missed; the next one tells.
                        Err(_) => upload,
                    };
                    if now != upload {
                        // Finished uploads change the server's count; the steps on
                        // the way there are only shown.
                        let finished = now == BackupUpload::Idle;
                        upload = now;
                        break finished;
                    }
                }
                () = refresh.notified() => break true,
                // (It may be down already: the page was frozen, and has gone on.)
                () = door.while_fenced(), if keyless.is_cut_short => break true,
                () = &mut poll => break true,
            }
        };
        if fetch {
            // Changes tend to come in groups.
            rt::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// The sessions of which the store has no keys, from one look at them to the next.
#[derive(Default)]
pub(super) struct Keyless {
    /// Their keys were asked for. Each is asked about once, so that a session that simply
    /// has no keys (a bot, a bridge, an old web login) costs one request, not one per look.
    pub(super) asked: HashSet<OwnedDeviceId>,
    /// The write fence cut the question of the last look short: that one was not asked.
    is_cut_short: bool,
}

/// The account's sessions as the server lists them, each with what the crypto store
/// knows about its keys. It is asked for those of which the store has none, unless they are
/// among the `keyless` that were asked about before.
///
/// The caller waits for `budget`. The list is there also where nobody answers for the keys in time.
pub(super) async fn list(
    client: &Client,
    door: &Door,
    keyless: &mut Keyless,
    budget: Duration,
) -> Result<SessionList, String> {
    let began = Instant::now();
    keyless.is_cut_short = false;
    let (Some(user_id), Some(own)) = (client.user_id(), client.device_id()) else {
        return Err("Not logged in".to_owned());
    };
    let response = client
        .devices()
        .await
        .map_err(|err| format!("Could not load the sessions: {err}"))?;
    let encryption = client.encryption();
    let mut known = encryption.get_user_devices(user_id).await.ok();
    let without: Vec<OwnedDeviceId> = response
        .devices
        .iter()
        .filter(|device| {
            known
                .as_ref()
                .is_none_or(|known| known.get(&device.device_id).is_none())
        })
        .map(|device| device.device_id.clone())
        .collect();
    if without.iter().any(|device| !keyless.asked.contains(device)) {
        // The store hears of a new device with a later sync; ask for the keys now, so
        // that a session is not shown as having none while they are on their way.
        let asks = || {
            // (The other half of what is left is for the stores.)
            let limit = budget.saturating_sub(began.elapsed()) / 2;
            door.ask_for_identity(client, user_id, limit)
        };
        let told = door.unless_fenced(asks).await;
        let told = told.unwrap_or_else(|blocked| Err(Unsaid::Blocked(blocked)));
        if let Err(unsaid) = &told {
            tracing::debug!(why = %unsaid.why(), "could not fetch our own keys");
        }
        keyless.is_cut_short = matches!(told, Err(Unsaid::Blocked(Blocked::Fenced)));
        if !matches!(told, Err(Unsaid::Blocked(_))) {
            keyless.asked.extend(without);
        }
        known = encryption.get_user_devices(user_id).await.ok();
    }
    let vouched = matches!(
        encryption.get_user_identity(user_id).await,
        Ok(Some(identity)) if identity.is_verified()
    );
    let mut sessions: Vec<Session> = response
        .devices
        .into_iter()
        .filter_map(|device| {
            let keys = known
                .as_ref()
                .and_then(|known| known.get(&device.device_id));
            // Not a login: a place where messages wait for a device to come.
            if keys.as_ref().is_some_and(|keys| keys.is_dehydrated()) {
                return None;
            }
            let trust = match &keys {
                Some(keys) if keys.is_cross_signed_by_owner() => SessionTrust::Verified,
                Some(_) => SessionTrust::Unverified,
                None => SessionTrust::NoKeys,
            };
            Some(Session {
                current: device.device_id == own,
                device_id: device.device_id.to_string(),
                name: device.display_name.filter(|name| !name.trim().is_empty()),
                last_seen: device.last_seen_ts.map(|at| u64::from(at.get())),
                last_ip: device.last_seen_ip.filter(|ip| !ip.trim().is_empty()),
                trust,
            })
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.current
            .cmp(&a.current)
            .then(b.last_seen.cmp(&a.last_seen))
            .then(a.device_id.cmp(&b.device_id))
    });
    Ok(SessionList { sessions, vouched })
}

async fn server_backup(client: &Client) -> ServerBackup {
    match client
        .send(get_latest_backup_info::v3::Request::new())
        .await
    {
        Ok(info) => ServerBackup::Present {
            keys: info.count.into(),
            version: info.version,
        },
        Err(err) if matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound)) => {
            ServerBackup::Missing
        }
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not ask for the key backup");
            ServerBackup::Unknown
        }
    }
}

// ----- signing out another session ----------------------------------------------------

/// Whether the server lets the request through for the account password alone.
pub(super) fn password_offered(info: &UiaaInfo) -> bool {
    offered(info, &AuthType::Password)
}

/// Whether the server lets the request through for `step` alone: one of the ways it offers
/// consists (after what is already done) of that single step.
pub(super) fn offered(info: &UiaaInfo, step: &AuthType) -> bool {
    info.flows.iter().any(|flow| {
        let mut left = flow
            .stages
            .iter()
            .filter(|stage| !info.completed.contains(stage));
        left.next() == Some(step) && left.next().is_none()
    })
}

async fn delete_device(
    client: &Client,
    device: &DeviceId,
    auth: Option<AuthData>,
) -> Result<(), HttpError> {
    let mut request = delete_devices::v3::Request::new(vec![device.to_owned()]);
    request.auth = auth;
    // Never sent twice: the second request carries the password.
    let config = RequestConfig::new().disable_retry();
    client
        .send(request)
        .with_request_config(config)
        .await
        .map(|_| ())
}

/// The server's own page for ending that session, if it advertises one.
async fn web_page(client: &Client, device: &DeviceId) -> Option<String> {
    let metadata = rt::timeout(
        Duration::from_secs(10),
        client.oauth().cached_server_metadata(),
    )
    .await
    .ok()?
    .ok()?;
    let url = metadata.account_management_url_with_action(
        AccountManagementActionData::DeviceDelete(DeviceDeleteData::new(device)),
    )?;
    matches!(url.scheme(), "https" | "http").then(|| url.to_string())
}

/// Whether the server said that it has no such request (`M_UNRECOGNIZED`, or a 404 or
/// 405 without a Matrix error code), as opposed to refusing it.
fn endpoint_gone(err: &HttpError) -> bool {
    if matches!(err.client_api_error_kind(), Some(ErrorKind::Unrecognized)) {
        return true;
    }
    // Bare: an answer with a Matrix code of its own (`M_NOT_FOUND` for a session that
    // is gone already) is a refusal to be shown, not a missing request.
    err.as_client_api_error().is_some_and(|api| {
        matches!(api.status_code.as_u16(), 404 | 405) && api.error_kind().is_none()
    })
}

/// Signs another session out (`POST /delete_devices`). The server answers the first,
/// bare request with the ways it accepts as proof that this is the account's owner.
/// Only the account password is something we can give; with it the request is made
/// once more, and whatever the server says then is final.
async fn sign_out(
    client: &Client,
    device_id: &str,
    password: Option<Zeroizing<String>>,
) -> SignOutOutcome {
    let Some(user_id) = client.user_id() else {
        return SignOutOutcome::Failed("Not logged in".to_owned());
    };
    let device: OwnedDeviceId = device_id.into();
    if client.device_id() == Some(&*device) {
        return SignOutOutcome::Failed(
            "This is the session you are using. Use Log out for it.".to_owned(),
        );
    }
    // The password of an account that logged in through its authentication service is typed
    // on that service's own pages and nowhere else; sessions are ended there, too.
    if matches!(client.auth_api(), Some(AuthApi::OAuth(_))) {
        return SignOutOutcome::Web {
            url: web_page(client, &device).await,
        };
    }
    let failed =
        |err: HttpError| SignOutOutcome::Failed(format!("Could not sign the session out: {err}"));
    let info = match delete_device(client, &device, None).await {
        Ok(()) => return SignOutOutcome::Done,
        Err(err) => match err.as_uiaa_response() {
            Some(info) => info.clone(),
            // A homeserver that has handed its accounts to an authentication service
            // does not know this request any more, also for a login from before that:
            // sessions are ended on the service's pages.
            None if endpoint_gone(&err) => {
                return SignOutOutcome::Web {
                    url: web_page(client, &device).await,
                };
            }
            None => return failed(err),
        },
    };
    if !password_offered(&info) {
        return SignOutOutcome::Web {
            url: web_page(client, &device).await,
        };
    }
    let Some(password) = password else {
        return SignOutOutcome::NeedsPassword;
    };
    let mut auth = Password::new(
        UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.to_string())),
        password.as_str().to_owned(),
    );
    drop(password);
    auth.session = info.session.clone();
    match delete_device(client, &device, Some(AuthData::Password(auth))).await {
        Ok(()) => SignOutOutcome::Done,
        Err(err) => match err.as_uiaa_response() {
            // Accepted, but the server wants more than it said.
            Some(again) if again.completed.contains(&AuthType::Password) => SignOutOutcome::Failed(
                "The server wants more than the password to sign a session out. \
                     Use your account's web page or another client."
                    .to_owned(),
            ),
            Some(_) => SignOutOutcome::WrongPassword,
            None if matches!(err.client_api_error_kind(), Some(ErrorKind::Forbidden)) => {
                SignOutOutcome::WrongPassword
            }
            None => failed(err),
        },
    }
}

// ----- room keys to and from a file ---------------------------------------------------
//
// The terminal's alone: the browser has no files to write the keys into or read them
// from (phase 2 gives it downloads and the file picker), and matrix-sdk has no
// `export_room_keys` or `import_room_keys` there.

/// A folder of our own, next to where a key file is to appear, in which the file is
/// written first. Nobody else can look into it or put anything there (mode 0700), so
/// the SDK, which is given a path and opens it with `File::create`, cannot be made to
/// write through a link or into a file of someone else's making. Removed, with what
/// is in it, when dropped.
#[cfg(not(target_family = "wasm"))]
struct Staging {
    dir: PathBuf,
    /// The folder as we made it, to see that it was not swapped for another.
    made: std::fs::File,
    file: Option<PathBuf>,
}

#[cfg(not(target_family = "wasm"))]
impl Staging {
    fn create(parent: &Path) -> std::io::Result<Self> {
        let mut last = None;
        for attempt in 0..16u32 {
            let nanos = crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos());
            let dir = parent.join(format!(
                ".matrix-rat-keys-{}-{nanos:09}-{attempt}",
                std::process::id()
            ));
            // Fails if anything is there under that name, a link included.
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    return match std::fs::File::open(&dir) {
                        Ok(made) => Ok(Self {
                            dir,
                            made,
                            file: None,
                        }),
                        Err(err) => {
                            let _ = std::fs::remove_dir(&dir);
                            Err(err)
                        }
                    };
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => last = Some(err),
                Err(err) => return Err(err),
            }
        }
        Err(last.unwrap_or_else(|| std::io::ErrorKind::AlreadyExists.into()))
    }

    /// Where the file is written before it is published.
    fn path(&mut self, name: &OsStr) -> PathBuf {
        let path = self.dir.join(name);
        self.file = Some(path.clone());
        path
    }

    /// The folder is still the one we made: ours, private, and a folder.
    fn intact(&self) -> bool {
        let (Ok(made), Ok(there)) = (self.made.metadata(), std::fs::symlink_metadata(&self.dir))
        else {
            return false;
        };
        there.is_dir()
            && there.dev() == made.dev()
            && there.ino() == made.ino()
            && there.permissions().mode() & 0o077 == 0
    }

    /// Makes the staged file private and durable and gives it its name at `target`
    /// with a hard link: that never follows a link at `target`, fails if anything is
    /// there, and leaves no moment in which `target` holds anything but the finished
    /// file. Where the file system has no hard links nothing is published.
    fn publish(&self, target: &Path) -> Result<(), String> {
        let staged = self
            .file
            .as_deref()
            .ok_or_else(|| "nothing was written".to_owned())?;
        if !self.intact() {
            return Err(
                "The folder the file was being written in was replaced meanwhile. Nothing \
                 was published; export again."
                    .to_owned(),
            );
        }
        let write = |err: std::io::Error| format!("Could not write the file: {err}");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(staged)
            .map_err(write)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(write)?;
        file.sync_all().map_err(write)?;
        match std::fs::hard_link(staged, target) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(
                    "A file with that name exists already. Nothing was written; choose \
                     another name."
                        .to_owned(),
                );
            }
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS | libc::EMLINK)
                ) =>
            {
                return Err(format!(
                    "That folder's file system cannot give a finished file its name \
                     safely (no hard links: {err}). Nothing was written; choose a folder \
                     on another drive."
                ));
            }
            Err(err) => return Err(write(err)),
        }
        // The new name is in the folder's own data.
        if let Some(parent) = target.parent()
            && let Ok(folder) = std::fs::File::open(folder_of(parent))
        {
            let _ = folder.sync_all();
        }
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Staging {
    fn drop(&mut self) {
        // Only what is ours: a folder that was swapped is left alone.
        if !self.intact() {
            return;
        }
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// The folder a path lies in; for a bare file name, the current one.
#[cfg(not(target_family = "wasm"))]
fn folder_of(parent: &Path) -> &Path {
    if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    }
}

/// Writes every message key this device has into a new file at `path`, in the format
/// Element reads and writes, encrypted with `passphrase`. Returns how many.
///
/// `Encryption::export_room_keys` is the only way to the keys that matrix-sdk 0.21.0
/// offers, and it takes a path that it opens itself, later, with `File::create`. So
/// it is given a path inside a [`Staging`] folder, and the result is published under
/// the wanted name only when it is complete.
#[cfg(not(target_family = "wasm"))]
async fn export_keys(
    client: &Client,
    path: PathBuf,
    passphrase: Zeroizing<String>,
) -> Result<(usize, PathBuf), String> {
    if passphrase.is_empty() {
        return Err("A passphrase is needed".to_owned());
    }
    let Some(name) = path.file_name().map(ToOwned::to_owned) else {
        return Err("That is not a file name".to_owned());
    };
    let parent = folder_of(path.parent().unwrap_or(Path::new(""))).to_owned();
    let wanted = path.clone();
    let mut staging = on_disk(move || {
        std::fs::create_dir_all(&parent)
            .map_err(|err| format!("Could not create the folder: {err}"))?;
        // Said again, for certain, when the file is published.
        if std::fs::symlink_metadata(&wanted).is_ok() {
            return Err(
                "A file with that name exists already. Nothing was written; choose another \
                 name."
                    .to_owned(),
            );
        }
        Staging::create(&parent).map_err(|err| format!("Could not write in that folder: {err}"))
    })
    .await?;
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    let result = client
        .encryption()
        .export_room_keys(staging.path(&name), &passphrase, move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            true
        })
        .await;
    drop(passphrase);
    let result = result.map_err(|err| {
        format!(
            "Could not export the keys: {}",
            crate::logsafe::kind(&err).in_words()
        )
    });
    let count = count.load(Ordering::Relaxed);
    let target = path.clone();
    // Whatever came of it, the staging folder is cleared away there too (on drop).
    on_disk(move || {
        result?;
        if count == 0 {
            return Err("This device has no message keys to export yet".to_owned());
        }
        staging.publish(&target)
    })
    .await?;
    Ok((count, path))
}

/// Runs file work on the blocking threads. Making folders, publishing a file and
/// syncing it to the drive can take a while on a slow or network drive, and the
/// worker's loop must not wait for it meanwhile.
#[cfg(not(target_family = "wasm"))]
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err("The file could not be handled".to_owned()))
}

#[cfg(not(target_family = "wasm"))]
fn import_error(err: &RoomKeyImportError) -> String {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk RoomKeyImportError"
    )]
    match err {
        RoomKeyImportError::Export(KeyExportError::InvalidMac) => {
            "Wrong passphrase (or the file is damaged). Nothing was imported.".to_owned()
        }
        RoomKeyImportError::Export(
            KeyExportError::InvalidHeaders
            | KeyExportError::UnsupportedVersion
            | KeyExportError::Decode(_),
        ) => "This is not a key export file. Nothing was imported.".to_owned(),
        RoomKeyImportError::Io(err) | RoomKeyImportError::Export(KeyExportError::Io(err)) => {
            format!("Could not read the file: {err}")
        }
        other => format!(
            "Could not import the keys: {}",
            crate::logsafe::kind(other).in_words()
        ),
    }
}

/// Reads message keys from a file as Element (or [`export_keys`]) writes it. Returns
/// how many were new to this device, and how many the file held.
#[cfg(not(target_family = "wasm"))]
async fn import_keys(
    client: &Client,
    path: PathBuf,
    passphrase: Zeroizing<String>,
) -> Result<(usize, usize), String> {
    let file = path.clone();
    on_disk(move || match std::fs::metadata(&file) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err("That is not a file".to_owned()),
        Err(err) => Err(format!("Could not read the file: {err}")),
    })
    .await?;
    let result = client
        .encryption()
        .import_room_keys(path, &passphrase)
        .await;
    drop(passphrase);
    match result {
        Ok(result) => Ok((result.imported_count, result.total_count)),
        Err(err) => Err(import_error(&err)),
    }
}

#[cfg(target_family = "wasm")]
const NO_KEY_FILES: &str = "Room keys go to and from a file in the terminal app only, for now";

#[cfg(target_family = "wasm")]
async fn export_keys(
    _client: &Client,
    _path: PathBuf,
    _passphrase: Zeroizing<String>,
) -> Result<(usize, PathBuf), String> {
    Err(NO_KEY_FILES.to_owned())
}

#[cfg(target_family = "wasm")]
async fn import_keys(
    _client: &Client,
    _path: PathBuf,
    _passphrase: Zeroizing<String>,
) -> Result<(usize, usize), String> {
    Err(NO_KEY_FILES.to_owned())
}

#[cfg(test)]
mod on_a_server;

#[cfg(test)]
mod tests;
