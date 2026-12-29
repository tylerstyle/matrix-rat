//! A finished login takes its place in the profile: the passphrase of its stores is kept, the
//! stores of the session before are set aside, new ones are opened, and the session file is
//! written. If any of it fails, all goes back to what it was.
//!
//! A login again of the same device keeps its stores: `login_again.rs`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::ruma::api::client::session::login;
use matrix_sdk::{AuthSession, Client};

use super::closing::{let_go, until_closed};
use super::on_disk;
use super::saved::{
    Saved, SavedAuth, client_auth, mark_format, read_saved, saved_key, write_saved,
};
use super::set_aside::{
    Carried, aside_for, aside_keyring_profile, keep_carried, keep_entry_of_set_asides,
    login_takes_entry, move_aside_store, set_asides_naming, sync_dir,
};
use super::stores::{generate_passphrase, offline_client_tracked};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{ActiveSession, ReauthTarget};
use crate::matrix::keyring::{
    KeyringBackend, KeyringKey, SecretStoreMode, prepare_passphrase_for_save,
    write_and_verify_keyring,
};
use crate::matrix::saving::Saving;
use crate::paths::Paths;

/// Said when a login finds the store of the session before still open.
pub(super) const STORE_STILL_OPEN: &str = "The local store of the session before is still in use; \
     nothing was changed. Try again in a moment.";

#[cfg(test)]
pub(super) async fn commit_fresh_session<K: KeyringBackend>(
    paths: &Paths,
    mem_client: Client,
    options: &WorkerOptions,
    keyring: &K,
) -> Result<ActiveSession> {
    let login = Login::of(&mem_client)?;
    drop(mem_client);
    let saving = Saving::default();
    commit_fresh_session_tracked(paths, login, options, keyring, None, &saving).await
}

/// Keeps a login that was made in memory: it takes the profile over ([`Place`]) with
/// stores that start empty. Not to be dropped once `saving` has begun.
pub(super) async fn commit_fresh_session_tracked<K: KeyringBackend>(
    paths: &Paths,
    login: Login,
    options: &WorkerOptions,
    keyring: &K,
    slot: Option<&crate::matrix::ActiveClientSlot>,
    saving: &Saving,
) -> Result<ActiveSession> {
    let place = Place::take(paths, &login.target, None, options, keyring, saving).await?;
    place.move_in(None).await?;
    place.open(login, options, slot).await
}

/// What of a finished login is kept.
pub(super) struct Login {
    pub(super) homeserver: String,
    pub(super) auth: SavedAuth,
    pub(super) session: AuthSession,
    pub(super) target: ReauthTarget,
}

impl Login {
    pub(super) fn of(client: &Client) -> Result<Self> {
        let (auth, session, target) = client_auth(client)?;
        Ok(Self {
            homeserver: client.homeserver().to_string(),
            auth,
            session,
            target,
        })
    }

    /// Of a login by password that the server of `client` has answered with `made`.
    pub(super) fn by_password(client: &Client, made: &login::v3::Response) -> Self {
        let homeserver = client.homeserver().to_string();
        let session = MatrixSession::from(made);
        let auth = SavedAuth::Password {
            session: session.clone(),
        };
        Self {
            target: auth.target(&homeserver),
            homeserver,
            auth,
            session: AuthSession::Matrix(session),
        }
    }
}

/// The place of a new login in the profile. Every way of logging in takes it in the same
/// three steps: [`Self::take`] keeps the passphrases, [`Self::move_in`] sets the store of
/// the session before aside, [`Self::open`] opens the new one's and writes the session
/// file. Up to the second, a login that is not kept after all gives the place back
/// ([`Self::give_back`]) and everything is as it was.
pub(super) struct Place<'a, K: KeyringBackend> {
    paths: &'a Paths,
    keyring: &'a K,
    /// Of the new login's stores.
    passphrase: zeroize::Zeroizing<String>,
    /// The same where the session file is to hold it; `None`: the keyring does.
    file_passphrase: Option<String>,
    new_key: KeyringKey,
    /// The keyring entry the old session keeps its passphrase in: none where its file
    /// holds it (an entry by that name is not the old session's to change).
    old_key: Option<KeyringKey>,
    /// Where the old store goes, if there is one.
    aside: Option<PathBuf>,
    /// The old store's passphrase, where the new login takes over the entry that held it,
    /// and the entry it was carried to.
    carried: Option<(zeroize::Zeroizing<String>, KeyringKey)>,
}

impl<'a, K: KeyringBackend> Place<'a, K> {
    /// Makes the place ready for a login of `target`: the passphrase of its stores is
    /// kept, and that of the store it sets aside. `passphrase`: of stores that were made
    /// for this login already ([`super::by_code`]); without, a new one. An error leaves
    /// everything as it was. `saving` begins with the first change; up to there this only
    /// looks.
    pub(super) async fn take(
        paths: &'a Paths,
        target: &ReauthTarget,
        passphrase: Option<zeroize::Zeroizing<String>>,
        options: &WorkerOptions,
        keyring: &'a K,
        saving: &Saving,
    ) -> Result<Self> {
        // The store of the session before is closed before anything changes
        // ([`super::closing::open_in`]): the end of that session closed it ([`super::close`]);
        // whatever still holds it open would delete the journal of the new store made in its
        // place.
        if !until_closed(&paths.store_dir()).await {
            bail!(STORE_STILL_OPEN);
        }

        // The new passphrase, the old session, and where its store goes (with every name
        // taken, nothing is changed), with the name of an entry of its own for a passphrase
        // carried to it.
        let (passphrase, old, aside, aside_profile) = {
            let files = paths.clone();
            on_disk(move |disk| -> Result<_> {
                let passphrase = match passphrase {
                    Some(passphrase) => passphrase,
                    None => zeroize::Zeroizing::new(generate_passphrase(disk)?),
                };
                let old = read_saved(disk, &files);
                let aside = aside_for(disk, &files)?;
                let aside_profile = aside
                    .as_deref()
                    .map(|aside| aside_keyring_profile(disk, &files.profile, aside))
                    .transpose()?;
                Ok((passphrase, old, aside, aside_profile))
            })
            .await?
        };
        let new_key = target.keyring_key(&paths.profile);
        let old_key = old
            .as_ref()
            .filter(|saved| saved.passphrase.is_none())
            .map(|saved| saved_key(saved, &paths.profile));
        // A login that keeps its passphrase in a file writes over no entry. Where a copy
        // that keeps an entry's passphrase cannot go into the keyring, a login that may keep
        // its passphrase in a file (`auto`) does so, and writes over nothing.
        let mut mode = options.secret_store;
        let mut takes_entry = login_takes_entry(mode, keyring);
        if takes_entry
            && let Err(err) =
                keep_entry_of_set_asides(paths, &new_key, false, keyring, saving).await
        {
            if mode != SecretStoreMode::Auto {
                return Err(err);
            }
            (mode, takes_entry) = (SecretStoreMode::File, false);
        }
        // The keyring entry of a store that is set aside stays: it opens that store. Only
        // when the new login's entry takes its place (the same account and device) is its
        // passphrase read first, to be kept for the set-aside store. When it cannot be read
        // the login stops here: writing over the entry would lose it.
        let carried = match &old {
            Some(saved)
                if takes_entry
                    && saved.passphrase.is_none()
                    && old_key.as_ref() == Some(&new_key)
                    // A place to go: there is a store (`aside_for`).
                    && aside.is_some() =>
            {
                keyring
                    .read(&new_key)
                    .await
                    .map_err(|err| {
                        anyhow!(
                            "could not read the passphrase of the old stores from the keyring: \
                             {err}. Nothing was changed; try again once the keyring is open."
                        )
                    })?
                    .map(zeroize::Zeroizing::new)
            }
            Some(_) | None => None,
        };
        // That passphrase is kept before the new one takes its entry, so that no step
        // leaves it in memory only: in a keyring entry of the set-aside store's own, never
        // in a file. Where that copy cannot be made, an `auto` login keeps its passphrase in
        // a file and writes over nothing; a `keyring` one stops, with nothing changed.
        let mut carried = carried.zip(
            aside_profile.map(|name| KeyringKey::new(name, &new_key.user_id, &new_key.device_id)),
        );
        saving.begins();
        if let Some((old_passphrase, key)) = &carried
            && let Err(err) = write_and_verify_keyring(keyring, key, old_passphrase).await
        {
            let _ = keyring.delete(key).await;
            if mode != SecretStoreMode::Auto {
                bail!("could not store passphrase in keyring: {err}");
            }
            (mode, carried) = (SecretStoreMode::File, None);
        }
        let mut place = Self {
            paths,
            keyring,
            passphrase,
            file_passphrase: None,
            new_key,
            old_key,
            aside,
            carried,
        };
        // Prepare the passphrase before touching any existing store so keyring failures never
        // lose or rotate `<data>/store`.
        match prepare_passphrase_for_save(mode, keyring, &place.new_key, &place.passphrase).await {
            Ok(file_passphrase) => place.file_passphrase = file_passphrase,
            Err(err) => {
                place.undo_carried().await;
                return Err(anyhow!("could not store passphrase in keyring: {err}"));
            }
        }
        Ok(place)
    }

    fn in_keyring(&self) -> bool {
        self.file_passphrase.is_none()
    }

    /// The entries go back as they were when the login is not kept: the old store's
    /// own entry gets its passphrase back, and then the copy goes. Where it cannot be
    /// written back, the copy is all there is: the old store's session file names it.
    async fn undo_carried(&self) {
        let Some((old_passphrase, key)) = &self.carried else {
            return;
        };
        if write_and_verify_keyring(self.keyring, &self.new_key, old_passphrase)
            .await
            .is_ok()
        {
            let _ = self.keyring.delete(key).await;
        } else {
            let file = self.paths.session_file();
            let place = Carried::Keyring(key.profile.clone());
            if on_disk(move |disk| keep_carried(disk, &file, &place))
                .await
                .is_err()
            {
                tracing::warn!("could not name the copy of the old stores' passphrase");
            }
        }
    }

    /// The login is not kept, and the old store is where it was: its entry gets its own
    /// passphrase back, or the new login's goes.
    pub(super) async fn give_back(&self) {
        if self.carried.is_some() {
            self.undo_carried().await;
        } else {
            self.forget_new_entry().await;
        }
    }

    async fn forget_new_entry(&self) {
        if self.in_keyring() {
            let _ = self.keyring.delete(&self.new_key).await;
        }
    }

    /// Sets the old store aside, with its session file. `prepared`: the folder of stores
    /// that were made for this login ([`super::by_code`]), all closed, which takes the store's
    /// name then. After an error the place is given back; the old store is where it was,
    /// unless it was `prepared` that could not be moved: then it stays set aside, whole.
    pub(super) async fn move_in(&self, prepared: Option<&Path>) -> Result<()> {
        // Renames, the disk's flushes, the search index's files.
        let moved = {
            let (files, aside) = (self.paths.clone(), self.aside.clone());
            let carried_place = self
                .carried
                .as_ref()
                .map(|(_, key)| Carried::Keyring(key.profile.clone()));
            on_disk(move |disk| {
                move_aside_store(disk, &files, aside.as_deref(), carried_place.as_ref())
            })
            .await
        };
        let set_aside = match moved {
            Ok(set_aside) => set_aside,
            Err(err) => {
                self.give_back().await;
                return Err(err);
            }
        };
        // An entry whose store was not set aside (there was none) opens nothing, unless a
        // store set aside names it.
        if !set_aside
            && let Some(old_key) = &self.old_key
            && *old_key != self.new_key
        {
            let (files, named) = (self.paths.clone(), old_key.clone());
            if on_disk(move |disk| set_asides_naming(disk, &files, &named).is_empty()).await {
                let _ = self.keyring.delete(old_key).await;
            }
        }
        let Some(prepared) = prepared else {
            return Ok(());
        };
        let (from, files) = (prepared.to_owned(), self.paths.clone());
        let renamed = on_disk(move |disk| {
            std::fs::rename(from, files.store_dir())?;
            sync_dir(disk, &files.data_dir);
            std::io::Result::Ok(())
        })
        .await
        .context("could not put the new stores in their place");
        if renamed.is_err() {
            self.forget_new_entry().await;
        }
        renamed
    }

    /// Opens the stores in their place and writes the session file: the login is kept.
    /// After an error its stores are closed, and its keyring entry is gone.
    pub(super) async fn open(
        mut self,
        login: Login,
        options: &WorkerOptions,
        slot: Option<&crate::matrix::ActiveClientSlot>,
    ) -> Result<ActiveSession> {
        let result = self.start(login, options, slot).await;
        if result.is_err() {
            self.forget_new_entry().await;
        }
        result
    }

    async fn start(
        &mut self,
        login: Login,
        options: &WorkerOptions,
        slot: Option<&crate::matrix::ActiveClientSlot>,
    ) -> Result<ActiveSession> {
        let (client, crypto) = offline_client_tracked(
            self.paths,
            &login.homeserver,
            &self.passphrase,
            options.back_pagination,
            slot,
        )
        .await?;
        let started: Result<()> = async {
            client.restore_session(login.session).await?;
            let saved = Saved {
                homeserver: login.homeserver,
                passphrase: self.file_passphrase.clone(),
                soft_logout: false,
                auth: login.auth,
                keyring_profile: None,
                queue_taken: None,
                gives_drafts: false,
                set_aside_at: None,
            };
            let files = self.paths.clone();
            on_disk(move |disk| -> Result<()> {
                write_saved(disk, &files.session_file(), &saved)?;
                mark_format(disk, &files);
                Ok(())
            })
            .await
        }
        .await;
        if let Err(err) = started {
            let_go(client, self.paths).await;
            return Err(err);
        }
        Ok(ActiveSession {
            client,
            passphrase: std::mem::take(&mut *self.passphrase),
            in_keyring: self.in_keyring(),
            keyring_profile: None,
            crypto,
            target: login.target,
        })
    }
}

#[cfg(test)]
mod tests;
