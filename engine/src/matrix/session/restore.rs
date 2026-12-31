//! The app starts: is there a session on the disk, does this version know how to read it, do its
//! stores open? Then it goes on without a login. If not, this says what the user is told instead.

use matrix_sdk::AuthSession;
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession};

use super::caches::CACHES_SET_ASIDE;
use super::closing::let_go;
use super::saved::{
    DiskSessionFile, Saved, SavedAuth, mark_format, read_format, saved_key, write_field,
};
use super::set_aside::{keep_entry_of_set_asides, mode_in_place, moves_passphrase};
use super::stores::{STORE_IN_USE, STORE_UNREADABLE, StoreInUse, open_store, store_has_keys};
use super::{OnDisk, on_disk};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{ActiveSession, Blocked, Hold, RestoreOutcome, format};
use crate::matrix::keyring::{
    KeyringBackend, ResolvePassphraseError, SecretServiceKeyring, SecretStoreMode,
    resolve_passphrase,
};
use crate::matrix::reason::{explain, explain_any};
use crate::matrix::saving::Saving;
use crate::paths::Paths;

/// Restores the saved session, if there is one.
#[cfg(test)]
pub async fn restore(paths: &Paths, options: &WorkerOptions) -> RestoreOutcome {
    restore_with(paths, options, &SecretServiceKeyring::new()).await
}

pub(in crate::matrix) async fn restore_tracked(
    paths: &Paths,
    options: &WorkerOptions,
    slot: Option<&crate::matrix::ActiveClientSlot>,
) -> RestoreOutcome {
    restore_with_slot(paths, options, &SecretServiceKeyring::new(), slot).await
}

/// What a start's first look at the profile found ([`first_look`]).
enum FirstLook {
    /// A newer matrix-rat's profile: the version to use, if its mark named one.
    Newer(Option<String>),
    NoSession,
    /// The session file is there but could not be read.
    Unreadable(std::io::Error),
    /// The session file is not one.
    Damaged,
    Saved {
        saved: Box<Saved>,
        has_store: bool,
    },
}

/// A start's first look at the profile: its mark, its session file, whether it has a
/// store.
fn first_look(disk: &OnDisk, paths: &Paths) -> FirstLook {
    let path = paths.session_file();
    // A newer matrix-rat's profile: nothing of it is read, opened or changed, and no
    // login is offered (it would set its store aside for one this build made).
    if let format::Found::Newer(since) = read_format(disk, paths)
        && (path.exists() || paths.store_dir().exists())
    {
        return FirstLook::Newer(since);
    }
    if !path.exists() {
        return FirstLook::NoSession;
    }
    let json = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) => return FirstLook::Unreadable(err),
    };
    match serde_json::from_slice(&json) {
        Ok(saved) => FirstLook::Saved {
            saved: Box::new(saved),
            has_store: paths.store_dir().exists(),
        },
        Err(_) => FirstLook::Damaged,
    }
}

#[cfg(test)]
pub async fn restore_with<K: KeyringBackend>(
    paths: &Paths,
    options: &WorkerOptions,
    keyring: &K,
) -> RestoreOutcome {
    restore_with_slot(paths, options, keyring, None).await
}

async fn restore_with_slot<K: KeyringBackend>(
    paths: &Paths,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&crate::matrix::ActiveClientSlot>,
) -> RestoreOutcome {
    let path = paths.session_file();
    let look = {
        let files = paths.clone();
        on_disk(move |disk| first_look(disk, &files)).await
    };
    let (saved, has_store) = match look {
        FirstLook::Newer(since) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Newer,
                format::newer_reason(since.as_deref()),
            ));
        }
        FirstLook::NoSession => return RestoreOutcome::NoSession,
        FirstLook::Unreadable(err) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unreadable,
                format!("Could not read saved session ({err}); your local store was kept intact."),
            ));
        }
        FirstLook::Damaged => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unusable,
                "The saved session file is damaged; it and your local store were kept.",
            ));
        }
        FirstLook::Saved { saved, has_store } => (*saved, has_store),
    };

    // The server ended it: the login screen, as with no session. The file stays with
    // the store until a login sets both aside.
    if matches!(saved.auth, SavedAuth::Ended { .. }) {
        return RestoreOutcome::NoSession;
    }

    // Its store was set aside once and moved back by hand: what waits in it from now on was
    // taken by nobody.
    if saved.queue_taken == Some(true) {
        let file = path.clone();
        if on_disk(move |disk| write_field(disk, &file, "queue_taken", None).is_err()).await {
            tracing::warn!("could not take the mark of a store set aside off a session");
        }
    }

    let target = saved.auth.target(&saved.homeserver);
    let key = saved_key(&saved, &paths.profile);
    let mut disk_file = DiskSessionFile(path);

    // A passphrase moved into or out of the keyring writes over or deletes its entry:
    // stores set aside that name the entry keep what it holds first. When they cannot,
    // the passphrase stays where it is this time.
    let mut mode = options.secret_store;
    if moves_passphrase(mode, keyring, &saved)
        && keep_entry_of_set_asides(
            paths,
            &key,
            mode == SecretStoreMode::File,
            keyring,
            &Saving::default(),
        )
        .await
        .is_err()
    {
        tracing::warn!("could not keep the passphrase of a store set aside: none moved now");
        mode = mode_in_place(&saved);
    }
    let resolved = match resolve_passphrase(
        mode,
        saved.passphrase.as_deref(),
        &key,
        keyring,
        &mut disk_file,
    )
    .await
    {
        Ok(ok) => ok,
        Err(err) => {
            let hold = match err {
                ResolvePassphraseError::FileStore(_) => Hold::Unreadable,
                ResolvePassphraseError::KeyringLocked(_)
                | ResolvePassphraseError::KeyringUnavailable(_)
                | ResolvePassphraseError::KeyringFailed(_)
                | ResolvePassphraseError::MissingFromKeyring => Hold::Keyring,
            };
            return RestoreOutcome::Blocked(Blocked::new(hold, err.user_message(has_store)));
        }
    };

    if !has_store {
        return RestoreOutcome::Blocked(Blocked::new(
            Hold::Unusable,
            "Saved session exists, but the local encrypted store is missing.",
        ));
    }
    // Nothing is opened over a store without its keys: the SDK would make new ones.
    let files = paths.clone();
    match on_disk(move |disk| store_has_keys(disk, &files)).await {
        Ok(true) => {}
        Ok(false) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unusable,
                "The local store has no encryption keys (its crypto database is missing or \
                 empty); it was kept as it is.",
            ));
        }
        Err(_) => {
            return RestoreOutcome::Blocked(Blocked::new(Hold::Unreadable, STORE_UNREADABLE));
        }
    }

    if saved.soft_logout || saved.auth.waits_for_a_login() {
        return RestoreOutcome::NeedReauth {
            target,
            passphrase: resolved.passphrase,
            in_keyring: resolved.in_keyring,
            // As the session file names it: the login again keeps the entry.
            keyring_profile: saved.keyring_profile,
            reason: None,
        };
    }

    let ((client, crypto), caches_set_aside) = match open_store(
        paths,
        &saved.homeserver,
        &resolved.passphrase,
        options.back_pagination,
        slot,
    )
    .await
    {
        Ok(opened) => opened,
        Err(err) if err.is::<StoreInUse>() => {
            return RestoreOutcome::Blocked(Blocked::new(Hold::Unreadable, STORE_IN_USE));
        }
        Err(err) => {
            return RestoreOutcome::Blocked(Blocked::new(
                Hold::Unreadable,
                format!(
                    "Could not open local encrypted store: {}",
                    explain_any(&err)
                ),
            ));
        }
    };
    let session = match saved.auth {
        SavedAuth::Password { session } => AuthSession::Matrix(session),
        SavedAuth::Browser { client_id, session } => AuthSession::OAuth(Box::new(OAuthSession {
            client_id: ClientId::new(client_id),
            user: session,
        })),
        SavedAuth::Reauth { .. } | SavedAuth::Ended { .. } => unreachable!("handled above"),
    };
    if let Err(err) = client.restore_session(session).await {
        let_go(client, paths).await;
        return RestoreOutcome::Blocked(Blocked::new(
            Hold::Unreadable,
            format!(
                "Could not restore your session: {}. Your local store was kept intact.",
                explain(&err)
            ),
        ));
    }
    crate::matrix::search::prune_stale_search_indexes(&client, &paths.search_dir()).await;
    let files = paths.clone();
    on_disk(move |disk| mark_format(disk, &files)).await;

    let session = ActiveSession {
        client,
        passphrase: resolved.passphrase,
        in_keyring: resolved.in_keyring,
        keyring_profile: saved.keyring_profile.filter(|_| resolved.in_keyring),
        crypto,
        target,
    };
    if caches_set_aside {
        RestoreOutcome::Running {
            session,
            notice: Some(CACHES_SET_ASIDE.to_owned()),
        }
    } else {
        RestoreOutcome::Restored(session)
    }
}

#[cfg(test)]
mod tests;
