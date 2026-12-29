use super::super::new_login::{Login, commit_fresh_session};
use super::super::saved::read_saved;
use super::super::set_aside::aside_dir;
use super::{commit_preserved_reauth, finish_reauth};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::RestoreOutcome;
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::saving::Saving;
use crate::matrix::session::ending::clear_with;
use crate::matrix::session::tests::{
    DISK, TestKeyring, closed_while_held, end, logged_in, logged_in_target, still_held, temp_paths,
};
use crate::matrix::session::{mark_soft_logout, restore_with};

/// A login again of a store moved back by hand keeps the entry the restore (or the
/// soft logout) found it naming, even where its session file can no longer tell:
/// the profile's own entry, which opens the newer store moved elsewhere, is not
/// written over.
#[tokio::test]
async fn a_login_again_keeps_the_entry_its_session_was_found_naming() {
    let paths = temp_paths("reauth-carried-entry");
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
    let own_entry = logged_in_target("DEV1").keyring_key(&paths.profile);
    let newer_passphrase = keyring.entries.lock().unwrap().get(&own_entry).cloned();
    // The newer store goes elsewhere; the set-aside one takes its place.
    let elsewhere = paths.data_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::rename(paths.store_dir(), elsewhere.join("store")).unwrap();
    std::fs::rename(paths.session_file(), elsewhere.join("session.json")).unwrap();
    let aside = aside_dir(&paths, 1);
    std::fs::rename(aside.join("store"), paths.store_dir()).unwrap();
    std::fs::rename(aside.join("session.json"), paths.session_file()).unwrap();
    let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await else {
        panic!("the store moved back does not open");
    };
    mark_soft_logout(&paths, &active).await.unwrap();
    end(&paths, active).await;
    let RestoreOutcome::NeedReauth {
        target,
        passphrase,
        in_keyring,
        keyring_profile,
        ..
    } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("the soft logout asks for no login again");
    };
    assert!(keyring_profile.is_some());
    // The session file cannot be read by the time the login again is done.
    std::fs::write(paths.session_file(), b"{ cut short").unwrap();
    let again = finish_reauth(
        &paths,
        logged_in("DEV1").await,
        &target,
        &passphrase,
        in_keyring,
        keyring_profile.as_deref(),
        &options,
        &keyring,
    )
    .await
    .unwrap();
    assert!(again.kept_device);
    assert_eq!(
        again
            .session
            .client
            .encryption()
            .ed25519_key()
            .await
            .unwrap(),
        identity
    );
    assert_eq!(again.session.keyring_profile, keyring_profile);
    end(&paths, again.session).await;
    assert_eq!(
        keyring.entries.lock().unwrap().get(&own_entry).cloned(),
        newer_passphrase,
        "the newer store's entry is not written over"
    );
    assert_eq!(
        read_saved(&DISK, &paths).unwrap().keyring_profile,
        keyring_profile
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// The same for a login again that keeps its store: its session file cannot be
/// written (the folder takes no new file), and the login again stops with the
/// store closed.
#[tokio::test]
async fn a_login_again_that_cannot_save_its_session_leaves_its_stores_closed() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: as root every folder takes new files");
        return;
    }
    let paths = temp_paths("unsaved-login-again");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    let passphrase = first.passphrase.clone();
    end(&paths, first).await;
    // Everything but the session file can be written.
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    let mode = |mode: u32| {
        std::fs::set_permissions(&paths.data_dir, std::fs::Permissions::from_mode(mode))
    };
    mode(0o500).unwrap();
    let (slot, held) = crate::matrix::ActiveClientSlot::holding();
    let again = commit_preserved_reauth(
        &paths,
        Login::of(&logged_in("DEV1").await).unwrap(),
        &passphrase,
        false,
        None,
        &options,
        &keyring,
        Some(&slot),
        &Saving::default(),
    )
    .await;
    mode(0o700).unwrap();
    let err = again.err().expect("the login again stops");
    assert!(format!("{err:#}").starts_with("could not write"), "{err:#}");
    let held = still_held(&held);
    assert!(closed_while_held(&paths, &held).await);
    clear_with(&paths, Some(&logged_in_target("DEV1")), &keyring).await;
    assert!(!paths.store_dir().exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
