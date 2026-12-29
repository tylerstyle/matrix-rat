use super::super::new_login::commit_fresh_session;
use super::super::saved::{Saved, SavedAuth, format_file, write_saved};
use super::super::stores::{CRYPTO_DB, store_has_keys};
use super::{restore_with, restore_with_slot};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{
    Blocked, Hold, ReauthDecision, ReauthKind, ReauthTarget, RestoreOutcome, format,
    verify_reauth_identity,
};
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::session::ending::{clear_with, forget_with};
use crate::matrix::session::tests::{
    DISK, TestKeyring, closed_while_held, end, logged_in, still_held, temp_paths,
};

#[tokio::test]
async fn restore_migrates_safely_and_preserves_store_when_keyring_locked() {
    let paths = temp_paths("restore-soft-locked");
    std::fs::create_dir_all(paths.store_dir()).unwrap();
    let store_marker = paths.store_dir().join(CRYPTO_DB);
    std::fs::write(&store_marker, b"keep-me").unwrap();
    std::fs::create_dir_all(paths.search_dir()).unwrap();
    let search_marker = paths.search_dir().join("marker");
    std::fs::write(&search_marker, b"keep-search").unwrap();

    let target = ReauthTarget {
        homeserver: "http://127.0.0.1:6167".into(),
        user_id: "@alice:localhost".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Password,
        client_id: None,
    };
    let saved = Saved {
        homeserver: target.homeserver.clone(),
        passphrase: Some("pass-123".into()),
        soft_logout: true,
        auth: SavedAuth::Reauth {
            target: target.clone(),
        },
        keyring_profile: None,
        queue_taken: None,
        gives_drafts: false,
        set_aside_at: None,
    };
    write_saved(&DISK, &paths.session_file(), &saved).unwrap();

    // 1. Restore with Auto migrates passphrase from session.json -> keyring, and returns NeedReauth.
    let mut keyring = TestKeyring {
        auto_allowed: true,
        ..TestKeyring::default()
    };
    match restore_with(
        &paths,
        &WorkerOptions::agent(SecretStoreMode::Auto),
        &keyring,
    )
    .await
    {
        RestoreOutcome::NeedReauth {
            target: got,
            passphrase,
            in_keyring,
            keyring_profile: None,
            reason: None,
        } => {
            assert_eq!(got, target);
            assert_eq!(passphrase, "pass-123");
            assert!(in_keyring);
        }
        _ => panic!("expected NeedReauth"),
    }
    // Passphrase is no longer on disk, now lives in keyring.
    let on_disk: Saved =
        serde_json::from_slice(&std::fs::read(paths.session_file()).unwrap()).unwrap();
    assert_eq!(on_disk.passphrase, None);

    // 2. Next start when keyring is locked MUST NOT wipe session.json or store!
    keyring.locked = true;
    match restore_with(
        &paths,
        &WorkerOptions::agent(SecretStoreMode::Auto),
        &keyring,
    )
    .await
    {
        RestoreOutcome::Blocked(Blocked { hold, reason: msg }) => {
            assert_eq!(hold, Hold::Keyring);
            assert!(msg.contains("locked"), "{msg}");
            assert!(msg.contains("kept intact"), "{msg}");
        }
        _ => panic!("expected Blocked when keyring locked"),
    }
    assert!(paths.session_file().exists());
    assert_eq!(std::fs::read(&store_marker).unwrap(), b"keep-me");
    assert_eq!(std::fs::read(&search_marker).unwrap(), b"keep-search");

    // 3. The server ending the session (forget) keeps what opens the store: the
    // session file (marked ended) and the keyring entry. The search index goes.
    keyring.locked = false;
    forget_with(&paths, Some(&target), &keyring).await;
    assert!(paths.session_file().exists());
    assert!(!paths.search_dir().exists());
    assert!(
        keyring
            .entries
            .lock()
            .unwrap()
            .contains_key(&target.keyring_key(&paths.profile))
    );
    // 4. An explicit logout (clear) deletes the session file and the keyring entry.
    clear_with(&paths, Some(&target), &keyring).await;
    assert!(!paths.session_file().exists());
    assert!(
        !keyring
            .entries
            .lock()
            .unwrap()
            .contains_key(&target.keyring_key(&paths.profile))
    );

    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A store folder without its crypto database (or with an empty one) is not opened:
/// the SDK would make a new one, with new identity keys for the saved device
/// (C8-3). The start is blocked, and nothing is made or deleted.
#[tokio::test]
async fn a_store_without_its_keys_is_not_opened() {
    let paths = temp_paths("no-crypto");
    let keyring = TestKeyring::default();
    let active = commit_fresh_session(
        &paths,
        logged_in("DEV1").await,
        &WorkerOptions::agent(SecretStoreMode::File),
        &keyring,
    )
    .await
    .unwrap();
    end(&paths, active).await;
    let crypto = paths.store_dir().join(CRYPTO_DB);
    // The SDK's own name: a store it made has it, with something in it.
    assert!(std::fs::metadata(&crypto).unwrap().len() > 0);
    for empty in [false, true] {
        let _ = std::fs::remove_file(&crypto);
        if empty {
            std::fs::write(&crypto, b"").unwrap();
        }
        let outcome = restore_with(
            &paths,
            &WorkerOptions::agent(SecretStoreMode::File),
            &keyring,
        )
        .await;
        let RestoreOutcome::Blocked(Blocked { hold, reason }) = outcome else {
            panic!("opened a store without its keys (empty: {empty})");
        };
        assert_eq!(hold, Hold::Unusable);
        assert!(reason.contains("no encryption keys"), "{reason}");
        // Nothing made in its place, nothing taken away.
        assert_eq!(std::fs::metadata(&crypto).is_ok(), empty);
        assert!(paths.session_file().exists());
        assert!(paths.store_dir().exists());
    }
    // A login again of the same device does not keep it either: it is set aside.
    assert_eq!(
        verify_reauth_identity(
            "@alice:hs",
            "DEV1",
            Some("@alice:hs"),
            Some("DEV1"),
            store_has_keys(&DISK, &paths).unwrap()
        ),
        ReauthDecision::ReplaceStore {
            reason: "local store no longer exists"
        }
    );
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[tokio::test]
async fn a_profile_a_newer_matrix_rat_marked_is_neither_opened_nor_changed() {
    let paths = temp_paths("newer-format");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    // A login marks the profile as this build's.
    let ours = std::fs::read_to_string(format_file(&paths)).unwrap();
    assert_eq!(
        format::read(Some(&ours)),
        format::Found::Usable { due: false }
    );
    // A profile of an older build (no mark) gets one at its first good start.
    std::fs::remove_file(format_file(&paths)).unwrap();
    let RestoreOutcome::Restored(active) = restore_with(&paths, &options, &keyring).await else {
        panic!("the profile of an older build does not open");
    };
    end(&paths, active).await;
    assert_eq!(std::fs::read_to_string(format_file(&paths)).unwrap(), ours);

    let newer = r#"{"format":99,"since":"9.1.0"}"#;
    std::fs::write(format_file(&paths), newer).unwrap();
    let session = std::fs::read(paths.session_file()).unwrap();
    let outcome = restore_with(&paths, &options, &keyring).await;
    // Newer is said only by the mark's check, before anything is read or opened.
    let RestoreOutcome::Blocked(Blocked { hold, reason }) = outcome else {
        panic!("opened a profile a newer matrix-rat marked");
    };
    assert_eq!(hold, Hold::Newer);
    assert!(reason.contains("use matrix-rat 9.1.0 or newer"), "{reason}");
    // Nothing written over.
    assert_eq!(std::fs::read(paths.session_file()).unwrap(), session);
    assert_eq!(std::fs::read_to_string(format_file(&paths)).unwrap(), newer);

    // A newer session file this build cannot read is the newer build's, not damaged.
    std::fs::write(paths.session_file(), br#"{"kind":"from_the_future"}"#).unwrap();
    let outcome = restore_with(&paths, &options, &keyring).await;
    assert!(matches!(
        outcome,
        RestoreOutcome::Blocked(Blocked {
            hold: Hold::Newer,
            ..
        })
    ));

    // A logout takes the mark with what it described; nothing left, no mark matters.
    clear_with(&paths, None, &keyring).await;
    assert!(!format_file(&paths).exists());
    std::fs::write(format_file(&paths), newer).unwrap();
    assert!(matches!(
        restore_with(&paths, &options, &keyring).await,
        RestoreOutcome::NoSession
    ));
    // A login then writes this build's over it, so the next start opens.
    let active = commit_fresh_session(&paths, logged_in("DEV2").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    assert_eq!(std::fs::read_to_string(format_file(&paths)).unwrap(), ours);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A start whose session does not restore over its store (the session file names
/// another device than the store's keys) waits with the store closed.
#[tokio::test]
async fn a_start_whose_session_does_not_restore_leaves_its_stores_closed() {
    let paths = temp_paths("unrestored");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let first = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, first).await;
    let saved = std::fs::read_to_string(paths.session_file()).unwrap();
    assert!(saved.contains("\"DEV1\""));
    std::fs::write(paths.session_file(), saved.replace("\"DEV1\"", "\"DEV9\"")).unwrap();
    let (slot, held) = crate::matrix::ActiveClientSlot::holding();
    let RestoreOutcome::Blocked(Blocked { hold, reason }) =
        restore_with_slot(&paths, &options, &keyring, Some(&slot)).await
    else {
        panic!("a session of another device restores over the store");
    };
    assert_eq!(hold, Hold::Unreadable);
    assert!(reason.starts_with("Could not restore your session"));
    let held = still_held(&held);
    assert!(closed_while_held(&paths, &held).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
