//! The server wants the user to log in again, and the same account and device come back: the
//! stores stay where they are, and only the session file is written anew. If it is somebody else
//! after all, or the stores have lost their keys, the login counts as a new one (`new_login.rs`).

use anyhow::{Result, anyhow, bail};
#[cfg(test)]
use matrix_sdk::Client;

use super::closing::let_go;
use super::new_login::{Login, commit_fresh_session_tracked};
use super::on_disk;
use super::saved::{Saved, mark_format, write_saved};
use super::set_aside::{keep_entry_of_set_asides, login_takes_entry};
use super::stores::{STORE_UNREADABLE, open_store, store_has_keys};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{
    ActiveSession, ReauthDecision, ReauthOutcome, ReauthTarget, other_account, same_account,
    verify_reauth_identity,
};
use crate::matrix::keyring::{KeyringBackend, SecretStoreMode, prepare_passphrase_for_save};
use crate::matrix::saving::Saving;
use crate::paths::Paths;

/// `kept_profile`: the profile part of the name of the keyring entry the session had,
/// where it is not the profile's own (a store set aside by a login of the same device
/// and moved back by hand), as the restore or the soft logout found it
/// ([`super::RestoreOutcome::NeedReauth`]): it is kept, so that the store goes on opening.
#[expect(
    clippy::too_many_arguments,
    reason = "preserves reauth session metadata and tracks the newly built SQLite Client"
)]
pub(super) async fn commit_preserved_reauth<K: KeyringBackend>(
    paths: &Paths,
    login: Login,
    existing_passphrase: &str,
    was_in_keyring: bool,
    kept_profile: Option<&str>,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&crate::matrix::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ActiveSession> {
    let Login {
        homeserver,
        auth,
        session: auth_session,
        target,
    } = login;
    let kept_profile = kept_profile.map(str::to_owned);
    let key = target.keyring_key(kept_profile.as_deref().unwrap_or(&paths.profile));
    // A passphrase moved into or out of the keyring writes over or deletes the entry:
    // stores set aside that name it keep what it holds first; when they cannot, the
    // passphrase stays where it was.
    let mut mode = options.secret_store;
    let moves = if was_in_keyring {
        mode == SecretStoreMode::File
    } else {
        login_takes_entry(mode, keyring)
    };
    if moves
        && keep_entry_of_set_asides(paths, &key, mode == SecretStoreMode::File, keyring, saving)
            .await
            .is_err()
    {
        tracing::warn!("could not keep the passphrase of a store set aside: none moved now");
        mode = if was_in_keyring {
            SecretStoreMode::Keyring
        } else {
            SecretStoreMode::File
        };
    }
    saving.begins();
    let file_passphrase = prepare_passphrase_for_save(mode, keyring, &key, existing_passphrase)
        .await
        .map_err(|err| anyhow!("could not store passphrase in keyring: {err}"))?;
    let in_keyring = file_passphrase.is_none();

    // A damaged cache is set aside here too (the login again has its own words).
    let ((client, crypto), _) = open_store(
        paths,
        &homeserver,
        existing_passphrase,
        options.back_pagination,
        slot,
    )
    .await?;
    let started: Result<()> = async {
        client.restore_session(auth_session).await?;
        crate::matrix::search::prune_stale_search_indexes(&client, &paths.search_dir()).await;
        let saved = Saved {
            homeserver,
            passphrase: file_passphrase,
            soft_logout: false,
            auth,
            keyring_profile: kept_profile.clone().filter(|_| in_keyring),
            queue_taken: None,
            gives_drafts: false,
            set_aside_at: None,
        };
        let files = paths.clone();
        on_disk(move |disk| -> Result<()> {
            write_saved(disk, &files.session_file(), &saved)?;
            mark_format(disk, &files);
            Ok(())
        })
        .await
    }
    .await;
    if let Err(err) = started {
        let_go(client, paths).await;
        return Err(err);
    }

    if was_in_keyring && !in_keyring {
        let _ = keyring.delete(&key).await;
    }

    Ok(ActiveSession {
        client,
        passphrase: existing_passphrase.to_owned(),
        in_keyring,
        keyring_profile: kept_profile.filter(|_| in_keyring),
        crypto,
        target,
    })
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "what a login again keeps of the session it renews, one value each"
)]
async fn finish_reauth<K: KeyringBackend>(
    paths: &Paths,
    mem_client: Client,
    expected: &ReauthTarget,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    keyring: &K,
) -> Result<ReauthOutcome> {
    finish_reauth_tracked(
        paths,
        Login::of(&mem_client)?,
        expected,
        existing_passphrase,
        was_in_keyring,
        keyring_profile,
        options,
        keyring,
        None,
        &Saving::default(),
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "what a login again keeps of the session it renews, one value each"
)]
pub(super) async fn finish_reauth_tracked<K: KeyringBackend>(
    paths: &Paths,
    login: Login,
    expected: &ReauthTarget,
    existing_passphrase: &str,
    was_in_keyring: bool,
    keyring_profile: Option<&str>,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&crate::matrix::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ReauthOutcome> {
    let actual = &login.target;
    // A store without its keys is not kept: it is set aside as it is. One that cannot
    // be looked into just now decides nothing. For another account nobody looks.
    let has_keys = if same_account(&expected.user_id, &actual.user_id) {
        let files = paths.clone();
        on_disk(move |disk| store_has_keys(disk, &files))
            .await
            .map_err(|_| anyhow!(STORE_UNREADABLE))?
    } else {
        false
    };
    match verify_reauth_identity(
        &expected.user_id,
        &expected.device_id,
        Some(&actual.user_id),
        Some(&actual.device_id),
        has_keys,
    ) {
        ReauthDecision::OtherAccount => {
            tracing::warn!("logged in again as another account: not kept");
            bail!(other_account(&expected.user_id, &actual.user_id))
        }
        ReauthDecision::KeepStore => {
            let session = commit_preserved_reauth(
                paths,
                login,
                existing_passphrase,
                was_in_keyring,
                keyring_profile,
                options,
                keyring,
                slot,
                saving,
            )
            .await?;
            Ok(ReauthOutcome {
                session,
                kept_device: true,
            })
        }
        ReauthDecision::ReplaceStore { reason } => {
            tracing::warn!(%reason, "re-authentication cannot reuse the existing store; starting fresh");
            let session =
                commit_fresh_session_tracked(paths, login, options, keyring, slot, saving).await?;
            Ok(ReauthOutcome {
                session,
                kept_device: false,
            })
        }
    }
}

#[cfg(test)]
mod tests;
