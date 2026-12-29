//! The end of a session on the disk. If the user logs out, everything of the account is deleted;
//! what is or may be another one's stays. If the server ended the session, only the tokens go,
//! since the next login may still need the stores; and if the server just wants the user to log
//! in again, the file says so.
//!
//! The stores are closed before that, in `closing.rs`.

use anyhow::Result;

use super::saved::{
    Saved, SavedAuth, format_file, read_saved, remove_halves, saved_key, saved_user, write_saved,
};
use super::set_aside::{own_set_asides, set_aside_paths};
use super::{OnDisk, by_code, on_disk};
use crate::matrix::auth::{ActiveSession, ReauthTarget};
use crate::matrix::keyring::{KeyringBackend, KeyringKey, SecretServiceKeyring};
use crate::paths::Paths;

/// Marks the saved session ended, for when the server no longer accepts it: its tokens
/// go, but the session file stays, with the passphrase of the stores (or the keyring
/// entry that holds it, which stays too), until the next login sets both aside together.
/// Whether that is written ([`Saved::gives_drafts`]).
pub async fn forget(paths: &Paths, target: Option<&ReauthTarget>) -> bool {
    forget_with(paths, target, &SecretServiceKeyring::new()).await
}

pub async fn forget_with<K: KeyringBackend>(
    paths: &Paths,
    target: Option<&ReauthTarget>,
    _keyring: &K,
) -> bool {
    // The search index is a folder of many files, and this runs in the worker's loop,
    // which must not stop for them.
    let files = paths.clone();
    let target = target.cloned();
    on_disk(move |disk| {
        let marked = mark_ended(disk, &files, target);
        let _ = std::fs::remove_dir_all(files.search_dir());
        marked
    })
    .await
}

/// The session file, its tokens dropped and marked ended. A file that cannot be read is
/// left as it is: it may still hold the passphrase. Whether it was written.
pub(super) fn mark_ended(disk: &OnDisk, paths: &Paths, target: Option<ReauthTarget>) -> bool {
    let path = paths.session_file();
    let Some(saved) = read_saved(disk, paths) else {
        return false;
    };
    let target = target.unwrap_or_else(|| saved.auth.target(&saved.homeserver));
    let ended = Saved {
        homeserver: saved.homeserver,
        passphrase: saved.passphrase,
        soft_logout: false,
        auth: SavedAuth::Ended { target },
        keyring_profile: saved.keyring_profile,
        queue_taken: Some(false),
        gives_drafts: true,
        set_aside_at: None,
    };
    let written = write_saved(disk, &path, &ended);
    if written.is_err() {
        tracing::warn!("could not mark the session ended");
    }
    written.is_ok()
}

/// Removes everything a session left behind, for an explicit logout: the session,
/// its stores, the stores set aside at earlier logins of the same account (with their
/// keyring entries) and the search index. Stores set aside of other accounts, and those
/// whose account is not known (an older build's `store.previous`, a session file that
/// cannot be read), stay with their keyring entries: their keys may exist nowhere
/// else. What the account kept in the app's storage (saved messages, kept notes) the
/// app removes when told (`MatrixEvent::LoggedOut`).
pub async fn clear(paths: &Paths, target: Option<&ReauthTarget>) {
    clear_with(paths, target, &SecretServiceKeyring::new()).await;
}

pub async fn clear_with<K: KeyringBackend>(
    paths: &Paths,
    target: Option<&ReauthTarget>,
    keyring: &K,
) {
    // As in `forget_with`: the stores are many files.
    let files = paths.clone();
    let named = target.map(|target| target.user_id.clone());
    let (mut keys, kept, current_known, unknown_stays) = on_disk(move |disk| {
        // The entry a session file names for its passphrase: none where the passphrase
        // is in the file.
        let entry = |saved: &Saved| {
            saved
                .passphrase
                .is_none()
                .then(|| saved_key(saved, &files.profile))
        };
        let saved = read_saved(disk, &files);
        let ours = saved.as_ref().map(saved_user).or(named);
        let mut keys: Vec<KeyringKey> = saved.as_ref().and_then(entry).into_iter().collect();
        for aside in ours
            .as_deref()
            .map(|user| own_set_asides(disk, &files, user))
            .unwrap_or_default()
        {
            keys.extend(read_saved(disk, &aside).as_ref().and_then(entry));
            let _ = std::fs::remove_dir_all(&aside.data_dir);
        }
        let _ = std::fs::remove_file(files.session_file());
        remove_halves(disk, &files.session_file());
        let _ = std::fs::remove_dir_all(files.store_dir());
        // What a login by QR code that was cut short left.
        let _ = std::fs::remove_dir_all(files.login_store_dir());
        let _ = std::fs::remove_file(format_file(&files));
        let _ = std::fs::remove_dir_all(files.search_dir());
        crate::storage::remove_with_siblings(&files.pending_drafts_file());
        // What the stores that stay name is theirs; one whose session file cannot be
        // read may name any entry.
        let staying: Vec<Option<Saved>> = set_aside_paths(disk, &files)
            .iter()
            .map(|aside| read_saved(disk, aside))
            .collect();
        let kept: std::collections::HashSet<KeyringKey> =
            staying.iter().flatten().filter_map(entry).collect();
        let unknown_stays = staying.iter().any(Option::is_none);
        (keys, kept, saved.is_some(), unknown_stays)
    })
    .await;
    // Once more where it is not gone: a late connection may have made its journal there again.
    if !by_code::delete(&paths.store_dir()).await {
        tracing::warn!("could not delete the store while logging out");
    }
    // Without its session file, the entry the account's session would have by its
    // name, unless a store that stays may need it.
    if let Some(target) = target
        && !current_known
        && !unknown_stays
    {
        keys.push(target.keyring_key(&paths.profile));
    }
    keys.retain(|key| !kept.contains(key));
    let mut seen = std::collections::HashSet::new();
    for key in keys {
        if !seen.insert(key.clone()) {
            continue;
        }
        if let Err(err) = keyring.delete(&key).await {
            tracing::debug!(
                why = %crate::logsafe::kind(&err),
                "could not delete a keyring entry while logging out"
            );
        }
    }
}

/// Records a soft logout on disk: drops expired tokens while preserving the target device,
/// passphrase placement, and `<data>/store`. Written on the blocking threads.
pub async fn mark_soft_logout(paths: &Paths, active: &ActiveSession) -> Result<()> {
    let saved = Saved {
        homeserver: active.target.homeserver.clone(),
        passphrase: (!active.in_keyring).then(|| active.passphrase.clone()),
        soft_logout: true,
        auth: SavedAuth::Reauth {
            target: active.target.clone(),
        },
        keyring_profile: active.keyring_profile.clone().filter(|_| active.in_keyring),
        queue_taken: None,
        gives_drafts: true,
        set_aside_at: None,
    };
    let path = paths.session_file();
    on_disk(move |disk| write_saved(disk, &path, &saved)).await
}

#[cfg(test)]
mod tests;
