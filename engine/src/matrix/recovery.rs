//! Setting up key backup and recovery for the account, and making a new recovery key.
//!
//! matrix-sdk 0.21.0's `Recovery::enable` creates the key backup and the secret storage
//! and uploads into it the secrets this device holds; it does not create the account's
//! cross-signing identity. An account without one gets it here first, as "Set up
//! encryption" makes it (with the account password where the server wants one). The key itself
//! is made in [`new_key`].
//!
//! The recovery key leaves this module as a [`RecoveryKey`]: wiped from memory when it
//! is dropped, never printed.

use std::collections::BTreeMap;
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use std::path::Path;

use futures::StreamExt;
use matrix_sdk::encryption::recovery::{Recovery, RecoveryError, RecoveryState};
use matrix_sdk::encryption::secret_storage::{ImportError, SecretStorageError};
use matrix_sdk::ruma::api::client::backup::get_latest_backup_info;
use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::AccountManagementActionData;
use matrix_sdk::ruma::api::client::keys::get_keys;
use matrix_sdk::ruma::api::client::uiaa::{
    AuthData, AuthType, MatrixUserIdentifier, OAuth, OAuthParams, Password, UiaaInfo,
    UserIdentifier,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::encryption::CrossSigningKey;
use matrix_sdk::ruma::events::secret::request::SecretName;
use matrix_sdk::ruma::events::secret_storage::key::SecretStorageKeyEventContent;
use matrix_sdk::ruma::events::secret_storage::secret::SecretEventContent;
use matrix_sdk::ruma::events::{EventContentFromType, GlobalAccountDataEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk::{AuthApi, Client};
use matrix_sdk_base::crypto::secret_storage::{
    AesHmacSha2EncryptedData, DecodeError, SecretStorageKey,
};
use matrix_sdk_base::crypto::store::types::BackupDecryptionKey;
use matrix_sdk_base::crypto::types::RoomKeyBackupInfo;
use matrix_sdk_base::crypto::vodozemac::{Ed25519PublicKey, Ed25519SecretKey};
use zeroize::Zeroizing;

use super::answer::{self, Listener as _, Missed, caught_within};
use super::devices::{offered, password_offered};
use super::direct::Door;
use super::requests::{self, BOTH_TRIES, MANY_REQUESTS};
use super::verify::{
    OnServer, SET_UP_ELSEWHERE, identity_is_out, identity_not_made, making_identity, on_server,
    own_identity_verified,
};
use super::{DevicesEvent, Fetching, MatrixEvent, MatrixEventTx};
use crate::rt;

pub(super) mod new_key;

// ----- what the UI sees ---------------------------------------------------------------

/// A recovery key, as matrix-sdk writes it: groups of four characters with a space
/// between them. Wiped from memory when dropped; never printed.
#[derive(Clone)]
pub struct RecoveryKey(Zeroizing<String>);

impl RecoveryKey {
    pub fn new(key: String) -> Self {
        Self(Zeroizing::new(key))
    }

    /// One that was typed or pasted.
    pub fn typed(text: &str) -> Self {
        Self::new(text.trim().to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its groups of characters, in order.
    pub fn groups(&self) -> impl Iterator<Item = &str> {
        self.0.split_whitespace()
    }
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

/// How setting up recovery, or making a new recovery key, went.
#[derive(Clone)]
pub enum RecoveryOutcome {
    /// The new recovery key, to be shown once.
    Done {
        key: RecoveryKey,
        /// A new key was made, but the copies of the secrets locked with the old one
        /// could not all be taken off the server: the old key may still open them.
        old_key_left: bool,
    },
    /// The server wants the account password to publish the new cross-signing
    /// identity; `rejected` if the one given was not accepted. Nothing was published.
    NeedsPassword {
        rejected: bool,
    },
    /// The server takes no password for that: it is approved on the account's web
    /// page (`url`, when the server names one), and then set up is tried again.
    Web {
        url: Option<String>,
    },
    /// A key backup is on the server without recovery (made by another app, or an
    /// older one). Nothing was changed: it is neither used nor replaced from here.
    BackupExists,
    /// Messages may be waiting that were caught while the account was logged out, and this
    /// device has no key for them: a new recovery key would lose them. Nothing was
    /// changed.
    LosesCaught,
    Failed(String),
}

/// The key never; the reason for a failure neither (it is the server's or the SDK's
/// text, which can name the server and the account).
impl std::fmt::Debug for RecoveryOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Done { old_key_left, .. } => write!(f, "Done(old key left: {old_key_left})"),
            Self::NeedsPassword { rejected } => write!(f, "NeedsPassword(rejected: {rejected})"),
            Self::Web { url } => write!(f, "Web(url: {})", url.is_some()),
            Self::BackupExists => f.write_str("BackupExists"),
            Self::LosesCaught => f.write_str("LosesCaught"),
            Self::Failed(_) => f.write_str("Failed"),
        }
    }
}

// ----- setting up ---------------------------------------------------------------------

/// Logged here as a kind; the user reads it in words of ours ([`Why::in_words`]).
///
/// [`Why::in_words`]: crate::logsafe::Why::in_words
fn failed(what: &str, err: &(dyn std::error::Error + 'static)) -> RecoveryOutcome {
    let why = crate::logsafe::kind(err);
    tracing::warn!(%why, "{what}");
    RecoveryOutcome::Failed(format!("{what}: {}", why.in_words()))
}

/// What the recovery key brought this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovered {
    /// Whatever there is: with the account's main key this device counts as verified.
    All,
    /// The main key is not kept in the account's recovery (some apps keep it to themselves),
    /// so this device still does not know the account's identity for sure.
    NotTheMainKey,
}

/// How long before each try to get this device signed, once the recovery key was accepted
/// or a session has started. The first sync, with which its own keys go up, is under way or
/// done by then.
pub(super) const SIGN_PAUSES: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// All of these together, also when the server does not answer.
pub(super) const SIGN_TIME: Duration = Duration::from_secs(15);

/// Whether this device is signed by the account's identity, as other people see it. Where
/// it is not, but holds the self-signing key, it is signed now: one try after each of
/// `pauses`, all within `limit`. Costs nothing on a device that is signed, or cannot sign. What the
/// write fence of `door` cuts short is asked again after it, in the same time.
///
/// `Recovery::recover` signs this device too, but takes no notice of what the server says
/// to that (matrix-sdk 0.21, `SecretStore::import_secrets`). A server that does not have
/// this device's keys yet has nothing to put the signature on, and drops it. They go up
/// with the first sync; a recovery key that is entered next to it can be faster. The SDK does
/// not make the signature again by itself then.
pub(super) async fn signed_here(
    client: &Client,
    door: &Door,
    pauses: &[Duration],
    limit: Duration,
) -> bool {
    let encryption = client.encryption();
    let Some(user) = client.user_id() else {
        return false;
    };
    let signed = async || {
        matches!(
            encryption.get_own_device().await,
            Ok(Some(device)) if device.is_cross_signed_by_owner()
        )
    };
    // What the server has of this account's keys goes into the store. The SDK lets go of the
    // signing keys here that are not those of the account's identity then.
    let ask = async || {
        let asked = door.ask_for_identity_whenever(client, user, limit).await;
        if let Err(unsaid) = &asked {
            tracing::warn!(why = %unsaid.why(), "could not fetch our own keys");
        }
        asked.is_ok()
    };
    let can_sign = async || {
        let status = encryption.cross_signing_status().await;
        status.is_some_and(|status| status.has_self_signing)
    };
    if signed().await {
        return true;
    }
    let work = async {
        let mut out = false;
        for pause in pauses {
            rt::sleep(*pause).await;
            if !can_sign().await {
                return false;
            }
            // An identity that was made here and is not on the server signs nothing yet.
            if !out {
                match on_server(client, door, user).await {
                    Ok(OnServer::Nothing) => return false,
                    Ok(OnServer::Ours | OnServer::Another) => out = true,
                    Err(err) => {
                        tracing::warn!(why = %crate::logsafe::kind(&err), "could not look for the account's identity");
                        continue;
                    }
                }
            }
            // First whether it is only the news that is missing: an answer that was asked
            // for before the signature was there can come in after it. And nothing is signed
            // while it is not known which identity the account has now.
            if !ask().await {
                continue;
            }
            if signed().await {
                return true;
            }
            if !can_sign().await {
                return false;
            }
            let Ok(Some(device)) = encryption.get_own_device().await else {
                continue;
            };
            if device.verify().await.is_err() {
                tracing::warn!("could not sign this device");
                continue;
            }
            if ask().await && signed().await {
                return true;
            }
        }
        false
    };
    rt::timeout(limit, work).await.unwrap_or(false)
}

/// To be run once a session, in the background, after the first answer of the sync: signs
/// this device where only that is missing. It holds the key for it and has no signature when
/// the server dropped the one that was made with the recovery key, or while encryption was
/// set up. Nothing is asked of the server on a device that is signed, or lacks the key.
/// `pauses` as in [`signed_here`] ([`SIGN_PAUSES`]; the tests' are shorter).
pub(super) async fn sign_after_start(client: Client, door: Door, pauses: &[Duration]) {
    let work = async move {
        if !signed_here(&client, &door, pauses, SIGN_TIME).await {
            tracing::info!("the account's identity has not signed this device");
        }
    };
    crate::reply_guard::run_or_reply_on_panic("recovery::sign_after_start", work, || {}).await;
}

/// To be asked once the recovery key was accepted. Sees to it that this device is signed.
pub(super) async fn recovered(client: &Client, door: &Door) -> Recovered {
    if !signed_here(client, door, &SIGN_PAUSES, SIGN_TIME).await {
        tracing::warn!("this device is not signed after the recovery");
    }
    let status = client.encryption().cross_signing_status().await;
    if status.is_some_and(|status| status.has_master)
        || own_identity_verified(client).await != Some(false)
    {
        Recovered::All
    } else {
        tracing::info!("the account's recovery holds no main key");
        Recovered::NotTheMainKey
    }
}

/// Does `unlocking` ([`unlock`]) and tells the app what came of it; whether the key was accepted.
///
/// If it was, `looking` ([`recovered`]) sees what it brought before the app is told. That has a
/// limit and a catch of its own: a key that was accepted stays accepted, also when this device
/// could not be signed in time.
pub(super) async fn told(
    events: MatrixEventTx,
    unlocking: impl Future<Output = Result<(), String>>,
    looking: impl Future<Output = Recovered>,
) -> bool {
    let missed = |missed| {
        Err(match missed {
            Missed::Panicked => "Recovery failed unexpectedly.".to_owned(),
            Missed::Late => requests::late("unlock your history"),
        })
    };
    let unlocking = caught_within("session::recover", MANY_REQUESTS, missed, unlocking);
    let result = match unlocking.await {
        // (Not known what it brought: nothing is said to be missing then.)
        Ok(()) => {
            let all = |_| Recovered::All;
            Ok(caught_within("session::recovered", BOTH_TRIES, all, looking).await)
        }
        Err(why) => Err(why),
    };
    let accepted = result.is_ok();
    events.tell(MatrixEvent::RecoverResult(result));
    accepted
}

/// Does `fetching`, what follows a key that was accepted: the messages caught while the account
/// was logged out are fetched. It says itself how far it is.
pub(super) fn fetch_caught(
    events: MatrixEventTx,
    fetching: impl Future<Output = ()>,
) -> impl Future<Output = ()> {
    let failed = Fetching::Failed(Some("something went wrong on this device"));
    let stopped = MatrixEvent::Devices(DevicesEvent::Fetching(failed));
    answer::watch("session::fetch_caught", events, stopped, fetching)
}

/// Opens the account's recovery with the key, and brings what it keeps to this device.
pub(super) async fn unlock(client: &Client, key: &RecoveryKey) -> Result<(), String> {
    let recovery = client.encryption().recovery();
    let opened = recovery.recover(key.as_str()).await;
    opened.map_err(|err| not_unlocked(&err))
}

/// The text is no key at all.
pub(super) const NOT_A_KEY: &str = "That is not a recovery key: characters are missing or wrong.";
/// A key or a passphrase, and not the account's.
pub(super) const WRONG_KEY: &str =
    "That recovery key or passphrase does not fit. Your account may have a newer one.";
/// It opens the account's recovery, and what that keeps is of an identity before this one.
pub(super) const KEY_OF_OLD_IDENTITY: &str =
    "That key is for your account's former identity. Verify this device with another one.";
const NO_RECOVERY: &str = "Your account has no recovery set up.";
const DAMAGED_RECOVERY: &str =
    "Your account's recovery is damaged, or made in a way this app does not know.";

/// Why the recovery key did not do, in words a person can act on. They have to fit into the
/// three lines its window has for them on a narrow screen.
fn not_unlocked(err: &RecoveryError) -> String {
    let why = crate::logsafe::kind(err);
    tracing::warn!(%why, "the recovery key did not do");
    let said = match err {
        RecoveryError::SecretStorage(SecretStorageError::SecretStorageKey(err)) => match err {
            // A passphrase is only tried where the account has one, and then fails as a key
            // that does not fit.
            DecodeError::Prefix(..)
            | DecodeError::Parity(..)
            | DecodeError::Base58(_)
            | DecodeError::Base64(_)
            | DecodeError::KeyLength(..) => NOT_A_KEY,
            DecodeError::Mac(_) => WRONG_KEY,
            DecodeError::MacLength(..)
            | DecodeError::IvLength(..)
            | DecodeError::UnsupportedAlgorithm(_)
            | DecodeError::KdfIterationCount(_) => DAMAGED_RECOVERY,
        },
        RecoveryError::SecretStorage(SecretStorageError::ImportError { error, .. }) => {
            match error {
                ImportError::MismatchedPublicKeys => KEY_OF_OLD_IDENTITY,
                ImportError::Sdk(err) => return not_unlocked_for(crate::logsafe::kind(err)),
                ImportError::Json(_) | ImportError::Key(_) | ImportError::Decryption(_) => {
                    DAMAGED_RECOVERY
                }
            }
        }
        RecoveryError::SecretStorage(SecretStorageError::MissingKeyInfo { key_id: None }) => {
            NO_RECOVERY
        }
        RecoveryError::SecretStorage(
            SecretStorageError::MissingKeyInfo { .. } | SecretStorageError::Json(_),
        ) => DAMAGED_RECOVERY,
        RecoveryError::SecretStorage(_)
        | RecoveryError::Sdk(_)
        | RecoveryError::BackupExistsOnServer => return not_unlocked_for(why),
    };
    said.to_owned()
}

fn not_unlocked_for(why: crate::logsafe::Why) -> String {
    format!("Could not unlock your history: {}", why.in_words())
}

const SET_UP_FAILED: &str = "Could not set up recovery";

/// What has to be right before key backup and recovery are set up ([`new_key::Which::First`]): no
/// recovery is set up already, nor is there a backup this device does not use, and the account has
/// a cross-signing identity. If it has none it gets it here.
pub(super) async fn ready_to_set_up(
    client: &Client,
    door: &Door,
    password: Option<Zeroizing<String>>,
) -> Result<(), RecoveryOutcome> {
    let encryption = client.encryption();
    let Some(user_id) = client.user_id().map(ToOwned::to_owned) else {
        return Err(RecoveryOutcome::Failed("Not logged in".to_owned()));
    };
    // A new secret storage key over the one there would lock the account's other
    // devices out of what the old one opens.
    match encryption.secret_storage().is_enabled().await {
        Ok(false) => {}
        Ok(true) => {
            return Err(RecoveryOutcome::Failed(
                "Recovery is set up for your account already. Enter your recovery key, or \
                 make a new one from a verified device."
                    .to_owned(),
            ));
        }
        Err(err) => return Err(failed(SET_UP_FAILED, &err)),
    }
    // `enable` would refuse it too (`RecoveryError::BackupExistsOnServer`), but only
    // after the identity was made: asked first, so that nothing is created for nothing.
    if !encryption.backups().are_enabled().await {
        match encryption.backups().fetch_exists_on_server().await {
            Ok(false) => {}
            Ok(true) => return Err(RecoveryOutcome::BackupExists),
            Err(err) => return Err(failed(SET_UP_FAILED, &err)),
        }
    }
    publish_identity(client, door, &user_id, password).await?;
    // Recovery stores the three private signing keys; with one missing it would stay
    // incomplete on every device. (Some apps keep the master key to themselves.)
    if !encryption
        .cross_signing_status()
        .await
        .is_some_and(|status| status.is_complete())
    {
        return Err(RecoveryOutcome::Failed(
            "This device does not hold all of your account's signing keys, so recovery \
             cannot be set up from here. Set it up in the app that created your encryption \
             identity (Element: Settings → Encryption)."
                .to_owned(),
        ));
    }
    Ok(())
}

/// Sets recovery up as [`super::devices`] does, for an app that catches no messages after a logout.
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) async fn set_up(
    client: &Client,
    password: Option<Zeroizing<String>>,
) -> RecoveryOutcome {
    let door = Door::default();
    let made = super::devices::set_up_recovery(client, &door, None, password);
    made.await.told().0
}

/// The same for a new recovery key.
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) async fn reset_key(client: &Client) -> RecoveryOutcome {
    let made = super::devices::new_recovery_key(client, None, false);
    made.await.told().0
}

/// Makes sure the account's cross-signing identity is on the server: creates it on an
/// account that has none (or uploads the one made here before, when that upload
/// failed). Never over an identity the server has: that would be a reset of the
/// account's identity, which is not done here.
async fn publish_identity(
    client: &Client,
    door: &Door,
    user_id: &UserId,
    password: Option<Zeroizing<String>>,
) -> Result<(), RecoveryOutcome> {
    match on_server(client, door, user_id).await {
        Ok(OnServer::Nothing) => {}
        Ok(OnServer::Ours) => return Ok(()),
        Ok(OnServer::Another) => {
            return Err(RecoveryOutcome::Failed(SET_UP_ELSEWHERE.to_owned()));
        }
        Err(err) => return Err(failed(SET_UP_FAILED, &err)),
    }
    match publish(client, user_id, password, true).await {
        Ok(()) => Ok(()),
        Err(NotPublished::NeedsPassword { rejected }) => {
            Err(RecoveryOutcome::NeedsPassword { rejected })
        }
        Err(NotPublished::Web { url }) => Err(RecoveryOutcome::Web { url }),
        Err(NotPublished::Failed(err)) => Err(failed(SET_UP_FAILED, &err)),
    }
}

/// Why the account's identity did not get to the server.
pub(super) enum NotPublished {
    /// The server wants the account password; `rejected` if the one given was not accepted.
    NeedsPassword {
        rejected: bool,
    },
    /// It is approved on the account's web page (`url`, where the server names one), and then
    /// tried again.
    Web {
        url: Option<String>,
    },
    Failed(matrix_sdk::Error),
}

/// Creates the account's cross-signing identity on the server, or uploads the one made here
/// before. The server was `asked` whether it has one and has none; if not, the SDK looks
/// itself, and then nothing is done over one.
///
/// The account's password goes to the server only where it takes one for this, and never
/// for an account that logged in at its account service: that one is typed on the service's own
/// pages and nowhere else. It is not needed either: Continuwuity and Tuwunel both take the
/// first identity of such an account, the only one that is made here, as it is.
pub(super) async fn publish(
    client: &Client,
    user_id: &UserId,
    password: Option<Zeroizing<String>>,
    asked: bool,
) -> Result<(), NotPublished> {
    let encryption = client.encryption();
    making_identity(client).await;
    // Servers that follow MSC3967 take the first identity without a password.
    let first = if asked {
        encryption.bootstrap_cross_signing(None).await
    } else {
        encryption.bootstrap_cross_signing_if_needed(None).await
    };
    let err = match first {
        Ok(()) => {
            identity_is_out(client).await;
            return Ok(());
        }
        Err(err) => {
            identity_not_made(client).await;
            err
        }
    };
    let Some(info) = err.as_uiaa_response() else {
        return Err(NotPublished::Failed(err));
    };
    let by_service = matches!(client.auth_api(), Some(AuthApi::OAuth(_)));
    if by_service || !password_offered(info) {
        return publish_approved(client, info).await;
    }
    let Some(password) = password else {
        return Err(NotPublished::NeedsPassword { rejected: false });
    };
    let mut auth = Password::new(
        UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.to_string())),
        // The request needs a `String` of its own; ours is wiped as it is dropped.
        password.as_str().to_owned(),
    );
    drop(password);
    auth.session = info.session.clone();
    // The identity made by the first attempt is kept by the SDK and uploaded now.
    match encryption
        .bootstrap_cross_signing(Some(AuthData::Password(auth)))
        .await
    {
        Ok(()) => {
            identity_is_out(client).await;
            Ok(())
        }
        Err(err) if refused(&err) => Err(NotPublished::NeedsPassword { rejected: true }),
        Err(err) => Err(NotPublished::Failed(err)),
    }
}

/// Whether the server did not accept what came with the identity.
fn refused(err: &matrix_sdk::Error) -> bool {
    err.as_uiaa_response().is_some()
        || matches!(err.client_api_error_kind(), Some(ErrorKind::Forbidden))
}

/// Goes on after the refusal `info` without a password. Where the server takes an approval on
/// the account's web page, it may have one by now, which counts when the upload says so. It is
/// tried right away; without one, the server refuses that as well, and the user is shown the
/// page.
async fn publish_approved(client: &Client, info: &UiaaInfo) -> Result<(), NotPublished> {
    let mut page = named_page(info);
    if offered(info, &AuthType::OAuth) {
        let mut auth = OAuth::new();
        auth.session = info.session.clone();
        // The identity made by the first attempt is kept by the SDK and uploaded now.
        match client
            .encryption()
            .bootstrap_cross_signing(Some(AuthData::OAuth(auth)))
            .await
        {
            Ok(()) => {
                identity_is_out(client).await;
                return Ok(());
            }
            Err(err) if refused(&err) => {
                page = err.as_uiaa_response().and_then(named_page).or(page);
            }
            Err(err) => return Err(NotPublished::Failed(err)),
        }
    }
    if page.is_none() {
        page = service_page(client).await;
    }
    Err(NotPublished::Web { url: page })
}

/// The longest address of a page that is shown.
const PAGE_MAX: usize = 2048;

/// `url`, if it is one for a browser, and not too long to be shown.
fn web_address(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "https" | "http"))
        .map(|url| url.to_string())
        .filter(|url| url.len() <= PAGE_MAX)
}

/// The page the server's answer names where the user approves the new identity (an account
/// managed by an authentication service, MSC4312).
fn named_page(info: &UiaaInfo) -> Option<String> {
    let params = info.params::<OAuthParams>(&AuthType::OAuth).ok()??;
    web_address(&params.url)
}

/// The page for it of the account service this session logged in at, where the answer names
/// none.
async fn service_page(client: &Client) -> Option<String> {
    if !matches!(client.auth_api(), Some(AuthApi::OAuth(_))) {
        return None;
    }
    let metadata = rt::timeout(
        Duration::from_secs(10),
        client.oauth().cached_server_metadata(),
    )
    .await
    .ok()?
    .ok()?;
    let url = metadata
        .account_management_url_with_action(AccountManagementActionData::CrossSigningReset)?;
    web_address(url.as_str())
}

// ----- a new recovery key -------------------------------------------------------------

/// What has to be right before a new recovery key is made ([`new_key::Which::Another`]). Only a
/// verified device that holds all of the account's secrets makes one: each is stored again under
/// the new key.
pub(super) async fn ready_for_another(client: &Client) -> Result<(), RecoveryOutcome> {
    let verified = matches!(
        client.encryption().get_own_device().await,
        Ok(Some(device)) if device.is_cross_signed_by_owner()
    );
    if !verified {
        return Err(RecoveryOutcome::Failed(
            "Only a verified device can make a new recovery key. Verify this one first.".to_owned(),
        ));
    }
    // Ready: all the signing keys and the backup key are here, so the new store gets
    // them all.
    if super::verify::recovery_here(client).await != super::RecoveryStatus::Ready {
        return Err(RecoveryOutcome::Failed(
            "This device does not have all of your account's keys, so it cannot make a new \
             recovery key. Enter your recovery key first, or verify this device with \
             another one."
                .to_owned(),
        ));
    }
    Ok(())
}

/// After a new recovery key: each secret recovery keeps ([`Recovery::KNOWN_SECRETS`])
/// is written again with only its copy for the new key. matrix-sdk 0.21.0 adds the new
/// copy next to the old ones (`SecretStore::put_secret`), so the old recovery key would
/// otherwise still open the account's signing keys and backup key.
///
/// Nothing is taken off the server on trust. First every secret the server holds is
/// opened with the new key, and each must be the private half of the key the account
/// publishes for it: the check a device makes that recovers with the key. Only when all
/// of them pass is anything written; otherwise nothing is. True if no old copy is left.
async fn keep_only_new_key(client: &Client, recovery_key: &RecoveryKey) -> bool {
    let Some((key_id, key)) = open_new_key(client, recovery_key).await else {
        tracing::debug!("the new recovery key could not be opened again");
        return false;
    };
    let Some(user_id) = client.user_id() else {
        return false;
    };
    let account = client.account();
    let mut stored = Vec::new();
    for name in Recovery::KNOWN_SECRETS {
        let event_type = GlobalAccountDataEventType::from(name.to_owned());
        let read = match account.fetch_account_data(event_type).await {
            Ok(Some(raw)) => raw
                .deserialize_as_unchecked::<SecretEventContent>()
                .map(Some)
                .map_err(|err| crate::logsafe::kind(&err)),
            Ok(None) => Ok(None),
            Err(err) => Err(crate::logsafe::kind(&err)),
        };
        match read {
            Ok(Some(content)) => stored.push((name.clone(), content)),
            Ok(None) => {}
            Err(why) => {
                tracing::debug!(%why, "could not read a secret");
                return false;
            }
        }
    }
    let published = Published::fetch(client, user_id).await;
    let Some(rewrite) = without_old_copies(&key_id, &key, stored, &published) else {
        tracing::debug!("a secret under the new recovery key could not be confirmed");
        return false;
    };
    let mut all = true;
    for (name, content) in rewrite {
        let event_type = GlobalAccountDataEventType::from(name);
        let written = match Raw::new(&content) {
            Ok(raw) => account
                .set_account_data_raw(event_type, raw.cast_unchecked())
                .await
                .map(|_| ())
                .map_err(|err| crate::logsafe::kind(&err)),
            Err(err) => Err(crate::logsafe::kind(&err)),
        };
        if let Err(why) = written {
            tracing::debug!(%why, "could not write a secret again");
            all = false;
        }
    }
    all
}

/// The secret storage key behind `recovery_key`, read from the account data the way
/// `SecretStorage::open_secret_store` reads it (and checked against its description
/// there), with its id. `None` if the default key is no longer the one it stands for.
pub(super) async fn open_new_key(
    client: &Client,
    recovery_key: &RecoveryKey,
) -> Option<(String, SecretStorageKey)> {
    let default = client
        .encryption()
        .secret_storage()
        .fetch_default_key_id()
        .await
        .ok()??;
    let key_id = default.deserialize().ok()?.key_id;
    let event_type = GlobalAccountDataEventType::SecretStorageKey(key_id.clone());
    let raw = client
        .account()
        .fetch_account_data(event_type.clone())
        .await
        .ok()??;
    let content =
        SecretStorageKeyEventContent::from_parts(&event_type.to_string(), raw.json()).ok()?;
    let key = SecretStorageKey::from_account_data(recovery_key.as_str(), content).ok()?;
    Some((key_id, key))
}

/// What to write back after a new recovery key: each secret that has more than one
/// copy, with only its copy under `key_id`. `None`, so nothing is written, unless the
/// copy under `key_id` of every secret opens with `key` and is the key the account
/// publishes for it.
fn without_old_copies(
    key_id: &str,
    key: &SecretStorageKey,
    stored: Vec<(SecretName, SecretEventContent)>,
    published: &Published,
) -> Option<Vec<(SecretName, SecretEventContent)>> {
    let all_good = stored
        .iter()
        .all(|(name, content)| copy_is_good(key_id, key, name, content, published));
    if !all_good {
        return None;
    }
    Some(
        stored
            .into_iter()
            .filter(|(_, content)| content.encrypted.len() > 1)
            .map(|(name, mut content)| {
                content.encrypted.retain(|id, _| id == key_id);
                (name, content)
            })
            .collect(),
    )
}

/// Whether the copy of the secret `name` under `key_id` opens with `key` and holds the
/// private half of the key the account publishes for it.
fn copy_is_good(
    key_id: &str,
    key: &SecretStorageKey,
    name: &SecretName,
    content: &SecretEventContent,
    published: &Published,
) -> bool {
    let Some(copy) = content.encrypted.get(key_id) else {
        return false;
    };
    let Ok(data) = copy.deserialize_as_unchecked::<AesHmacSha2EncryptedData>() else {
        return false;
    };
    // `decrypt` checks the copy's MAC first: only a holder of the key can have made it.
    let Ok(plain) = key.decrypt(&data, name).map(Zeroizing::new) else {
        return false;
    };
    std::str::from_utf8(&plain).is_ok_and(|secret| published.is_private_half(name, secret))
}

/// The public halves of the secrets recovery keeps, as the server has them now. What
/// it could not tell is `None`, and its secret is not confirmed.
#[derive(Default)]
struct Published {
    master: Option<Ed25519PublicKey>,
    self_signing: Option<Ed25519PublicKey>,
    user_signing: Option<Ed25519PublicKey>,
    backup: Option<RoomKeyBackupInfo>,
}

impl Published {
    /// The account's cross-signing keys and its current key backup.
    async fn fetch(client: &Client, user_id: &UserId) -> Self {
        let mut published = Self::default();
        let mut request = get_keys::v3::Request::new();
        request.device_keys.insert(user_id.to_owned(), Vec::new());
        match client.send(request).await {
            Ok(response) => {
                published.master = only_key(&response.master_keys, user_id);
                published.self_signing = only_key(&response.self_signing_keys, user_id);
                published.user_signing = only_key(&response.user_signing_keys, user_id);
            }
            Err(err) => tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "could not ask for the account's signing keys"
            ),
        }
        match client
            .send(get_latest_backup_info::v3::Request::new())
            .await
        {
            Ok(info) => published.backup = info.algorithm.deserialize_as_unchecked().ok(),
            Err(err) => tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "could not ask for the key backup"
            ),
        }
        published
    }

    /// Whether `secret` is the private half of what the account publishes for `name`,
    /// checked as matrix-sdk checks a secret it imports.
    fn is_private_half(&self, name: &SecretName, secret: &str) -> bool {
        let signs_as = |public: Option<Ed25519PublicKey>| {
            public.is_some_and(|public| {
                Ed25519SecretKey::from_base64(secret).is_ok_and(|key| key.public_key() == public)
            })
        };
        if *name == SecretName::CrossSigningMasterKey {
            signs_as(self.master)
        } else if *name == SecretName::CrossSigningSelfSigningKey {
            signs_as(self.self_signing)
        } else if *name == SecretName::CrossSigningUserSigningKey {
            signs_as(self.user_signing)
        } else if *name == SecretName::RecoveryKey {
            self.backup.as_ref().is_some_and(|info| {
                BackupDecryptionKey::from_base64(secret)
                    .is_ok_and(|key| key.backup_key_matches(info))
            })
        } else {
            false
        }
    }
}

/// The one public key of the cross-signing key the server lists for `user_id`.
fn only_key(
    keys: &BTreeMap<OwnedUserId, Raw<CrossSigningKey>>,
    user_id: &UserId,
) -> Option<Ed25519PublicKey> {
    let key = keys.get(user_id)?.deserialize().ok()?;
    let mut values = key.keys.values();
    let (Some(public), None) = (values.next(), values.next()) else {
        return None;
    };
    Ed25519PublicKey::from_base64(public).ok()
}

// ----- the hint after login -----------------------------------------------------------

/// Remembered in the SDK's store of this login: the user put the hint away.
const HINT_DISMISSED: &[u8] = b"matrix-rat.recovery-hint-dismissed";
/// How long the SDK is given to work out whether the account has recovery.
const HINT_WAIT: Duration = Duration::from_secs(120);

/// Remembered in the SDK's store of this login from the moment recovery is set up, or
/// a new key made, until the user says the key is saved: an app that ended in between
/// (killed, a phone that dropped the tab) left recovery with a key nobody may have, and
/// its next start offers a new one ([`key_unconfirmed`]).
const KEY_UNCONFIRMED: &[u8] = b"matrix-rat.recovery-key-unconfirmed";

/// Whether the hint to set up recovery is to be offered in this session: the account
/// has neither recovery nor a key backup, and the user has not put the hint away on
/// this device.
pub(super) async fn hint_wanted(client: &Client) -> bool {
    if !matches!(
        client.state_store().get_custom_value(HINT_DISMISSED).await,
        Ok(None)
    ) {
        return false;
    }
    if !matches!(known_state(client).await, Some(RecoveryState::Disabled)) {
        return false;
    }
    matches!(
        client.encryption().backups().fetch_exists_on_server().await,
        Ok(false)
    )
}

/// The account's recovery state once the SDK has worked it out (`None` if it did not
/// in [`HINT_WAIT`]).
async fn known_state(client: &Client) -> Option<RecoveryState> {
    let recovery = client.encryption().recovery();
    // Subscribed before the state is read, so that no change is missed.
    let mut states = Box::pin(recovery.state_stream());
    rt::timeout(HINT_WAIT, async {
        let mut state = recovery.state();
        while state == RecoveryState::Unknown {
            match states.next().await {
                Some(next) => state = next,
                None => break,
            }
        }
        state
    })
    .await
    .ok()
}

/// Recovery is about to be set up, or a new key made: until the user says the key is
/// saved, the next start asks. Not being able to remember it stops nothing.
async fn mark_key_unconfirmed(client: &Client) {
    if let Err(err) = client
        .state_store()
        .set_custom_value(KEY_UNCONFIRMED, vec![1])
        .await
    {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not mark the recovery key as not yet saved");
    }
}

/// The user said the recovery key is saved (or that they have it).
pub(super) async fn key_confirmed(client: &Client) {
    if let Err(err) = client
        .state_store()
        .remove_custom_value(KEY_UNCONFIRMED)
        .await
    {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not mark the recovery key as saved");
    }
}

/// Whether a recovery key made on this login was never said to be saved while recovery
/// is set up: a new key is to be offered. A mark without recovery (nothing was made,
/// or it was switched off elsewhere) goes; one whose state is not known yet stays.
pub(super) async fn key_unconfirmed(client: &Client) -> bool {
    if !matches!(
        client.state_store().get_custom_value(KEY_UNCONFIRMED).await,
        Ok(Some(_))
    ) {
        return false;
    }
    match known_state(client).await {
        Some(RecoveryState::Enabled) => true,
        Some(RecoveryState::Disabled) => {
            key_confirmed(client).await;
            false
        }
        Some(RecoveryState::Unknown | RecoveryState::Incomplete) | None => false,
    }
}

/// The user answered the hint: it is not offered again for this login.
pub(super) async fn dismiss_hint(client: &Client) {
    if let Err(err) = client
        .state_store()
        .set_custom_value(HINT_DISMISSED, vec![1])
        .await
    {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not remember the recovery hint");
    }
}

// ----- the key in a file --------------------------------------------------------------

/// Writes the text of the recovery key file into `dir` under `name` (or `name (1)`…
/// where that is taken): private (0600), never over another file
/// ([`crate::files::write_new`]). What an earlier run that was cut off while it wrote left
/// in that folder goes first.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn save_key(
    dir: std::path::PathBuf,
    name: String,
    text: Zeroizing<String>,
) -> Result<std::path::PathBuf, String> {
    let written = tokio::task::spawn_blocking(move || {
        crate::files::remove_leftovers(&dir);
        crate::files::write_new(Path::new(&dir), &name, text.as_bytes())
    })
    .await;
    match written {
        Ok(Ok(path)) => Ok(path),
        Ok(Err(err)) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not save the recovery key");
            Err(format!("Could not save the file: {err}"))
        }
        Err(_) => Err("Could not save the file".to_owned()),
    }
}

/// The browser has no folder to write into: its page downloads the file instead.
#[cfg(target_family = "wasm")]
pub(super) async fn save_key(
    _dir: std::path::PathBuf,
    _name: String,
    _text: Zeroizing<String>,
) -> Result<std::path::PathBuf, String> {
    Err("Saving files into a folder is the terminal's".to_owned())
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::matrix::spaces::fake::{self, Reply};

    #[test]
    fn a_recovery_key_never_prints() {
        let key = RecoveryKey::new("EsTx Abcd Efgh".to_owned());
        let outcome = RecoveryOutcome::Done {
            key: key.clone(),
            old_key_left: false,
        };
        let text = format!("{key:?}{outcome:?}");
        for part in ["EsTx", "Abcd", "Efgh"] {
            assert!(!text.contains(part), "{part} in {text}");
        }
        assert_eq!(key.groups().collect::<Vec<_>>(), ["EsTx", "Abcd", "Efgh"]);
        let failed = RecoveryOutcome::Failed("Could not set up recovery at example.org".into());
        assert_eq!(format!("{failed:?}"), "Failed");
        let web = RecoveryOutcome::Web {
            url: Some("https://account.example.org/?action=reset".into()),
        };
        assert_eq!(format!("{web:?}"), "Web(url: true)");
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn the_key_file_is_for_the_user_alone_and_never_over_another() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-recovery-key-file-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text = |words: &str| Zeroizing::new(words.to_owned());
        let first = save_key(dir.clone(), "key.txt".into(), text("first"))
            .await
            .unwrap();
        assert_eq!(first, dir.join("key.txt"));
        let mode = std::fs::metadata(&first).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // The name is taken: the first file stays as it was, the second goes beside it.
        let second = save_key(dir.clone(), "key.txt".into(), text("second"))
            .await
            .unwrap();
        assert_ne!(second, first);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "second");
        // Where nothing can be written (a file, not a folder): said.
        let err = save_key(first.clone(), "key.txt".into(), text("third"))
            .await
            .unwrap_err();
        assert!(err.starts_with("Could not save the file"), "{err}");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn what_an_earlier_run_left_half_written_goes_when_a_key_is_saved() {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-recovery-key-leftover-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A program that has ended.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let _ = child.wait();
        let left = dir.join(format!(".matrix-rat-{}-123-0.part", child.id()));
        // One this program writes now, and a file of the user's.
        let writing = dir.join(format!(".matrix-rat-{}-456-1.part", std::process::id()));
        let mine = dir.join("holiday.part");
        for path in [&left, &writing, &mine] {
            std::fs::write(path, b"half").unwrap();
        }
        let text = Zeroizing::new("the key".to_owned());
        let saved = save_key(dir.clone(), "key.txt".into(), text).await.unwrap();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "the key");
        assert!(!left.exists(), "it stays");
        assert!(writing.exists() && mine.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ----- a new key, against the fake homeserver ---------------------------------------

    /// How the copies under the new key differ from what they should be.
    #[derive(Clone, Copy, PartialEq)]
    enum Spoilt {
        Nothing,
        /// The self-signing key's copy is filed under the new key's id but locked with
        /// another key.
        LockedWithAnotherKey,
        /// The master key's copy opens, but holds a signing key the account does not
        /// publish.
        AnotherSigningKey,
        /// The backup key's copy opens, but does not open the account's backup.
        AnotherBackupKey,
        /// The user-signing key has no copy under the new key.
        NoNewCopy,
    }

    /// What a new recovery key leaves on the fake server, each secret under the old key
    /// and the new one (`spoilt` as said), and then [`keep_only_new_key`] with the new
    /// key. Whether it says nothing is left, what it wrote, and the account data before.
    async fn keep_only_new_key_after(
        spoilt: Spoilt,
    ) -> (bool, Vec<fake::Request>, BTreeMap<String, Value>, String) {
        let new = SecretStorageKey::new();
        let old = SecretStorageKey::new();
        let stranger = SecretStorageKey::new();
        let master = Ed25519SecretKey::new();
        let self_signing = Ed25519SecretKey::new();
        let user_signing = Ed25519SecretKey::new();
        let backup = BackupDecryptionKey::new();
        let secrets = [
            (SecretName::CrossSigningMasterKey, master.to_base64()),
            (
                SecretName::CrossSigningSelfSigningKey,
                self_signing.to_base64(),
            ),
            (
                SecretName::CrossSigningUserSigningKey,
                user_signing.to_base64(),
            ),
            (SecretName::RecoveryKey, backup.to_base64()),
        ];
        let copy = |key: &SecretStorageKey, name: &SecretName, secret: &str| {
            serde_json::to_value(key.encrypt(secret.as_bytes().to_vec(), name)).unwrap()
        };
        let mut account = BTreeMap::new();
        for (name, secret) in &secrets {
            let mut encrypted = serde_json::Map::new();
            encrypted.insert(old.key_id().to_owned(), copy(&old, name, secret));
            let (locked_with, held) = match spoilt {
                Spoilt::LockedWithAnotherKey if *name == SecretName::CrossSigningSelfSigningKey => {
                    (&stranger, secret.clone())
                }
                Spoilt::AnotherSigningKey if *name == SecretName::CrossSigningMasterKey => {
                    (&new, Ed25519SecretKey::new().to_base64())
                }
                Spoilt::AnotherBackupKey if *name == SecretName::RecoveryKey => {
                    (&new, BackupDecryptionKey::new().to_base64())
                }
                _ => (&new, secret.clone()),
            };
            let without =
                spoilt == Spoilt::NoNewCopy && *name == SecretName::CrossSigningUserSigningKey;
            if !without {
                encrypted.insert(new.key_id().to_owned(), copy(locked_with, name, &held));
            }
            account.insert(name.to_string(), json!({ "encrypted": encrypted }));
        }
        account.insert(
            "m.secret_storage.default_key".to_owned(),
            json!({ "key": new.key_id() }),
        );
        account.insert(
            format!("m.secret_storage.key.{}", new.key_id()),
            serde_json::to_value(new.event_content()).unwrap(),
        );
        let me = fake::ME;
        let signing = |usage: &str, key: &Ed25519SecretKey| {
            let public = key.public_key().to_base64();
            json!({ me: {
                "user_id": me,
                "usage": [usage],
                "keys": { format!("ed25519:{public}"): public },
            }})
        };
        let keys = json!({
            "device_keys": {},
            "master_keys": signing("master", &master),
            "self_signing_keys": signing("self_signing", &self_signing),
            "user_signing_keys": signing("user_signing", &user_signing),
        })
        .to_string();
        let backup_info = json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": {
                "public_key": backup.megolm_v1_public_key().to_base64(),
                "signatures": {},
            },
            "count": 0,
            "etag": "0",
            "version": "1",
        })
        .to_string();
        let served = account.clone();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.method == "GET"
                    && let Some((_, kind)) = request.path.rsplit_once("/account_data/")
                {
                    return Some(served.get(kind).map_or_else(
                        || Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":"-"}"#.into()),
                        |content| Reply::Json(content.to_string()),
                    ));
                }
                if request.path.ends_with("/keys/query") {
                    return Some(Reply::Json(keys.clone()));
                }
                if request.path.ends_with("/room_keys/version") {
                    return Some(Reply::Json(backup_info.clone()));
                }
                None
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let kept = keep_only_new_key(&client, &RecoveryKey::new(new.to_base58())).await;
        let written = server
            .requests()
            .into_iter()
            .filter(|request| request.method == "PUT" && request.path.contains("/account_data/"))
            .collect();
        (kept, written, account, new.key_id().to_owned())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn old_copies_go_once_every_new_copy_opens_and_is_the_account_s_key() {
        let (kept, written, before, new) = keep_only_new_key_after(Spoilt::Nothing).await;
        assert!(kept);
        assert_eq!(written.len(), Recovery::KNOWN_SECRETS.len());
        for request in written {
            let name = request.path.rsplit_once("/account_data/").unwrap().1;
            let body: Value = serde_json::from_str(&request.body).unwrap();
            let copies = body["encrypted"].as_object().unwrap();
            assert_eq!(copies.keys().collect::<Vec<_>>(), [&new], "{name}");
            // Written back as it was read, and checked: the very same copy.
            assert_eq!(copies[&new], before[name]["encrypted"][&new], "{name}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_copy_that_does_not_open_leaves_every_old_copy() {
        let (kept, written, ..) = keep_only_new_key_after(Spoilt::LockedWithAnotherKey).await;
        assert!(!kept);
        assert!(written.is_empty(), "{written:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_copy_of_another_signing_key_leaves_every_old_copy() {
        let (kept, written, ..) = keep_only_new_key_after(Spoilt::AnotherSigningKey).await;
        assert!(!kept);
        assert!(written.is_empty(), "{written:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_copy_of_another_backup_key_leaves_every_old_copy() {
        let (kept, written, ..) = keep_only_new_key_after(Spoilt::AnotherBackupKey).await;
        assert!(!kept);
        assert!(written.is_empty(), "{written:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_secret_without_a_new_copy_leaves_every_old_copy() {
        let (kept, written, ..) = keep_only_new_key_after(Spoilt::NoNewCopy).await;
        assert!(!kept);
        assert!(written.is_empty(), "{written:?}");
    }

    // ----- setting up, against the fake homeserver --------------------------------------

    const NOT_FOUND: &str = r#"{"errcode":"M_NOT_FOUND","error":"-"}"#;

    /// A fake server for an account without an identity, recovery or a backup, whose
    /// upload of a new identity (`keys/device_signing/upload`) is answered by `upload`;
    /// and a client signed in to it.
    async fn uploading_to(
        upload: impl Fn(&fake::Request) -> Reply + Send + Sync + 'static,
    ) -> (fake::Server, Client) {
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/keys/device_signing/upload") {
                    return Some(upload(request));
                }
                let missing = request.method == "GET"
                    && (request.path.contains("/account_data/")
                        || request.path.ends_with("/room_keys/version"));
                missing.then(|| Reply::Status(404, NOT_FOUND.into()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        (server, client)
    }

    /// What the server answers to an upload without the right password: the ways to
    /// authenticate, and why not (`errcode`), when a password was given.
    fn password_wanted(errcode: Option<&str>) -> Reply {
        let mut body = json!({
            "flows": [{ "stages": ["m.login.password"] }],
            "params": {},
            "session": "uia-session",
        });
        if let Some(errcode) = errcode {
            body["errcode"] = json!(errcode);
            body["error"] = json!("Invalid password");
        }
        Reply::Status(401, body.to_string())
    }

    pub(in crate::matrix) fn uploads(server: &fake::Server) -> Vec<Value> {
        server
            .requests()
            .into_iter()
            .filter(|request| request.path.ends_with("/keys/device_signing/upload"))
            .map(|request| serde_json::from_str(&request.body).unwrap())
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_wants_the_password_gets_it_with_its_session_and_the_user() {
        let (server, client) = uploading_to(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap_or_default();
            match body["auth"]["password"].as_str() {
                None => password_wanted(None),
                Some("the password") => Reply::Json("{}".into()),
                Some(_) => password_wanted(Some("M_FORBIDDEN")),
            }
        })
        .await;
        // Without a password: asked for, and nothing published.
        let outcome = set_up(&client, None).await;
        assert!(
            matches!(outcome, RecoveryOutcome::NeedsPassword { rejected: false }),
            "{outcome:?}"
        );
        let sent = uploads(&server);
        assert_eq!(sent.len(), 1);
        assert!(sent[0]["auth"].is_null(), "{sent:?}");
        // A wrong one: refused as the server refuses it (401, M_FORBIDDEN).
        let wrong = Some(Zeroizing::new("not the password".to_owned()));
        let outcome = set_up(&client, wrong).await;
        assert!(
            matches!(outcome, RecoveryOutcome::NeedsPassword { rejected: true }),
            "{outcome:?}"
        );
        // The right one: sent with the server's session and the account it is for,
        // and the identity is published; set up goes on, as far as this server follows.
        let right = Some(Zeroizing::new("the password".to_owned()));
        let outcome = set_up(&client, right).await;
        assert!(
            !matches!(
                outcome,
                RecoveryOutcome::NeedsPassword { .. } | RecoveryOutcome::Web { .. }
            ),
            "{outcome:?}"
        );
        let last = uploads(&server).pop().unwrap();
        let auth = &last["auth"];
        assert_eq!(auth["type"], "m.login.password");
        assert_eq!(auth["password"], "the password");
        assert_eq!(auth["session"], "uia-session");
        assert_eq!(auth["identifier"]["type"], "m.id.user");
        assert_eq!(auth["identifier"]["user"], fake::ME);
        // The same identity each time: made once, uploaded when it was let through.
        let sent = uploads(&server);
        assert_eq!(sent.len(), 5, "{sent:?}");
        assert!(
            sent.iter()
                .all(|upload| upload["master_key"] == sent[0]["master_key"])
        );
        // On to the key backup: the next step of set up.
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.method == "POST"
                    && request.path.ends_with("/room_keys/version")),
            "{:?}",
            server.requests()
        );
    }

    /// The server takes no password, only an approval on the account's web page
    /// (MSC4312): its address, if it is one for a browser.
    async fn approval_asked_at(url: &str) -> RecoveryOutcome {
        let body = json!({
            "flows": [{ "stages": ["m.oauth"] }],
            "params": { "m.oauth": { "url": url } },
            "session": "uia-session",
        })
        .to_string();
        let (_server, client) = uploading_to(move |_| Reply::Status(401, body.clone())).await;
        set_up(&client, None).await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_takes_no_password_names_its_web_page() {
        let page = "https://account.example.org/account/?action=org.matrix.cross_signing_reset";
        let outcome = approval_asked_at(page).await;
        let RecoveryOutcome::Web { url: Some(url) } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(url, page);
        for not_a_page in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "not an address",
        ] {
            let outcome = approval_asked_at(not_a_page).await;
            assert!(
                matches!(outcome, RecoveryOutcome::Web { url: None }),
                "{not_a_page}: {outcome:?}"
            );
        }
    }

    /// The approval is tried after a refusal, and may be refused itself: the page is the one of
    /// the newest answer that names one for a browser.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_page_is_the_one_the_server_named_last() {
        const ONE: &str = "https://account.example.org/one";
        const TWO: &str = "https://account.example.org/two";
        let refusal = |page: Option<&str>| {
            let mut body = json!({
                "flows": [{ "stages": ["m.oauth"] }],
                "params": {},
                "session": "uia-session",
            });
            if let Some(page) = page {
                body["params"]["m.oauth"]["url"] = json!(page);
            }
            (401, body.to_string())
        };
        let forbidden = json!({ "errcode": "M_FORBIDDEN", "error": "-" }).to_string();
        let cases = [
            (Some(ONE), refusal(Some(TWO)), Some(TWO)),
            (Some(ONE), refusal(None), Some(ONE)),
            (Some(ONE), refusal(Some("file:///etc/passwd")), Some(ONE)),
            (None, refusal(Some(TWO)), Some(TWO)),
            (None, refusal(None), None),
            // Refused without the ways to go on.
            (Some(ONE), (403, forbidden), Some(ONE)),
        ];
        for (first, (status, second), page) in cases {
            let first = refusal(first).1;
            let (server, client) = uploading_to(move |request| {
                let upload: Value = serde_json::from_str(&request.body).unwrap();
                if upload["auth"].is_null() {
                    Reply::Status(401, first.clone())
                } else {
                    Reply::Status(status, second.clone())
                }
            })
            .await;
            let outcome = set_up(&client, None).await;
            let RecoveryOutcome::Web { url } = outcome else {
                panic!("{page:?}: {outcome:?}");
            };
            assert_eq!(url.as_deref(), page);
            let sent = uploads(&server);
            assert_eq!(sent.len(), 2, "{page:?}");
            let approval = json!({ "type": "m.oauth", "session": "uia-session" });
            assert_eq!(sent[1]["auth"], approval);
        }
    }

    async fn marked_unconfirmed(client: &Client) -> bool {
        matches!(
            client.state_store().get_custom_value(KEY_UNCONFIRMED).await,
            Ok(Some(_))
        )
    }

    /// The mark that a key was not yet said to be saved comes only once a key is being
    /// made: a set up or a new key stopped before that (a password wanted, a device not
    /// verified) leaves none, which would offer a new key at the next start for nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_key_being_made_is_marked_as_not_yet_saved() {
        let (_server, client) = uploading_to(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap_or_default();
            match body["auth"]["password"].as_str() {
                Some("the password") => Reply::Json("{}".into()),
                _ => password_wanted(None),
            }
        })
        .await;
        let outcome = set_up(&client, None).await;
        assert!(
            matches!(outcome, RecoveryOutcome::NeedsPassword { .. }),
            "{outcome:?}"
        );
        assert!(!marked_unconfirmed(&client).await);
        let outcome = reset_key(&client).await;
        assert!(matches!(outcome, RecoveryOutcome::Failed(_)), "{outcome:?}");
        assert!(!marked_unconfirmed(&client).await);
        // With the password, set up goes on to make the key: marked from then on.
        let right = Some(Zeroizing::new("the password".to_owned()));
        let _ = set_up(&client, right).await;
        assert!(marked_unconfirmed(&client).await);
    }

    // ----- against a homeserver -------------------------------------------------------
    //
    // Start one with `scripts/dev-homeserver.sh`; then
    // `cargo test recovery::tests -- --ignored --nocapture --test-threads=1`. Every test
    // makes its own account (see `verify::tests::new_account`).

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::matrix::verify::tests::{
        came, homeserver, new_account, trace, wait_for, worker_paths,
    };
    use crate::matrix::{
        BackupStatus, DevicesCmd, DevicesEvent, Identity, MatrixCmd, MatrixEvent, MatrixHandle,
        RecoveryStatus, SecretStoreMode, Security, WorkerOptions, spawn_with,
    };

    /// A plain SDK client (like Element would be) logged in as a new device, synced once.
    pub(in crate::matrix) async fn plain_login(name: &str, password: &str) -> Client {
        let client = Client::builder()
            .homeserver_url(homeserver())
            .build()
            .await
            .expect("client");
        client
            .matrix_auth()
            .login_username(name, password)
            .send()
            .await
            .expect("login");
        client
            .sync_once(SyncSettings::default())
            .await
            .expect("first sync");
        client
    }

    /// The worker's answer to the recovery request `request`.
    async fn answer(events: &mut crate::matrix::MatrixEventRx, request: u64) -> RecoveryOutcome {
        answer_and_status(events, request, &mut None).await
    }

    /// As [`answer`], and keeps the last encryption status that came before it.
    pub(in crate::matrix) async fn answer_and_status(
        events: &mut crate::matrix::MatrixEventRx,
        request: u64,
        status: &mut Option<Security>,
    ) -> RecoveryOutcome {
        let mut got = None;
        wait_for(events, "the answer about recovery", |e| {
            if let MatrixEvent::Security(now) = e {
                *status = Some(*now);
            }
            if let MatrixEvent::Devices(DevicesEvent::Recovery {
                request: r,
                outcome,
            }) = e
                && *r == request
            {
                got = Some(outcome.clone());
            }
            got.is_some()
        })
        .await;
        got.unwrap()
    }

    /// A worker logged in to a new account that has neither an identity nor recovery
    /// nor a backup; it offers the hint after login.
    async fn fresh(
        prefix: &str,
    ) -> (
        String,
        String,
        std::path::PathBuf,
        MatrixHandle,
        crate::matrix::MatrixEventRx,
    ) {
        let (name, password) = new_account(prefix).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        // `spawn` gives serve's options, which never offer the hint: the app's do.
        let options = WorkerOptions {
            recovery_hint: true,
            ..WorkerOptions::agent(SecretStoreMode::Auto)
        };
        let (a, mut events) = spawn_with(worker_paths(&root, "a"), options);
        a.send(MatrixCmd::LoginPassword {
            homeserver: homeserver(),
            username: name.clone(),
            password: password.clone().into(),
        });
        let (mut missing, mut hint) = (false, false);
        wait_for(&mut events, "no identity, and the hint", |e| {
            match e {
                MatrixEvent::Security(s) => {
                    missing =
                        s.identity == Identity::Missing && s.recovery == RecoveryStatus::NotSetUp;
                }
                MatrixEvent::Devices(DevicesEvent::RecoveryHint) => hint = true,
                _ => {}
            }
            missing && hint
        })
        .await;
        (name, password, root, a, events)
    }

    /// Sets recovery up through the worker as the app does: first without the
    /// password, which the server asks for, then with a wrong one, then with the right
    /// one. Returns the recovery key, once the device says recovery is ready.
    pub(in crate::matrix) async fn set_up_here(
        a: &MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
        password: &str,
    ) -> RecoveryKey {
        let mut status = None;
        a.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request: 1,
            password: None,
        }));
        // Servers that follow MSC3967 (Continuwuity, Tuwunel) take the account's first
        // identity without a password; others ask for it.
        let outcome = match answer_and_status(events, 1, &mut status).await {
            RecoveryOutcome::NeedsPassword { rejected: false } => {
                a.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
                    request: 2,
                    password: Some(Zeroizing::new("not the password".to_owned())),
                }));
                let outcome = answer_and_status(events, 2, &mut status).await;
                assert!(
                    matches!(outcome, RecoveryOutcome::NeedsPassword { rejected: true }),
                    "{outcome:?}"
                );
                a.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
                    request: 3,
                    password: Some(Zeroizing::new(password.to_owned())),
                }));
                answer_and_status(events, 3, &mut status).await
            }
            outcome => outcome,
        };
        let RecoveryOutcome::Done { key, old_key_left } = outcome else {
            panic!("recovery not set up: {outcome:?}");
        };
        assert!(!old_key_left);
        // As matrix-sdk writes it: 12 groups of four characters.
        assert_eq!(key.groups().count(), 12, "the key's groups");
        assert!(key.groups().all(|group| group.chars().count() == 4));
        let ready = |s: &Security| {
            s.recovery == RecoveryStatus::Ready
                && s.backup == BackupStatus::Enabled
                && s.identity == Identity::Present
                && s.signing_keys
                && s.master_key
        };
        // The status is told once, as it changes: that can be before the answer.
        if !status.as_ref().is_some_and(ready)
            && !came(events, "recovery ready, backing up", |e| {
                if let MatrixEvent::Security(now) = e {
                    status = Some(*now);
                }
                status.as_ref().is_some_and(ready)
            })
            .await
        {
            panic!("recovery is not ready: {status:?}");
        }
        key
    }

    /// Ends the worker's session on the server and stops the worker.
    pub(in crate::matrix) async fn log_out(
        handle: MatrixHandle,
        mut events: crate::matrix::MatrixEventRx,
    ) {
        handle.send(MatrixCmd::Logout);
        wait_for(&mut events, "the logout", |e| {
            matches!(e, MatrixEvent::LoggedOut)
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
    }

    /// A fresh account: recovery set up here (its identity made on the way, with the
    /// password), a backup on the server; a new device recovers with the key shown and
    /// reads a message older than itself.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn recovery_set_up_here_lets_a_new_device_read_older_messages() {
        trace();
        let (name, password, root, a, mut a_events) = fresh("ratrecset").await;
        let key = set_up_here(&a, &mut a_events, &password).await;
        // Set up already: not again over it.
        a.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request: 4,
            password: None,
        }));
        let outcome = answer(&mut a_events, 4).await;
        assert!(matches!(outcome, RecoveryOutcome::Failed(_)), "{outcome:?}");
        // Another device of the account writes a message; this device gets its key
        // and backs it up.
        let writer = plain_login(&name, &password).await;
        assert!(
            writer
                .encryption()
                .backups()
                .fetch_exists_on_server()
                .await
                .expect("backup asked for"),
            "no backup on the server"
        );
        let room = {
            use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
            use matrix_sdk::ruma::events::InitialStateEvent;
            use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
            let mut create = CreateRoom::new();
            create.initial_state = vec![
                InitialStateEvent::with_empty_state_key(
                    RoomEncryptionEventContent::with_recommended_defaults(),
                )
                .to_raw_any(),
            ];
            writer.create_room(create).await.expect("room")
        };
        let sent = room
            .send(RoomMessageEventContent::text_plain(
                "older than the new device",
            ))
            .await
            .expect("send")
            .response
            .event_id;
        // The new device: with the key, it gets the signing keys and the backup key,
        // and from the backup the message's key.
        let reader = plain_login(&name, &password).await;
        reader
            .encryption()
            .recovery()
            .recover(key.as_str())
            .await
            .expect("recovered with the key shown");
        let reader_room = reader.get_room(room.room_id()).expect("the room");
        let read = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let _ = reader
                    .encryption()
                    .backups()
                    .download_room_keys_for_room(room.room_id())
                    .await;
                if let Ok(event) = reader_room.event(&sent, None).await
                    && event.encryption_info().is_some()
                {
                    return event;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .expect("the message never decrypted from the backup");
        let text = read.raw().json().get();
        assert!(text.contains("older than the new device"), "{text}");
        let _ = reader.logout().await;
        let _ = room.leave().await;
        let _ = writer.logout().await;
        log_out(a, a_events).await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// The app ended before "I've saved it": its next start offers a new key, and once
    /// the user says the key is saved, no start does.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_key_never_said_to_be_saved_is_offered_anew_at_the_next_start() {
        trace();
        let (_name, password, root, a, mut a_events) = fresh("ratrecunsaved").await;
        set_up_here(&a, &mut a_events, &password).await;
        // Ended with the key on screen.
        a.send(MatrixCmd::Shutdown);
        while a_events.recv().await.is_some() {}
        let options = WorkerOptions {
            recovery_hint: true,
            ..WorkerOptions::agent(SecretStoreMode::Auto)
        };
        let (a, mut a_events) = spawn_with(worker_paths(&root, "a"), options);
        wait_for(&mut a_events, "the offer of a new key", |e| {
            matches!(e, MatrixEvent::Devices(DevicesEvent::KeyUnconfirmed))
        })
        .await;
        // "I have it": remembered on this login.
        a.send(MatrixCmd::Devices(DevicesCmd::KeyConfirmed));
        tokio::time::sleep(Duration::from_secs(2)).await;
        a.send(MatrixCmd::Shutdown);
        while a_events.recv().await.is_some() {}
        let (a, mut a_events) = spawn_with(worker_paths(&root, "a"), options);
        wait_for(
            &mut a_events,
            "recovery ready",
            |e| matches!(e, MatrixEvent::Security(s) if s.recovery == RecoveryStatus::Ready),
        )
        .await;
        let offered = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match a_events.recv().await {
                    Some(MatrixEvent::Devices(
                        DevicesEvent::KeyUnconfirmed | DevicesEvent::RecoveryHint,
                    )) => return true,
                    Some(_) => {}
                    None => return false,
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(!offered, "offered again after the key was said to be saved");
        log_out(a, a_events).await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A new recovery key: the old one opens nothing any more, the new one opens
    /// everything; every secret is kept under the new key alone.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_new_recovery_key_replaces_the_old_one() {
        trace();
        let (name, password, root, a, mut a_events) = fresh("ratrecreset").await;
        let old = set_up_here(&a, &mut a_events, &password).await;
        a.send(MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey {
            request: 5,
            may_lose: false,
        }));
        let RecoveryOutcome::Done {
            key: new,
            old_key_left,
        } = answer(&mut a_events, 5).await
        else {
            panic!("no new key");
        };
        assert!(!old_key_left, "copies under the old key were left");
        assert_ne!(new.as_str(), old.as_str());
        let other = plain_login(&name, &password).await;
        // Each secret is there once, under the new default key.
        let default = other
            .encryption()
            .secret_storage()
            .fetch_default_key_id()
            .await
            .expect("asked")
            .expect("a default key")
            .deserialize()
            .expect("readable")
            .key_id;
        for secret in Recovery::KNOWN_SECRETS {
            let raw = other
                .account()
                .fetch_account_data(GlobalAccountDataEventType::from(secret.to_owned()))
                .await
                .expect("asked")
                .unwrap_or_else(|| panic!("{secret} not stored"));
            let content = raw
                .deserialize_as_unchecked::<SecretEventContent>()
                .expect("a secret");
            let keys: Vec<_> = content.encrypted.keys().collect();
            assert_eq!(keys, [&default], "{secret}");
        }
        // As matrix-sdk opens them: every secret with the new key, nothing with the old.
        let storage = other.encryption().secret_storage();
        let store = storage
            .open_secret_store(new.as_str())
            .await
            .expect("the new key opens the store");
        for secret in Recovery::KNOWN_SECRETS {
            let opened = store.get_secret(secret.clone()).await.expect("opens");
            assert!(opened.is_some(), "{secret} not under the new key");
        }
        assert!(storage.open_secret_store(old.as_str()).await.is_err());
        assert!(
            other
                .encryption()
                .recovery()
                .recover(old.as_str())
                .await
                .is_err(),
            "the old key still works"
        );
        other
            .encryption()
            .recovery()
            .recover(new.as_str())
            .await
            .expect("the new key works");
        let _ = other.logout().await;
        log_out(a, a_events).await;
        let _ = std::fs::remove_dir_all(root);
    }
}
