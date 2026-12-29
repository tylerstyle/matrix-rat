use std::sync::Mutex;

use super::super::login_again::commit_preserved_reauth;
use super::super::new_login::{Login, STORE_STILL_OPEN, commit_fresh_session};
use super::super::saved::{Saved, SavedAuth, read_saved, read_saved_key, saved_key, write_saved};
use super::{aside_dir, aside_for, set_aside_paths};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::RestoreOutcome;
use crate::matrix::keyring::{KeyringKey, SecretStoreMode};
use crate::matrix::saving::Saving;
use crate::matrix::session::ending::clear_with;
use crate::matrix::session::tests::{
    DISK, OFFLINE, TestKeyring, end, identity_in, logged_in, logged_in_target, no_proc,
    set_aside_now, store_open, temp_paths,
};
use crate::matrix::session::{restore_with, save_tokens};

/// There is no date for a store without a session file, and nothing is wrong with that.
#[test]
fn a_store_without_a_session_file_is_set_aside_without_a_warning() {
    let paths = temp_paths("aside-no-session");
    let session = paths.session_file();
    for (n, with_session) in [(1, false), (2, true)] {
        std::fs::create_dir_all(paths.store_dir()).unwrap();
        if with_session {
            // (One that cannot be read has no place for a date either: that is said.)
            std::fs::write(&session, "damaged").unwrap();
        }
        let log = crate::logging::logged("warn", || assert!(set_aside_now(&paths)));
        assert_eq!(log.contains("could not date"), with_session, "{log}");
        let kept = aside_dir(&paths, n).join("session.json");
        assert_eq!(kept.exists(), with_session);
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn a_store_set_aside_opens_with_the_passphrase_kept_with_it() {
    let paths = temp_paths("aside-opens");
    let keyring = TestKeyring::default();
    let first = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;

    assert!(set_aside_now(&paths));
    assert!(!paths.store_dir().exists() && !paths.session_file().exists());
    let asides = set_aside_paths(&DISK, &paths);
    assert_eq!(asides.len(), 1);
    let aside_file = asides[0].session_file();
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&aside_file).unwrap().permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
    // Opened with the passphrase kept next to it: the same device's keys.
    assert_eq!(identity_in(&asides[0], &keyring, "DEV1").await, identity);

    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn fresh_logins_in_a_row_leave_every_earlier_store_openable() {
    for mode in [SecretStoreMode::File, SecretStoreMode::Keyring] {
        let paths = temp_paths(&format!("aside-row-{mode:?}"));
        let keyring = TestKeyring {
            auto_allowed: true,
            ..TestKeyring::default()
        };
        let options = WorkerOptions::agent(mode);
        let mut identities = Vec::new();
        for device in ["DEV1", "DEV2", "DEV3"] {
            let active = commit_fresh_session(&paths, logged_in(device).await, &options, &keyring)
                .await
                .unwrap();
            assert_eq!(active.in_keyring, mode == SecretStoreMode::Keyring);
            identities.push(active.client.encryption().ed25519_key().await.unwrap());
            end(&paths, active).await;
        }
        // The first two are set aside, numbered, each with what opens it; their
        // keyring entries stayed.
        let asides = set_aside_paths(&DISK, &paths);
        assert_eq!(asides.len(), 2, "{mode:?}");
        assert!(asides[0].data_dir.ends_with("store.previous.1"));
        assert!(asides[1].data_dir.ends_with("store.previous.2"));
        assert_eq!(
            identity_in(&asides[0], &keyring, "DEV1").await,
            identities[0]
        );
        assert_eq!(
            identity_in(&asides[1], &keyring, "DEV2").await,
            identities[1]
        );
        assert_eq!(identity_in(&paths, &keyring, "DEV3").await, identities[2]);
        if mode == SecretStoreMode::Keyring {
            assert_eq!(keyring.entries.lock().unwrap().len(), 3);
        }
        // A logout deletes them all, with their keyring entries.
        clear_with(&paths, None, &keyring).await;
        assert!(set_aside_paths(&DISK, &paths).is_empty());
        assert!(keyring.entries.lock().unwrap().is_empty(), "{mode:?}");
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

#[tokio::test]
async fn a_new_login_of_the_same_device_keeps_the_old_passphrase_with_the_old_store() {
    // The keyring entry of the old store is the new login's too: its passphrase goes
    // into an entry of the set-aside store's own before the entry is taken over. A
    // login that keeps its passphrase in a file takes over no entry: the old one
    // stays as it is, and nothing moves out of the keyring.
    for keyring_for_the_new in [true, false] {
        let paths = temp_paths(&format!("aside-same-key-{keyring_for_the_new}"));
        let keyring = TestKeyring {
            auto_allowed: true,
            ..TestKeyring::default()
        };
        let first = commit_fresh_session(
            &paths,
            logged_in("DEV1").await,
            &WorkerOptions::agent(SecretStoreMode::Keyring),
            &keyring,
        )
        .await
        .unwrap();
        let identity = first.client.encryption().ed25519_key().await.unwrap();
        end(&paths, first).await;
        let mode = if keyring_for_the_new {
            SecretStoreMode::Keyring
        } else {
            SecretStoreMode::File
        };
        let second = commit_fresh_session(
            &paths,
            logged_in("DEV1").await,
            &WorkerOptions::agent(mode),
            &keyring,
        )
        .await
        .unwrap();
        end(&paths, second).await;
        let asides = set_aside_paths(&DISK, &paths);
        assert_eq!(asides.len(), 1);
        let kept = read_saved(&DISK, &asides[0]).unwrap();
        assert!(kept.passphrase.is_none());
        let own_entry = KeyringKey::new(paths.profile.clone(), "@alice:localhost", "DEV1");
        if keyring_for_the_new {
            let aside_entry = saved_key(&kept, &paths.profile);
            assert!(
                aside_entry
                    .profile
                    .starts_with(&format!("{}/store.previous.1-", paths.profile)),
                "{}",
                aside_entry.profile
            );
            assert_eq!(
                (aside_entry.user_id.as_str(), aside_entry.device_id.as_str()),
                ("@alice:localhost", "DEV1")
            );
            assert_eq!(keyring.entries.lock().unwrap().len(), 2);
        } else {
            assert!(kept.keyring_profile.is_none());
            assert_eq!(
                keyring.entries.lock().unwrap().keys().collect::<Vec<_>>(),
                [&own_entry]
            );
        }
        assert_eq!(identity_in(&asides[0], &keyring, "DEV1").await, identity);
        // A logout takes the copy with the store: the same account's.
        clear_with(&paths, None, &keyring).await;
        assert!(set_aside_paths(&DISK, &paths).is_empty());
        assert!(keyring.entries.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

/// A passphrase that moves from the session file into the keyring (the user went
/// from `file` back to `keyring`) does not write over the entry a store set aside
/// still opens with: that store gets an entry of its own first, at a start and at a
/// login again of the same device.
#[tokio::test]
async fn a_passphrase_moving_into_the_keyring_keeps_the_entry_of_a_store_set_aside() {
    for at_login_again in [false, true] {
        let paths = temp_paths(&format!("aside-into-keyring-{at_login_again}"));
        let keyring = TestKeyring::default();
        let in_keyring = WorkerOptions::agent(SecretStoreMode::Keyring);
        let in_file = WorkerOptions::agent(SecretStoreMode::File);
        let first = commit_fresh_session(&paths, logged_in("DEV1").await, &in_keyring, &keyring)
            .await
            .unwrap();
        let earlier = first.client.encryption().ed25519_key().await.unwrap();
        end(&paths, first).await;
        // A login with passphrases in files takes over no entry: the store set
        // aside still names the profile's own.
        let second = commit_fresh_session(&paths, logged_in("DEV1").await, &in_file, &keyring)
            .await
            .unwrap();
        let newer = second.client.encryption().ed25519_key().await.unwrap();
        let passphrase = second.passphrase.clone();
        end(&paths, second).await;
        assert!(
            read_saved(&DISK, &set_aside_paths(&DISK, &paths)[0])
                .unwrap()
                .keyring_profile
                .is_none()
        );
        if at_login_again {
            let active = commit_preserved_reauth(
                &paths,
                Login::of(&logged_in("DEV1").await).unwrap(),
                &passphrase,
                false,
                None,
                &in_keyring,
                &keyring,
                None,
                &Saving::default(),
            )
            .await
            .unwrap();
            assert!(active.in_keyring);
            end(&paths, active).await;
        } else {
            let RestoreOutcome::Restored(active) =
                restore_with(&paths, &in_keyring, &keyring).await
            else {
                panic!("the session does not restore");
            };
            assert!(active.in_keyring);
            assert_eq!(
                active.client.encryption().ed25519_key().await.unwrap(),
                newer
            );
            end(&paths, active).await;
        }
        assert_eq!(
            identity_in(&set_aside_paths(&DISK, &paths)[0], &keyring, "DEV1").await,
            earlier
        );
        let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

/// A login that cannot put the old passphrase back into the entry it took (the
/// keyring broke off half way) keeps the copy, and the old store names it: the store
/// still opens.
#[tokio::test]
async fn a_login_not_kept_keeps_the_only_copy_of_the_old_passphrase() {
    let paths = temp_paths("aside-undo-broke");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    *keyring.garble_profile.lock().unwrap() = Some(paths.profile.clone());
    assert!(
        commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
            .await
            .is_err()
    );
    *keyring.garble_profile.lock().unwrap() = None;
    assert!(
        set_aside_paths(&DISK, &paths).is_empty(),
        "the store stayed in place"
    );
    assert_eq!(identity_in(&paths, &keyring, "DEV1").await, identity);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// With `auto`, a login over the same device whose copy of the old passphrase cannot
/// go into the keyring keeps its own passphrase in its file and writes over nothing:
/// the old passphrase stays in its entry, never in a file, and the store set aside
/// opens with it.
#[tokio::test]
async fn an_auto_login_that_cannot_copy_the_old_key_writes_it_into_no_file() {
    let paths = temp_paths("aside-auto-no-copy");
    let keyring = TestKeyring {
        auto_allowed: true,
        ..TestKeyring::default()
    };
    let options = WorkerOptions::agent(SecretStoreMode::Auto);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    assert!(first.in_keyring);
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let entry = logged_in_target("DEV1").keyring_key(&paths.profile);
    let old = keyring
        .entries
        .lock()
        .unwrap()
        .get(&entry)
        .cloned()
        .unwrap();
    keyring
        .garble_set_asides
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let second = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    assert!(!second.in_keyring);
    end(&paths, second).await;
    keyring
        .garble_set_asides
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let aside = &set_aside_paths(&DISK, &paths)[0];
    let kept = read_saved(&DISK, aside).unwrap();
    assert!(
        kept.passphrase.is_none(),
        "the old passphrase went into a file"
    );
    assert!(kept.keyring_profile.is_none());
    assert_eq!(
        keyring.entries.lock().unwrap().get(&entry).cloned(),
        Some(old)
    );
    assert_eq!(identity_in(aside, &keyring, "DEV1").await, identity);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A new login over a session without a store whose passphrase was in its file
/// deletes no keyring entry: the entry by that session's name is not one it used.
#[tokio::test]
async fn a_login_deletes_no_entry_the_session_it_replaces_did_not_use() {
    let paths = temp_paths("fresh-file-entry");
    let keyring = TestKeyring::default();
    let old_target = logged_in_target("DEV0");
    let old_entry = old_target.keyring_key(&paths.profile);
    keyring
        .entries
        .lock()
        .unwrap()
        .insert(old_entry.clone(), "not the old session's".into());
    let old = Saved {
        homeserver: OFFLINE.into(),
        passphrase: Some("in-the-file".into()),
        soft_logout: false,
        auth: SavedAuth::Reauth { target: old_target },
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    write_saved(&DISK, &paths.session_file(), &old).unwrap();
    assert!(!paths.store_dir().exists());
    let active = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::Keyring),
        &keyring,
    )
    .await
    .unwrap();
    assert_eq!(
        keyring
            .entries
            .lock()
            .unwrap()
            .get(&old_entry)
            .map(String::as_str),
        Some("not the old session's")
    );
    end(&paths, active).await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The way back to an earlier store, done by hand, swaps it with the newer one: the
/// newer one's session file, now in `store.previous.1`, names the profile's own
/// keyring entry. A later login of the same device, which takes that entry, first
/// gives it an entry of its own, which is not the one the earlier store has.
#[tokio::test]
async fn a_login_after_a_store_was_swapped_back_by_hand_keeps_both_openable() {
    let paths = temp_paths("aside-swapped");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let mut identities = Vec::new();
    for _ in 0..2 {
        let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
            .await
            .unwrap();
        identities.push(active.client.encryption().ed25519_key().await.unwrap());
        end(&paths, active).await;
    }
    // The earlier store and the newer one change places.
    let aside = aside_dir(&paths, 1);
    let swap = paths.data_dir.join("swap");
    for name in ["store", "session.json"] {
        std::fs::rename(paths.data_dir.join(name), &swap).unwrap();
        std::fs::rename(aside.join(name), paths.data_dir.join(name)).unwrap();
        std::fs::rename(&swap, aside.join(name)).unwrap();
    }
    let earlier_entry = read_saved_key(&DISK, &paths).unwrap();
    assert_ne!(earlier_entry.profile, paths.profile);
    let third = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, third).await;
    // The newer store (in .1) has an entry of its own now; the earlier one (now in
    // .2) keeps its entry.
    let newer = read_saved(&DISK, &set_aside_paths(&DISK, &paths)[0]).unwrap();
    assert!(newer.keyring_profile.is_some());
    assert_ne!(saved_key(&newer, &paths.profile), earlier_entry);
    assert_eq!(
        read_saved_key(&DISK, &set_aside_paths(&DISK, &paths)[1]).unwrap(),
        earlier_entry
    );
    assert_eq!(
        identity_in(&set_aside_paths(&DISK, &paths)[1], &keyring, "DEV1").await,
        identities[0]
    );
    assert_eq!(
        identity_in(&set_aside_paths(&DISK, &paths)[0], &keyring, "DEV1").await,
        identities[1]
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store set aside by a login of the same device, moved back by hand as docs/SETTINGS.md
/// says, opens with the passphrase in its own keyring entry, also after its tokens
/// are saved again.
#[tokio::test]
async fn a_store_moved_back_by_hand_opens_with_its_own_keyring_entry() {
    let paths = temp_paths("aside-moved-back");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let second = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, second).await;
    // The newer store goes elsewhere; the set-aside one takes its place.
    let elsewhere = paths.data_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::rename(paths.store_dir(), elsewhere.join("store")).unwrap();
    std::fs::rename(paths.session_file(), elsewhere.join("session.json")).unwrap();
    let aside = aside_dir(&paths, 1);
    std::fs::rename(aside.join("store"), paths.store_dir()).unwrap();
    std::fs::rename(aside.join("session.json"), paths.session_file()).unwrap();
    for _ in 0..2 {
        let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await
        else {
            panic!("the store moved back does not open");
        };
        assert_eq!(
            active.client.encryption().ed25519_key().await.unwrap(),
            identity
        );
        save_tokens(
            &paths,
            &active.client,
            &active.passphrase,
            active.in_keyring,
            active.keyring_profile.as_deref(),
            (),
        )
        .await
        .unwrap();
        assert!(read_saved(&DISK, &paths).unwrap().keyring_profile.is_some());
        end(&paths, active).await;
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The passphrase a new login would write over cannot be read: the login stops, and
/// the old store, its session file and its entry are as they were.
#[tokio::test]
async fn a_login_that_cannot_read_the_passphrase_it_would_replace_changes_nothing() {
    let paths = temp_paths("aside-unread");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let identity = first.client.encryption().ed25519_key().await.unwrap();
    end(&paths, first).await;
    let entries = keyring.entries.lock().unwrap().clone();
    let failing = TestKeyring {
        fail_reads: true,
        entries: Mutex::new(entries.clone()),
        ..TestKeyring::default()
    };
    let err = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &failing)
        .await
        .err()
        .expect("the login stops");
    assert!(format!("{err:#}").contains("Nothing was changed"));
    assert_eq!(*failing.entries.lock().unwrap(), entries);
    assert!(set_aside_paths(&DISK, &paths).is_empty());
    assert_eq!(identity_in(&paths, &keyring, "DEV1").await, identity);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A login sets no store aside that this process still has open: what holds it open
/// would delete the journal of the new store made in its place when it closes
/// (`open_in`). Nothing changes; once the store is closed the login goes on.
#[tokio::test]
async fn a_login_sets_no_store_aside_that_is_still_open() {
    let paths = temp_paths("aside-still-open");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let held = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    if store_open(&paths).await.is_none() {
        return no_proc();
    }
    let session = std::fs::read(paths.session_file()).unwrap();
    let err = commit_fresh_session(&paths, logged_in("DEV2").await, &options, &keyring)
        .await
        .err()
        .expect("the login stops");
    assert_eq!(format!("{err:#}"), STORE_STILL_OPEN);
    assert!(set_aside_paths(&DISK, &paths).is_empty());
    assert_eq!(std::fs::read(paths.session_file()).unwrap(), session);
    end(&paths, held).await;
    let next = commit_fresh_session(&paths, logged_in("DEV2").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, next).await;
    assert_eq!(set_aside_paths(&DISK, &paths).len(), 1);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn nothing_is_deleted_to_make_room_once_every_set_aside_name_is_taken() {
    let paths = temp_paths("aside-full");
    for n in 1..=crate::storage::ASIDE_MOST {
        std::fs::create_dir_all(aside_dir(&paths, n)).unwrap();
    }
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"keep").unwrap();
    std::fs::write(paths.session_file(), b"{}").unwrap();
    let err = aside_for(&DISK, &paths).unwrap_err();
    assert!(format!("{err:#}").contains("Move some of them elsewhere"));
    assert_eq!(
        std::fs::read(paths.store_dir().join("db")).unwrap(),
        b"keep"
    );
    assert!(paths.session_file().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
