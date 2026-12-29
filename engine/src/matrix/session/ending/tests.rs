use super::super::new_login::commit_fresh_session;
use super::super::saved::{SavedAuth, read_saved};
use super::super::set_aside::{aside_dir, set_aside_paths};
use super::{clear_with, forget_with};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::RestoreOutcome;
use crate::matrix::keyring::{KeyringKey, SecretStoreMode};
use crate::matrix::session::tests::{
    DISK, TestKeyring, end, held_a_moment, identity_in, logged_in, logged_in_as, logged_in_target,
    set_aside_now, temp_paths,
};
use crate::matrix::session::{own_earlier_stores, restore_with};

#[tokio::test]
async fn clear_and_move_aside_remove_search_dir() {
    let paths = temp_paths("clear-search-dir");
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::write(paths.store_dir().join("db"), b"store").unwrap();
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    std::fs::write(paths.search_dir().join("idx"), b"index").unwrap();

    assert!(set_aside_now(&paths));
    assert!(!paths.store_dir().exists());
    assert!(
        paths
            .data_dir
            .join("store.previous.1/store")
            .join("db")
            .exists()
    );
    assert!(!paths.search_dir().exists());
    // An older build's set-aside folder, whose account is not known: a logout keeps
    // it, as it keeps the one above, which has no session file to name its account.
    std::fs::create_dir_all(paths.data_dir.join("store.previous")).unwrap();

    std::fs::create_dir_all(paths.store_dir()).unwrap();
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    // The list of saved messages and the kept notes are the app's: neither
    // forgetting nor clearing the session touches them. (The app removes them
    // on an explicit logout, told by `MatrixEvent::LoggedOut`.)
    let saved = paths.saved_file();
    let aside = saved.with_file_name("saved.json.damaged");
    let pending = saved.with_file_name("saved.json.new");
    let notes = paths.notes_file();
    for file in [&saved, &aside, &pending, &notes] {
        std::fs::write(file, b"{}").unwrap();
    }
    // What a login by QR code left that was cut short has an account's keys in it.
    let cut_short = paths.login_store_dir();
    std::fs::create_dir_all(&cut_short).unwrap();
    std::fs::write(cut_short.join("db"), b"keys").unwrap();
    let keyring = TestKeyring::default();
    forget_with(&paths, None, &keyring).await;
    assert!(saved.exists() && aside.exists() && pending.exists() && notes.exists());
    clear_with(&paths, None, &keyring).await;
    assert!(saved.exists() && aside.exists() && pending.exists() && notes.exists());
    assert!(!cut_short.exists());
    assert!(!paths.store_dir().exists());
    assert!(paths.data_dir.join("store.previous").exists());
    assert!(paths.data_dir.join("store.previous.1/store/db").exists());
    assert!(!paths.search_dir().exists());

    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A logout of a session whose passphrase is in its file deletes no keyring entry
/// for it: the entry by the profile's name may be what a store set aside (one whose
/// session file cannot be read just now) opens with.
#[tokio::test]
async fn a_logout_deletes_no_entry_its_session_does_not_use() {
    let paths = temp_paths("aside-logout-file");
    let keyring = TestKeyring::default();
    let first = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::Keyring),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, first).await;
    let second = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, second).await;
    let aside = set_aside_paths(&DISK, &paths).remove(0);
    let kept = std::fs::read(aside.session_file()).unwrap();
    std::fs::write(aside.session_file(), b"{ cut short").unwrap();
    clear_with(&paths, Some(&logged_in_target("DEV1")), &keyring).await;
    assert_eq!(keyring.entries.lock().unwrap().len(), 1, "its entry stays");
    std::fs::write(aside.session_file(), kept).unwrap();
    assert!(!identity_in(&aside, &keyring, "DEV1").await.is_empty());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A logout deletes the stores set aside of its own account only: those of another
/// account, and one whose account is not known, stay with their keyring entries.
#[tokio::test]
async fn a_logout_keeps_the_stores_set_aside_of_other_accounts() {
    let paths = temp_paths("aside-accounts");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::Keyring);
    let mut identities = Vec::new();
    for (user, device) in [
        ("@alice:localhost", "DEV1"),
        ("@bob:localhost", "DEV2"),
        ("@bob:localhost", "DEV4"),
    ] {
        let active =
            commit_fresh_session(&paths, logged_in_as(user, device).await, &options, &keyring)
                .await
                .unwrap();
        identities.push(active.client.encryption().ed25519_key().await.unwrap());
        end(&paths, active).await;
    }
    // Set aside: alice's DEV1 (1) and bob's DEV2 (2); and one without a session file.
    std::fs::create_dir_all(aside_dir(&paths, 3).join("store")).unwrap();
    assert_eq!(own_earlier_stores(&paths, "@alice:localhost").await, 1);
    assert_eq!(own_earlier_stores(&paths, "@bob:localhost").await, 1);
    assert_eq!(keyring.entries.lock().unwrap().len(), 3);

    clear_with(&paths, None, &keyring).await;
    assert!(!paths.store_dir().exists() && !paths.session_file().exists());
    assert!(!aside_dir(&paths, 2).exists());
    assert!(aside_dir(&paths, 3).join("store").exists());
    let left: Vec<KeyringKey> = keyring.entries.lock().unwrap().keys().cloned().collect();
    assert_eq!(
        left,
        [KeyringKey::new(&paths.profile, "@alice:localhost", "DEV1")]
    );
    // Alice's store still opens, with its keys.
    let asides = set_aside_paths(&DISK, &paths);
    assert!(asides[0].data_dir.ends_with("store.previous.1"));
    assert_eq!(
        identity_in(&asides[0], &keyring, "DEV1").await,
        identities[0]
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn an_ended_session_keeps_its_passphrase_and_keyring_entry_and_asks_for_a_login() {
    let paths = temp_paths("ended");
    let keyring = TestKeyring::default();
    let active = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    let target = active.target.clone();
    let passphrase = active.passphrase.clone();
    end(&paths, active).await;
    keyring
        .entries
        .lock()
        .unwrap()
        .insert(target.keyring_key(&paths.profile), "in-keyring".into());

    forget_with(&paths, Some(&target), &keyring).await;
    let text = String::from_utf8(std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert!(!text.contains("tok_secret"), "the tokens go");
    let saved = read_saved(&DISK, &paths).unwrap();
    assert!(matches!(saved.auth, SavedAuth::Ended { .. }));
    assert_eq!(saved.passphrase.as_deref(), Some(passphrase.as_str()));
    assert!(keyring.entries.lock().unwrap().len() == 1);
    assert!(matches!(
        restore_with(
            &paths,
            &WorkerOptions::agent(SecretStoreMode::File),
            &keyring
        )
        .await,
        RestoreOutcome::NoSession
    ));
    // The next login sets the store aside with it: it still opens.
    let next = commit_fresh_session(
        &paths,
        logged_in("DEV2").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, next).await;
    let asides = set_aside_paths(&DISK, &paths);
    assert_eq!(asides.len(), 1);
    identity_in(&asides[0], &keyring, "DEV1").await;
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn a_logout_deletes_the_store_once_more_when_it_is_not_gone_at_first() {
    let paths = temp_paths("logout-store-again");
    let Some(closes) = held_a_moment(&paths.store_dir()) else {
        return;
    };
    let keyring = TestKeyring::default();
    tokio::join!(clear_with(&paths, None, &keyring), closes);
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn logout_removes_pending_drafts_and_half_written_temp_files() {
    let paths = temp_paths("logout-clears-pending-drafts");
    paths.create_dirs().unwrap();
    let drafts = paths.pending_drafts_file();
    let damaged = paths.data_dir.join("pending-drafts.json.damaged");
    let half = paths.data_dir.join("pending-drafts.json.4242-0.new");
    // Drafts that the file had no room for, and those of another account: plain text as well.
    let beside = [".left-out", ".kept", ".kept.1", ".other-account"]
        .map(|end| paths.data_dir.join(format!("pending-drafts.json{end}")));
    for file in &beside {
        std::fs::write(file, b"texts").unwrap();
    }
    std::fs::write(&drafts, b"{}").unwrap();
    std::fs::write(&damaged, b"bad").unwrap();
    std::fs::write(&half, b"partial").unwrap();

    let keyring = TestKeyring::default();
    clear_with(&paths, None, &keyring).await;

    assert!(!drafts.exists(), "logout must remove pending-drafts.json");
    assert!(!damaged.exists(), "logout must remove set-aside drafts");
    assert!(
        !beside.iter().any(|file| file.exists()),
        "logout must remove every file with drafts beside it"
    );
    assert!(
        !half.exists(),
        "logout must remove half-written temp drafts"
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
