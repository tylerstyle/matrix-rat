use std::path::Path;

use super::super::new_login::commit_fresh_session;
use super::super::set_aside::{aside_for, move_aside_store};
use super::super::stores::{CRYPTO_DB, STORE_IN_USE};
use super::{
    CACHE_DBS, CACHES_SET_ASIDE, damaged_cache_dir, is_cache_file, move_caches_aside,
    move_named_aside, put_caches_back,
};
use crate::matrix::WorkerOptions;
use crate::matrix::auth::{Blocked, Hold, RestoreOutcome};
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::session::restore_with;
use crate::matrix::session::tests::{
    DISK, TestKeyring, end, logged_in, no_proc, store_open, temp_paths,
};

/// A store that cannot be moved leaves no empty `store.previous.<n>` behind, and a
/// link that leads nowhere takes a damaged-cache name as a folder would.
#[test]
fn places_are_taken_only_for_what_moved_into_them() {
    use std::os::unix::fs::PermissionsExt;
    let paths = temp_paths("aside-place-left");
    let store = paths.store_dir();
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join(CRYPTO_DB), b"keys").unwrap();
    std::fs::write(store.join(CACHE_DBS[0]), b"cache").unwrap();
    // A folder without write rights cannot be moved to another (its '..' changes).
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500)).unwrap();
    let aside = aside_for(&DISK, &paths).unwrap().unwrap();
    let moved = move_aside_store(&DISK, &paths, Some(&aside), None);
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    if moved.is_err() {
        assert!(!aside.exists(), "an empty place was left");
    }
    if moved.is_ok() {
        // As root the move works: put it back for the rest.
        std::fs::rename(aside.join("store"), &store).unwrap();
        let _ = std::fs::remove_dir_all(&aside);
    }
    std::os::unix::fs::symlink(paths.data_dir.join("nowhere"), damaged_cache_dir(&paths, 1))
        .unwrap();
    let caches = move_caches_aside(&DISK, &paths).expect("the caches are set aside");
    assert_eq!(caches.dir, damaged_cache_dir(&paths, 2));
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A cache that would not open (C8-7) is set aside, never deleted, and the session
/// runs on with a notice; when the store does not open without it either, it goes
/// back as it was. What each try opened is closed before the caches move: the
/// journal of a cache that opened is written into it and deleted, not moved along
/// to be deleted later by its name, which the new cache has then.
#[tokio::test]
async fn a_damaged_cache_is_set_aside_and_the_session_still_restores() {
    let paths = temp_paths("damaged-cache");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    // Closed before the damage: a store that closes after it writes its journal into
    // the damaged file, and with that makes it whole again.
    end(&paths, active).await;
    let store = paths.store_dir();
    let (events, media) = (store.join(CACHE_DBS[0]), store.join(CACHE_DBS[1]));
    // The SDK's own names: a store it made has both.
    assert!(events.is_file() && media.is_file());
    let damage = |file: &Path, words: &[u8]| {
        for journal in ["-wal", "-shm", "-journal"] {
            let mut name = file.as_os_str().to_owned();
            name.push(journal);
            let _ = std::fs::remove_file(&name);
        }
        std::fs::write(file, words.repeat(200)).unwrap();
    };
    damage(&events, b"not a database, only damage ");
    let outcome = restore_with(&paths, &options, &keyring).await;
    let RestoreOutcome::Running { session, notice } = outcome else {
        panic!("a damaged cache stopped the restore");
    };
    end(&paths, session).await;
    assert_eq!(notice.as_deref(), Some(CACHES_SET_ASIDE));
    let first = damaged_cache_dir(&paths, 1);
    assert_eq!(
        std::fs::read(first.join(CACHE_DBS[0])).unwrap(),
        b"not a database, only damage ".repeat(200)
    );
    // The two databases, without a journal of the media cache, which the first try
    // opened.
    let mut moved: Vec<String> = std::fs::read_dir(&first)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    moved.sort();
    assert_eq!(moved, CACHE_DBS);
    // New ones in their place.
    assert!(events.is_file() && media.is_file());

    // A store that does not open without its caches either: they go back.
    damage(&events, b"damaged again ");
    damage(
        &store.join("matrix-sdk-state.sqlite3"),
        b"the state is damaged ",
    );
    let media_bytes = std::fs::read(&media).unwrap();
    let outcome = restore_with(&paths, &options, &keyring).await;
    assert!(matches!(
        outcome,
        RestoreOutcome::Blocked(Blocked {
            hold: Hold::Unreadable,
            ..
        })
    ));
    // Nothing the two tries opened is open any more (where that can be told).
    assert_ne!(store_open(&paths).await, Some(true));
    assert_eq!(
        std::fs::read(&events).unwrap(),
        b"damaged again ".repeat(200)
    );
    assert_eq!(std::fs::read(&media).unwrap(), media_bytes);
    assert!(!damaged_cache_dir(&paths, 2).exists());
    assert!(first.join(CACHE_DBS[0]).is_file());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A restore sets no cache aside while a file in the store is open in this process,
/// other than what its own first try opened (which it waits for): what holds it may
/// still delete files there by their names. The start waits ("Try again"), with the
/// caches where they were; once the file is closed, the same start sets the damaged
/// caches aside and runs on.
#[tokio::test]
async fn a_restore_sets_no_cache_aside_while_the_store_is_still_open() {
    let paths = temp_paths("caches-still-open");
    let keyring = TestKeyring::default();
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let active = commit_fresh_session(&paths, logged_in("DEV1").await, &options, &keyring)
        .await
        .unwrap();
    end(&paths, active).await;
    // Both caches damaged: neither opens in the first try, so no journal of a cache
    // is left to go by its name while they move (what would without the wait).
    let caches = CACHE_DBS.map(|name| paths.store_dir().join(name));
    let damage = b"not a database, only damage ".repeat(200);
    for cache in &caches {
        for journal in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{journal}", cache.display()));
        }
        std::fs::write(cache, &damage).unwrap();
    }
    // Open as by a client of the session before that was not closed. (Not one of
    // the databases: a database file written over while a client has it open shares
    // that client's journal by its name.)
    let held = std::fs::File::create(paths.store_dir().join("held")).unwrap();
    if store_open(&paths).await.is_none() {
        return no_proc();
    }
    let RestoreOutcome::Blocked(Blocked { hold, reason }) =
        restore_with(&paths, &options, &keyring).await
    else {
        panic!("a cache was set aside while the store was open");
    };
    assert_eq!(hold, Hold::Unreadable);
    assert_eq!(reason, STORE_IN_USE);
    assert!(!damaged_cache_dir(&paths, 1).exists());
    for cache in &caches {
        assert_eq!(std::fs::read(cache).unwrap(), damage);
    }
    drop(held);
    let RestoreOutcome::Running { session, .. } = restore_with(&paths, &options, &keyring).await
    else {
        panic!("the closed store does not restore without its damaged cache");
    };
    end(&paths, session).await;
    for name in CACHE_DBS {
        assert_eq!(
            std::fs::read(damaged_cache_dir(&paths, 1).join(name)).unwrap(),
            damage
        );
    }
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

/// A journal that its connection deleted as it closed, after the caches were listed,
/// is no reason to keep them in place; a database that is gone still is.
#[test]
fn a_journal_gone_by_its_turn_does_not_keep_the_caches_in_place() {
    let paths = temp_paths("journal-gone");
    let store = paths.store_dir();
    std::fs::create_dir_all(&store).unwrap();
    for db in CACHE_DBS {
        std::fs::write(store.join(db), db).unwrap();
    }
    let listed =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| name.to_string()).collect() };
    let media_journal = format!("{}-wal", CACHE_DBS[1]);
    let aside = move_named_aside(
        &DISK,
        &paths,
        listed(&[&media_journal, CACHE_DBS[0], CACHE_DBS[1]]),
    )
    .expect("the caches were kept in place");
    assert_eq!(aside.moved, listed(&CACHE_DBS));
    for db in CACHE_DBS {
        assert_eq!(std::fs::read(aside.dir.join(db)).unwrap(), db.as_bytes());
        assert!(!store.join(db).exists());
    }

    // Moved back, then a database is listed that is gone: the other stays in place.
    put_caches_back(&DISK, &paths, aside, false);
    std::fs::remove_file(store.join(CACHE_DBS[1])).unwrap();
    assert!(move_named_aside(&DISK, &paths, listed(&CACHE_DBS)).is_none());
    assert_eq!(
        std::fs::read(store.join(CACHE_DBS[0])).unwrap(),
        CACHE_DBS[0].as_bytes()
    );
    assert!(!damaged_cache_dir(&paths, 1).exists());
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}

#[test]
fn only_the_caches_files_are_taken_for_cache_files() {
    for name in [
        "matrix-sdk-event-cache.sqlite3",
        "matrix-sdk-event-cache.sqlite3-wal",
        "matrix-sdk-media.sqlite3-shm",
    ] {
        assert!(is_cache_file(name), "{name}");
    }
    for name in [
        CRYPTO_DB,
        "matrix-sdk-state.sqlite3",
        "matrix-sdk-event-cache.sqlite3.bak",
        "damaged-cache.1",
    ] {
        assert!(!is_cache_file(name), "{name}");
    }
}
