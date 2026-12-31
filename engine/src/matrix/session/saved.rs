//! The session file, `session.json`: the login with its tokens, and the passphrase of the stores
//! or the keyring entry that holds it. What is in it, reading and writing it, and saving the
//! tokens that a running session was given anew.
//!
//! Nothing in here may be printed: the types have no `Debug` on purpose.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::UserSession;
use matrix_sdk::{AuthSession, Client};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use super::slow_disk;
use super::{OnDisk, on_disk};
use crate::matrix::auth::{ReauthKind, ReauthTarget, format};
use crate::matrix::keyring::{KeyringKey, PassphraseFileStore};
use crate::paths::Paths;

fn is_false(value: &bool) -> bool {
    !*value
}

/// What is written to `session.json` (mode 0600).
/// Intentionally omits `#[derive(Debug)]` so secrets cannot be printed by debug logs.
#[derive(Serialize, Deserialize)]
pub(super) struct Saved {
    pub(super) homeserver: String,
    /// Encrypts the local SDK stores when stored on disk; `None` when held in the OS keyring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) soft_logout: bool,
    pub(super) auth: SavedAuth,
    /// Only in the session file of a store set aside whose keyring entry a new login of
    /// the same account and device took over: the profile part of the name of the entry
    /// that holds its passphrase now ([`super::set_aside::aside_keyring_profile`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) keyring_profile: Option<String>,
    /// Whether what waited in the send queue came back in a later session
    /// ([`super::mark_queue_taken`]). `false` from the end of a session on, none where an older
    /// build ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_taken: Option<bool>,
    /// The drafts in the store come back in a later session too: this build saw the session
    /// end, for good or until a login again (which may bring a new device, and set the store
    /// aside). An older build ended it otherwise: what became of its drafts nobody can tell.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) gives_drafts: bool,
    /// When it was set aside, in milliseconds since 1970: later than any other here
    /// (`set_aside::date_aside`). None if an older build did it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) set_aside_at: Option<u64>,
}

/// The keyring entry of the passphrase `saved` names (where it is not in the file).
pub(super) fn saved_key(saved: &Saved, profile: &str) -> KeyringKey {
    saved
        .auth
        .target(&saved.homeserver)
        .keyring_key(saved.keyring_profile.as_deref().unwrap_or(profile))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum SavedAuth {
    Password {
        session: MatrixSession,
    },
    Browser {
        client_id: String,
        session: UserSession,
    },
    /// Soft-logged-out state: expired tokens are dropped while keeping identity metadata and
    /// passphrase placement for re-authentication.
    Reauth {
        target: ReauthTarget,
    },
    /// The server ended the session for good: the tokens are gone, but the file stays
    /// with the store, as the passphrase it holds (or the keyring entry it names, which
    /// stays too) is the only way to open the store again. The next login sets both
    /// aside together ([`super::set_aside::move_aside_store`]). A kind of its own, so that an
    /// older build takes the file for damaged rather than for a soft logout of a device that no
    /// longer exists.
    Ended {
        target: ReauthTarget,
    },
}

/// Up to 1.8 a login by the browser was saved as one with a password. Its tokens cannot
/// be renewed (the client id they need was not kept), but it can be told by them where
/// the account service is the Matrix Authentication Service, as on matrix.org: the
/// browser then renews the login, with the same device and store. (Let run until the
/// service refuses to renew the tokens, it would have ended for good.)
fn browser_login_in_disguise(session: &MatrixSession) -> bool {
    let refresh = session.tokens.refresh_token.as_deref();
    refresh.is_some_and(|token| token.starts_with("mar_"))
}

impl SavedAuth {
    /// Whether this device has to log in again before its store is opened.
    pub(super) fn waits_for_a_login(&self) -> bool {
        match self {
            Self::Password { session } => browser_login_in_disguise(session),
            Self::Browser { .. } => false,
            Self::Reauth { .. } | Self::Ended { .. } => true,
        }
    }

    pub(super) fn target(&self, homeserver: &str) -> ReauthTarget {
        match self {
            Self::Password { session } => ReauthTarget {
                homeserver: homeserver.to_owned(),
                user_id: session.meta.user_id.to_string(),
                device_id: session.meta.device_id.to_string(),
                kind: if browser_login_in_disguise(session) {
                    ReauthKind::Browser
                } else {
                    ReauthKind::Password
                },
                client_id: None,
            },
            Self::Browser { client_id, session } => ReauthTarget {
                homeserver: homeserver.to_owned(),
                user_id: session.meta.user_id.to_string(),
                device_id: session.meta.device_id.to_string(),
                kind: ReauthKind::Browser,
                client_id: Some(client_id.clone()),
            },
            Self::Reauth { target } | Self::Ended { target } => target.clone(),
        }
    }
}

/// What was read is not what was written there.
const DAMAGED: &str = "the file is damaged";

/// The session file, as the place of the passphrase where it is not in the keyring:
/// each read and write is a step on the blocking threads.
pub(super) struct DiskSessionFile(pub(super) PathBuf);

impl PassphraseFileStore for DiskSessionFile {
    async fn read_passphrase(&self) -> std::result::Result<Option<String>, String> {
        let path = self.0.clone();
        on_disk(move |_| {
            let json = std::fs::read(&path).map_err(|err| err.to_string())?;
            let saved: Saved = serde_json::from_slice(&json).map_err(|_| DAMAGED.to_owned())?;
            Ok(saved.passphrase)
        })
        .await
    }

    async fn write_passphrase(
        &mut self,
        passphrase: Option<&str>,
    ) -> std::result::Result<(), String> {
        let (path, passphrase) = (self.0.clone(), passphrase.map(str::to_owned));
        on_disk(move |disk| {
            let json = std::fs::read(&path).map_err(|err| err.to_string())?;
            let mut saved: Saved = serde_json::from_slice(&json).map_err(|_| DAMAGED.to_owned())?;
            saved.passphrase = passphrase;
            write_saved(disk, &path, &saved).map_err(|err| err.to_string())
        })
        .await
    }
}

pub(super) fn read_saved(_: &OnDisk, paths: &Paths) -> Option<Saved> {
    let json = std::fs::read(paths.session_file()).ok()?;
    serde_json::from_slice(&json).ok()
}

#[cfg(test)]
pub(super) fn read_saved_key(disk: &OnDisk, paths: &Paths) -> Option<KeyringKey> {
    let saved = read_saved(disk, paths)?;
    Some(saved_key(&saved, &paths.profile))
}

/// The account a saved session is of.
pub(super) fn saved_user(saved: &Saved) -> String {
    saved.auth.target(&saved.homeserver).user_id
}

/// Writes one field of a session file, or takes it out.
pub(super) fn write_field(
    disk: &OnDisk,
    file: &Path,
    field: &str,
    to: Option<serde_json::Value>,
) -> Result<()> {
    write_fields(disk, file, [(field, to)])
}

/// The same with several, at once.
pub(super) fn write_fields<const N: usize>(
    disk: &OnDisk,
    file: &Path,
    all: [(&str, Option<serde_json::Value>); N],
) -> Result<()> {
    let mut fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&std::fs::read(file)?)?;
    for (field, to) in all {
        match to {
            Some(to) => fields.insert(field.to_owned(), to),
            None => fields.remove(field),
        };
    }
    write_private(disk, file, &serde_json::to_vec_pretty(&fields)?)
}

pub(super) fn write_saved(disk: &OnDisk, path: &Path, saved: &Saved) -> Result<()> {
    let json = serde_json::to_vec_pretty(saved)?;
    write_private(disk, path, &json)
}

/// Writes a private file (0600) whole: a new file, on the disk before it takes the old
/// one's place, and the folder after ([`crate::storage::write_whole`]), so a crash
/// never leaves half of one, nor an old session file with a used refresh token.
///
/// What an earlier write that was cut short left of it goes first.
fn write_private(disk: &OnDisk, path: &Path, bytes: &[u8]) -> Result<()> {
    remove_halves(disk, path);
    crate::storage::write_whole(path, bytes, crate::storage::Readers::Owner)
        .with_context(|| format!("could not write {}", path.display()))
}

/// Removes what writes of the private file at `path` left when they were cut short: this
/// build's and, under its own name, an older build's. The profile is this program's alone
/// while it runs ([`crate::lock`]), so no other one is writing.
pub(super) fn remove_halves(_: &OnDisk, path: &Path) {
    let _ = std::fs::remove_file(path.with_extension("json.tmp"));
    crate::storage::remove_written_halves(path);
}

/// matrix-rat's own mark of the form the profile is kept in ([`format`](mod@format)).
pub(super) fn format_file(paths: &Paths) -> PathBuf {
    paths.data_dir.join("format")
}

/// The profile's mark. Read with a bound: a file longer than a mark is not one.
pub(super) fn read_format(_: &OnDisk, paths: &Paths) -> format::Found {
    let Ok(file) = std::fs::File::open(format_file(paths)) else {
        return format::read(None);
    };
    let mut text = String::new();
    match file.take(format::MOST as u64 + 1).read_to_string(&mut text) {
        Ok(_) => format::read(Some(&text)),
        Err(_) => format::read(None),
    }
}

/// After a good open: this build's mark, unless it is there. A newer one is only met
/// here when it speaks for nothing (a start stops at one while there is a session file
/// or a store, and offers no login), so it is written over.
pub(super) fn mark_format(disk: &OnDisk, paths: &Paths) {
    if read_format(disk, paths) == (format::Found::Usable { due: false }) {
        return;
    }
    if let Err(err) = write_private(disk, &format_file(paths), format::mark().as_bytes()) {
        tracing::warn!(
            why = %crate::logsafe::kind_any(&err),
            "could not write the profile's format mark"
        );
    }
}

pub(super) fn client_auth(client: &Client) -> Result<(SavedAuth, AuthSession, ReauthTarget)> {
    let homeserver = client.homeserver().to_string();
    // Not `matrix_auth().session()`: against its own documentation that one has an answer
    // for a login by the browser too, whose tokens would then be renewed the way of a
    // login with a password, which account services refuse.
    let Some(session) = client.session() else {
        bail!("no session to save");
    };
    let auth = match &session {
        AuthSession::Matrix(session) => SavedAuth::Password {
            session: session.clone(),
        },
        AuthSession::OAuth(session) => SavedAuth::Browser {
            client_id: session.client_id.as_str().to_owned(),
            session: session.user.clone(),
        },
        _ => bail!("an unknown kind of login"),
    };
    let target = auth.target(&homeserver);
    Ok((auth, session, target))
}

/// Saves refreshed access/refresh tokens during a running session without contacting
/// D-Bus. The session file is written whole, on the blocking threads. That goes on when
/// this is dropped: `turn` is held until the file is written, for those who wait for it.
pub async fn save_tokens(
    paths: &Paths,
    client: &Client,
    passphrase: &str,
    in_keyring: bool,
    keyring_profile: Option<&str>,
    turn: impl Send + 'static,
) -> Result<()> {
    let (auth, _, _) = client_auth(client)?;
    let saved = Saved {
        homeserver: client.homeserver().to_string(),
        passphrase: (!in_keyring).then(|| passphrase.to_owned()),
        soft_logout: false,
        auth,
        keyring_profile: keyring_profile.filter(|_| in_keyring).map(str::to_owned),
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    let path = paths.session_file();
    on_disk(move |disk| {
        let _turn = turn;
        #[cfg(test)]
        let _slow = slow_disk::wait(&path);
        write_saved(disk, &path, &saved)
    })
    .await
}

#[cfg(test)]
mod tests;
