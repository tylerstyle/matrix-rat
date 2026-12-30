//! Against a homeserver (`--ignored`): an archive of messages whose keys are not here yet. They
//! come from the backup, from another device, or not at all, and then nobody waits long.

use std::time::Duration;

use tokio::sync::watch;

use super::{markdown_bytes, register_and_login_test_user, temp};
use crate::collect::Span;
use crate::matrix::collect::{Progress, archive};
use crate::matrix::safety::IgnoredSet;
use crate::time::Instant;

/// Initial sync with `timeline.limit = 0`, asserting no `m.room.encrypted` event was
/// delivered for `room_id`. Prevents `AfterDecryptionFailure` from prefetching the
/// backed-up Megolm key during `recover()` before `archive_at()` pages `/messages`.
async fn sync_without_timeline(client: &matrix_sdk::Client, room_id: &matrix_sdk::ruma::RoomId) {
    let mut no_timeline = matrix_sdk::ruma::api::client::filter::FilterDefinition::default();
    no_timeline.room.timeline.limit = Some(matrix_sdk::ruma::UInt::MIN);
    let synced = client
        .sync_once(matrix_sdk::config::SyncSettings::default().filter(
            matrix_sdk::ruma::api::client::sync::sync_events::v3::Filter::FilterDefinition(
                no_timeline,
            ),
        ))
        .await
        .unwrap();
    let seen_encrypted = synced.rooms.joined.get(room_id).is_some_and(|joined| {
        joined.timeline.events.iter().any(|event| {
            event
                .raw()
                .get_field::<String>("type")
                .ok()
                .flatten()
                .as_deref()
                == Some("m.room.encrypted")
        })
    });
    assert!(
        !seen_encrypted,
        "Device B's sync must not show the message (its key would be fetched by the SDK)"
    );
}

/// Server-backed M2 test: an encrypted message whose Megolm key exists ONLY in the
/// server-side key backup (Device A logs out after backing up; fresh Device B recovers
/// the backup without opening a live timeline) is decrypted on the archive's UTD retry.
///
/// Device B's sync sees no timeline: a message it saw there undecryptable would make
/// the SDK fetch its key from the backup by itself (`AfterDecryptionFailure`), racing
/// the recovery, and the archive could then find it decrypted already and prove
/// nothing of its own retry (it did so once, on Continuwuity).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_decrypts_utd_from_key_backup() {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::api::client::uiaa::{
        AuthData, MatrixUserIdentifier, Password, UserIdentifier,
    };
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "bk_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let username = format!("user_{suffix}");
    let password = "pass1234";

    // Device A: register, bootstrap cross-signing, enable key backup, send encrypted message.
    let dev_a =
        register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
    dev_a.sync_once(SyncSettings::default()).await.unwrap();
    if let Some(info) = dev_a
        .encryption()
        .bootstrap_cross_signing(None)
        .await
        .err()
        .and_then(|e| e.as_uiaa_response().cloned())
    {
        let uid = dev_a.user_id().unwrap().to_string();
        let mut uiaa = Password::new(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
            password.into(),
        );
        uiaa.session = info.session;
        dev_a
            .encryption()
            .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
            .await
            .expect("bootstrap cross-signing");
    }
    let recovery_key = dev_a
        .encryption()
        .recovery()
        .enable()
        .await
        .expect("enable recovery + key backup");

    let mut create = CreateRoom::new();
    create.name = Some("Backup Retry Room".to_owned());
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_a = dev_a.create_room(create).await.expect("create enc room");
    let room_id = room_a.room_id().to_owned();
    let secret_body = format!("backup-only-secret-{suffix}");
    room_a
        .send(RoomMessageEventContent::text_plain(&secret_body))
        .await
        .expect("send encrypted message");
    dev_a
        .encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("backup steady state");
    // Log out Device A completely so the Megolm key exists ONLY in the server backup.
    dev_a.matrix_auth().logout().await.expect("logout A");
    drop(dev_a);

    // Device B: fresh client with AfterDecryptionFailure, recovers backup, never opens timeline.
    let dev_b = Client::builder()
        .homeserver_url(&homeserver)
        .with_encryption_settings(EncryptionSettings {
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            ..Default::default()
        })
        .build()
        .await
        .expect("client B");
    dev_b
        .matrix_auth()
        .login_username(&username, password)
        .initial_device_display_name("backup archive device B")
        .send()
        .await
        .expect("login B");
    sync_without_timeline(&dev_b, &room_id).await;
    dev_b
        .encryption()
        .recovery()
        .recover(&recovery_key)
        .await
        .expect("recover on B");
    assert!(
        dev_b.encryption().backups().are_enabled().await,
        "backups must be enabled on Device B after recovery"
    );
    let room_b = dev_b.get_room(&room_id).expect("room on B");

    let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);
    let archived = archive::archive_at(
        &room_b,
        Span::Everything,
        crate::files::SaveTo::Download,
        "Backup Retry Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("archive with backup retry");

    let md = markdown_bytes(&archived);
    assert!(
        md.contains(&secret_body),
        "archive must decrypt message whose key is only in backup:\n{md}"
    );
    assert!(
        !md.contains("*(could not be decrypted)*"),
        "archive must not leave backup-backed message as UTD:\n{md}"
    );
    // Its paging found the message undecryptable, and its retry decrypted it.
    assert!(
        archive::last_utd_after_paging() >= 1,
        "the archive's paging must find the message undecryptable (else its key came by \
         another path, and this proves nothing of the retry)"
    );
    assert!(
        archive::last_utd_retry_attempts() >= 1,
        "expected at least one targeted retry after backup key arrival"
    );

    let _ = dev_b.matrix_auth().logout().await;
}

/// Server-backed N1 test: with backups enabled, a room containing UTD events whose
/// session keys are NOT in the server backup stops at the ~1 s idle timeout (never
/// waiting 5 s per archive) and attempts ZERO decryption retries on each archive.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_missing_backup_keys_stops_early_without_retrying() {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::api::client::uiaa::{
        AuthData, MatrixUserIdentifier, Password, UserIdentifier,
    };
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use serde_json::json;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "bkmiss_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let username = format!("user_{suffix}");
    let password = "pass1234";

    let dev_a =
        register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
    dev_a.sync_once(SyncSettings::default()).await.unwrap();
    if let Some(info) = dev_a
        .encryption()
        .bootstrap_cross_signing(None)
        .await
        .err()
        .and_then(|e| e.as_uiaa_response().cloned())
    {
        let uid = dev_a.user_id().unwrap().to_string();
        let mut uiaa = Password::new(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
            password.into(),
        );
        uiaa.session = info.session;
        dev_a
            .encryption()
            .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
            .await
            .expect("bootstrap cross-signing");
    }
    let recovery_key = dev_a
        .encryption()
        .recovery()
        .enable()
        .await
        .expect("enable recovery + key backup");

    let mut create = CreateRoom::new();
    create.name = Some("Missing Backup Keys Room".to_owned());
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_a = dev_a.create_room(create).await.expect("create enc room");
    let room_id = room_a.room_id().to_owned();
    let backed_up_body = format!("backed-up-{suffix}");
    room_a
        .send(RoomMessageEventContent::text_plain(&backed_up_body))
        .await
        .expect("send real encrypted message");
    // Send two genuine UTD raw events whose session IDs do NOT exist in backup.
    for i in 0..2 {
        let utd_raw = matrix_sdk::ruma::serde::Raw::from_json(
            serde_json::value::RawValue::from_string(
                json!({
                    "algorithm": "m.megolm.v1.aes-sha2",
                    "ciphertext": "AwgBEpACundecryptable",
                    "device_id": "GHOSTDEV",
                    "sender_key": "ghost_sender_key_43_chars_padded_0000000000",
                    "session_id": format!("no-backup-session-{suffix}-{i}")
                })
                .to_string(),
            )
            .expect("raw utd json"),
        );
        let req = matrix_sdk::ruma::api::client::message::send_message_event::v3::Request::new_raw(
            room_id.clone(),
            matrix_sdk::ruma::TransactionId::new(),
            "m.room.encrypted".into(),
            utd_raw,
        );
        dev_a.send(req).await.expect("send raw UTD");
    }
    dev_a
        .encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("backup steady state");
    dev_a.matrix_auth().logout().await.expect("logout A");
    drop(dev_a);

    let dev_b = Client::builder()
        .homeserver_url(&homeserver)
        .with_encryption_settings(EncryptionSettings {
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            ..Default::default()
        })
        .build()
        .await
        .expect("client B");
    dev_b
        .matrix_auth()
        .login_username(&username, password)
        .initial_device_display_name("backup missing device B")
        .send()
        .await
        .expect("login B");
    sync_without_timeline(&dev_b, &room_id).await;
    dev_b
        .encryption()
        .recovery()
        .recover(&recovery_key)
        .await
        .expect("recover on B");
    assert!(dev_b.encryption().backups().are_enabled().await);
    let room_b = dev_b.get_room(&room_id).expect("room on B");

    let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);

    // Archive 1: backed-up message decrypts via targeted retry (1 retry attempt),
    // missing-key UTDs stop at the ~1 s idle timeout (well below 5 s) and are NOT retried.
    let t1 = Instant::now();
    let arch1 = archive::archive_at(
        &room_b,
        Span::Everything,
        crate::files::SaveTo::Download,
        "Missing Backup Keys Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("first archive");
    let elapsed1 = t1.elapsed();
    let md1 = markdown_bytes(&arch1);
    assert!(md1.contains(&backed_up_body), "{md1}");
    assert_eq!(
        md1.matches("*(could not be decrypted)*").count(),
        2,
        "{md1}"
    );
    assert_eq!(
        archive::last_utd_retry_attempts(),
        1,
        "only the 1 arrived session may be retried, never the 2 missing-backup UTDs"
    );
    assert!(
        elapsed1 < Duration::from_millis(3500),
        "first archive waited too long ({elapsed1:?}, expected ~1 s idle stop, not 5 s)"
    );

    // Archive 2: backed-up key is now local, only the 2 missing-backup UTDs remain ->
    // still stops at ~1 s idle (never 5 s) and attempts ZERO decryption retries.
    let t2 = Instant::now();
    let arch2 = archive::archive_at(
        &room_b,
        Span::Everything,
        crate::files::SaveTo::Download,
        "Missing Backup Keys Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("second archive");
    let elapsed2 = t2.elapsed();
    let md2 = markdown_bytes(&arch2);
    assert!(md2.contains(&backed_up_body), "{md2}");
    assert_eq!(
        md2.matches("*(could not be decrypted)*").count(),
        2,
        "{md2}"
    );
    assert_eq!(
        archive::last_utd_retry_attempts(),
        0,
        "missing-backup UTDs must attempt ZERO decryption retries"
    );
    assert!(
        elapsed2 < Duration::from_millis(3500),
        "second archive waited too long ({elapsed2:?}, expected ~1 s idle stop, not 5 s)"
    );

    // Archive 3 (`Span::Loaded`): populate the room's event cache via one backward page
    // now that Archive 1 & 2 already verified paging/retry; cached UTDs with NO server
    // page fetch must NOT wait for backup downloads (< 500 ms), while running one local
    // decrypt pass over cached UTDs so any event whose key is already in the crypto
    // store (the backed-up message) decrypts cleanly and the 2 missing-backup UTDs
    // remain UTD.
    let (rc, _drops) = crate::matrix::cache::room(&room_b)
        .await
        .expect("room cache on B");
    rc.pagination()
        .run_backwards_once(20)
        .await
        .expect("populate room cache before Span::Loaded");
    let t_loaded = Instant::now();
    let arch_loaded = archive::archive_at(
        &room_b,
        Span::Loaded,
        crate::files::SaveTo::Download,
        "Missing Backup Keys Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("loaded archive");
    let elapsed_loaded = t_loaded.elapsed();
    assert!(
        !archive::last_waited_for_keys(),
        "Span::Loaded must never enter wait_for_room_keys"
    );
    assert!(
        elapsed_loaded < Duration::from_secs(2),
        "Span::Loaded took unexpectedly long ({elapsed_loaded:?})"
    );
    let md_loaded = markdown_bytes(&arch_loaded);
    assert!(md_loaded.contains(&backed_up_body), "{md_loaded}");
    assert_eq!(
        md_loaded.matches("*(could not be decrypted)*").count(),
        2,
        "{md_loaded}"
    );

    let _ = dev_b.matrix_auth().logout().await;
}

/// Server-backed test for Task 150 item 1(e): a room key arriving via to-device
/// (`m.room_key`, NOT from key backup) while `archive_at` is waiting on
/// `room_keys_received_stream()` wakes the wait early and decrypts the UTD event.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_decrypts_utd_from_todevice_key_during_wait() {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::api::client::uiaa::{
        AuthData, MatrixUserIdentifier, Password, UserIdentifier,
    };
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "todev_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let user_a = format!("usera_{suffix}");
    let user_b = format!("userb_{suffix}");
    let password = "pass1234";

    let client_a =
        register_and_login_test_user(&homeserver, &user_a, password, &reg_token, false).await;
    client_a.sync_once(SyncSettings::default()).await.unwrap();

    let client_b = Client::builder()
        .homeserver_url(&homeserver)
        .with_encryption_settings(EncryptionSettings {
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            ..Default::default()
        })
        .build()
        .await
        .expect("client B");
    let _ = register_and_login_test_user(&homeserver, &user_b, password, &reg_token, false).await;
    client_b
        .matrix_auth()
        .login_username(&user_b, password)
        .initial_device_display_name("todevice B")
        .send()
        .await
        .expect("login B");
    client_b.sync_once(SyncSettings::default()).await.unwrap();
    // Enable key backup on B (empty for A's upcoming message) so archive_at waits up to
    // the idle budget while B receives A's to-device key via sync_once.
    if let Some(info) = client_b
        .encryption()
        .bootstrap_cross_signing(None)
        .await
        .err()
        .and_then(|e| e.as_uiaa_response().cloned())
    {
        let uid = client_b.user_id().unwrap().to_string();
        let mut uiaa = Password::new(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
            password.into(),
        );
        uiaa.session = info.session;
        client_b
            .encryption()
            .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
            .await
            .expect("bootstrap cross-signing B");
    }
    let _rk = client_b
        .encryption()
        .recovery()
        .enable()
        .await
        .expect("enable backup on B");
    assert!(client_b.encryption().backups().are_enabled().await);

    let mut create = CreateRoom::new();
    create.name = Some("ToDevice Key Wait Room".to_owned());
    create.invite = vec![client_b.user_id().unwrap().to_owned()];
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_a = client_a.create_room(create).await.expect("create enc room");
    let room_id = room_a.room_id().to_owned();
    client_b.sync_once(SyncSettings::default()).await.unwrap();
    client_b
        .join_room_by_id(&room_id)
        .await
        .expect("B join room");
    client_b.sync_once(SyncSettings::default()).await.unwrap();
    client_a.sync_once(SyncSettings::default()).await.unwrap();
    let room_b = client_b.get_room(&room_id).expect("room on B");

    // A sends an encrypted message; its Megolm session key sits in B's to-device queue
    // on the server (NOT in B's backup, and NOT yet synced by B).
    let secret_body = format!("todevice-secret-{suffix}");
    room_a
        .send(RoomMessageEventContent::text_plain(&secret_body))
        .await
        .expect("A send encrypted msg");

    let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);

    // The sync that brings B the key begins once the archive waits for it: a key that
    // came before that would leave nothing to wait for.
    archive::forget_waited_for_keys();
    let sync_client = client_b.clone();
    let sync_task = tokio::spawn(async move {
        while !archive::last_waited_for_keys() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let _ = sync_client.sync_once(SyncSettings::default()).await;
    });

    let arch = archive::archive_at(
        &room_b,
        Span::Everything,
        crate::files::SaveTo::Download,
        "ToDevice Key Wait Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("archive with to-device key arrival");
    assert!(
        archive::last_waited_for_keys(),
        "to-device key test must have entered wait_for_room_keys"
    );
    let _ = sync_task.await;

    let md = markdown_bytes(&arch);
    assert!(
        md.contains(&secret_body),
        "to-device room key arriving during wait must decrypt UTD:\n{md}"
    );
    assert!(
        !md.contains("*(could not be decrypted)*"),
        "no UTDs should remain after to-device key arrival:\n{md}"
    );
    assert_eq!(archive::last_utd_retry_attempts(), 1);

    let _ = client_a.matrix_auth().logout().await;
    let _ = client_b.matrix_auth().logout().await;
}

/// Server-backed test for Task 152 item 2: one `/messages` page containing > 10
/// distinct Megolm sessions (15 sessions via `discard_room_key`) whose keys come from
/// key backup is drained concurrently during paging with 0 broadcast lags.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_concurrent_key_drain_avoids_lag_over_ten_sessions() {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::api::client::uiaa::{
        AuthData, MatrixUserIdentifier, Password, UserIdentifier,
    };
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "conc_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let username = format!("user_{suffix}");
    let password = "pass1234";

    let dev_a =
        register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
    dev_a.sync_once(SyncSettings::default()).await.unwrap();
    if let Some(info) = dev_a
        .encryption()
        .bootstrap_cross_signing(None)
        .await
        .err()
        .and_then(|e| e.as_uiaa_response().cloned())
    {
        let uid = dev_a.user_id().unwrap().to_string();
        let mut uiaa = Password::new(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
            password.into(),
        );
        uiaa.session = info.session;
        dev_a
            .encryption()
            .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
            .await
            .expect("bootstrap cross-signing");
    }
    let recovery_key = dev_a
        .encryption()
        .recovery()
        .enable()
        .await
        .expect("enable backup");

    let mut create = CreateRoom::new();
    create.name = Some("Multi-Session Backup Room".to_owned());
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_a = dev_a.create_room(create).await.expect("create room");
    let room_id = room_a.room_id().to_owned();
    dev_a.sync_once(SyncSettings::default()).await.unwrap();

    // Archive 1: send 15 older messages (1 session) that land on Page 2, then 100 newer
    // messages on Page 1 containing 15 distinct Megolm sessions (> broadcast capacity 10).
    // When Device B archives `Span::Everything`, Page 1's 15 UTD sessions kick off 15
    // per-session backup downloads whose `room_keys_received_stream` broadcasts arrive
    // while Page 2 is fetching from `/messages`, exercising concurrent draining.
    const PAGE2_MSGS: usize = 15;
    const PAGE1_SESSIONS: usize = 15;
    const PAGE1_MSGS: usize = 100;
    let mut bodies = Vec::with_capacity(PAGE2_MSGS + PAGE1_MSGS);
    for i in 0..PAGE2_MSGS {
        let body = format!("page2-older-{i:02}-{suffix}");
        room_a
            .send(RoomMessageEventContent::text_plain(&body))
            .await
            .expect("send page2 msg");
        bodies.push(body);
    }
    for i in 0..PAGE1_MSGS {
        if i < PAGE1_SESSIONS {
            room_a.discard_room_key().await.expect("discard session");
        }
        let body = format!("page1-sess-{i:03}-{suffix}");
        room_a
            .send(RoomMessageEventContent::text_plain(&body))
            .await
            .expect("send page1 msg");
        bodies.push(body);
    }
    dev_a
        .encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("backup upload steady state");
    let _ = dev_a.matrix_auth().logout().await;

    let dev_b = Client::builder()
        .homeserver_url(&homeserver)
        .with_encryption_settings(EncryptionSettings {
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            ..Default::default()
        })
        .build()
        .await
        .expect("device B");
    dev_b
        .matrix_auth()
        .login_username(&username, password)
        .initial_device_display_name("multi-session B")
        .send()
        .await
        .expect("login B");
    sync_without_timeline(&dev_b, &room_id).await;
    dev_b
        .encryption()
        .recovery()
        .recover(&recovery_key)
        .await
        .expect("recover B");
    assert!(dev_b.encryption().backups().are_enabled().await);
    let room_b = dev_b.get_room(&room_id).expect("room on B");

    let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);

    let arch = archive::archive_at(
        &room_b,
        Span::Everything,
        crate::files::SaveTo::Download,
        "Multi-Session Backup Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("archive 15-session room");

    let pages = archive::last_pages_fetched();
    let lags = archive::last_key_stream_lags();
    let retries = archive::last_utd_retry_attempts();
    println!(
        "CONCURRENT_DRAIN_MULTI_PAGE pages={pages} sessions=16 msgs={} lags={lags} retries={retries}",
        bodies.len()
    );
    assert!(
        pages >= 2,
        "multi-page test must fetch >= 2 /messages pages (fetched {pages})"
    );
    assert_eq!(lags, 0, "concurrent key draining must avoid broadcast lags");

    let md = markdown_bytes(&arch);
    for body in &bodies {
        assert!(md.contains(body), "missing decrypted message {body}:\n{md}");
    }
    assert!(
        !md.contains("*(could not be decrypted)*"),
        "no UTDs should remain:\n{md}"
    );

    let _ = dev_b.matrix_auth().logout().await;
}

/// Server-backed test for Task 152 item 3: a cached UTD in `RoomEventCache` whose key
/// is already imported into the crypto store is decrypted by `Span::Loaded` in one
/// bounded local pass with no wait. The SDK's R2D2 redecrypts what the cache loads as
/// well, and either may be first: so the pass is tested on events of the test's own,
/// and the archive for what comes out of it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn archive_loaded_decrypts_cached_utd_when_key_already_in_store() {
    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
    let reg_token =
        std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
    let suffix = format!(
        "loadedutd_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let username = format!("user_{suffix}");
    let password = "pass1234";

    let dev_a =
        register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
    dev_a.sync_once(SyncSettings::default()).await.unwrap();

    let mut create = CreateRoom::new();
    create.name = Some("Loaded Cached UTD Room".to_owned());
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room_a = dev_a.create_room(create).await.expect("create enc room");
    let room_id = room_a.room_id().to_owned();
    dev_a.sync_once(SyncSettings::default()).await.unwrap();

    let secret_body = format!("loaded-imported-secret-{suffix}");
    room_a
        .send(RoomMessageEventContent::text_plain(&secret_body))
        .await
        .expect("send encrypted msg");

    struct RemoveDirOnDrop(std::path::PathBuf);
    impl Drop for RemoveDirOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let scratch = temp(&format!("archive-loaded-utd-{suffix}"));
    std::fs::create_dir_all(&scratch).expect("create scratch dir");
    let _cleanup = RemoveDirOnDrop(scratch.clone());
    let key_file = scratch.join("keys.txt");
    let store_dir = scratch.join("store");
    dev_a
        .encryption()
        .export_room_keys(key_file.clone(), "export-pw", |_| true)
        .await
        .expect("export room keys");
    let _ = dev_a.matrix_auth().logout().await;

    // Device B pass 1: sync with event cache subscribed (without the room key) so the
    // encrypted event is persisted in SQLite `RoomEventCache` as a UTD.
    let (session, mut utds) = {
        let dev_b1 = Client::builder()
            .homeserver_url(&homeserver)
            .sqlite_store(&store_dir, None)
            .build()
            .await
            .expect("device B1");
        dev_b1
            .matrix_auth()
            .login_username(&username, password)
            .initial_device_display_name("loaded UTD B")
            .send()
            .await
            .expect("login B1");
        dev_b1.sync_once(SyncSettings::default()).await.unwrap();
        let room_b1 = dev_b1.get_room(&room_id).expect("room on B1");
        let (rc, _drops) = crate::matrix::cache::room(&room_b1)
            .await
            .expect("room cache B1");
        let cached = rc.events().await.expect("cached events B1");
        let utds: Vec<_> = cached.into_iter().filter(|e| e.kind.is_utd()).collect();
        assert_eq!(
            utds.len(),
            1,
            "event cache must hold the UTD before key import"
        );
        (dev_b1.session().expect("session B1"), utds)
    };

    // Device B pass 2: reopen the SQLite store and import the room key into the crypto
    // store, before the event cache is opened.
    let dev_b2 = Client::builder()
        .homeserver_url(&homeserver)
        .sqlite_store(&store_dir, None)
        .build()
        .await
        .expect("device B2");
    dev_b2.restore_session(session).await.expect("restore B2");
    let imported = dev_b2
        .encryption()
        .import_room_keys(key_file, "export-pw")
        .await
        .expect("import keys on B2");
    assert!(imported.imported_count >= 1, "{imported:?}");

    let room_b2 = dev_b2.get_room(&room_id).expect("room on B2");
    archive::retry_loaded_utds(&room_b2, &mut utds).await;
    assert!(
        !utds[0].kind.is_utd(),
        "the pass must decrypt a UTD whose key is already in store"
    );
    assert_eq!(archive::last_utd_retry_attempts(), 1);
    assert!(
        !archive::last_waited_for_keys(),
        "the pass over loaded events must never enter wait_for_room_keys"
    );

    let (_rc2, _drops2) = crate::matrix::cache::room(&room_b2)
        .await
        .expect("room cache B2");

    let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
    let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
    let progress = Progress::new(&ev_tx, 1);

    let t0 = Instant::now();
    let arch = archive::archive_at(
        &room_b2,
        Span::Loaded,
        crate::files::SaveTo::Download,
        "Loaded Cached UTD Room".to_owned(),
        &ignored_rx,
        &progress,
        crate::archive::Stamp::now(),
    )
    .await
    .expect("Span::Loaded archive");
    let elapsed = t0.elapsed();
    assert!(
        !archive::last_waited_for_keys(),
        "Span::Loaded must never enter wait_for_room_keys"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "Span::Loaded took unexpectedly long ({elapsed:?})"
    );
    // None where R2D2 was first.
    assert!(archive::last_utd_retry_attempts() <= 1);
    let md = markdown_bytes(&arch);
    assert!(
        md.contains(&secret_body),
        "Span::Loaded must decrypt cached UTD whose key is already in store:\n{md}"
    );
    assert!(
        !md.contains("*(could not be decrypted)*"),
        "no UTDs should remain:\n{md}"
    );

    let _ = dev_b2.matrix_auth().logout().await;
}
