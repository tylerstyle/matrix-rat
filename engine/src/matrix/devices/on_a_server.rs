//! Sessions, keys in a file and the backup, against a homeserver. Every test makes its own account
//! ([`new_account`]) and ends every session it began. `scripts/dev-homeserver.sh` starts a server.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use zeroize::Zeroizing;

use super::key_files::export_keys;
use super::{BackupUpload, DevicesCmd, DevicesEvent, ServerBackup, SessionTrust, SignOutOutcome};
use crate::matrix::testing::{
    came, first_device, homeserver, new_account, trace, wait_for, worker_paths,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, Security, spawn};

/// A plain SDK client (like Element would be) logged in as a new device.
async fn plain_login(name: &str, password: &str, device: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .expect("client");
    client
        .matrix_auth()
        .login_username(name, password)
        .initial_device_display_name(device)
        .send()
        .await
        .expect("login");
    client
        .sync_once(SyncSettings::default())
        .await
        .expect("first sync");
    client
}

/// An encrypted room of `client` with one message in it.
async fn encrypted_room_with(client: &Client, text: &str) -> matrix_sdk::Room {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    let mut create = CreateRoom::new();
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = client.create_room(create).await.expect("room");
    room.send(RoomMessageEventContent::text_plain(text))
        .await
        .expect("send");
    room
}

/// Ends a worker's session on the server and stops the worker.
async fn log_out(handle: MatrixHandle, mut events: crate::matrix::MatrixEventRx) {
    handle.send(MatrixCmd::Logout);
    // The app is told, for what it keeps, before the login form is asked for.
    wait_for(&mut events, "the logout", |e| {
        matches!(e, MatrixEvent::LoggedOut)
    })
    .await;
    let next = events.recv().await.map(|event| event.describe());
    assert_eq!(next.as_deref(), Some("NeedLogin(None)"));
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
}

/// Leaves and forgets a room and ends a plain client's session.
async fn tidy(client: Client, room: Option<matrix_sdk::Room>) {
    if let Some(room) = room {
        room.leave().await.expect("leave");
        room.forget().await.expect("forget");
    }
    client.logout().await.expect("logout");
}

fn devices(command: DevicesCmd) -> MatrixCmd {
    MatrixCmd::Devices(command)
}

/// Two logins of one account: both are listed (this one marked and verified, the
/// other not verified), renaming shows on the server and in the list, and the
/// other one is signed out with the account password, after a wrong password was
/// reported and changed nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn sessions_are_listed_renamed_and_signed_out() {
    trace();
    let (name, password) = new_account("ratsessions").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (a, mut events) = first_device(&root, &name, &password).await;
    let b = plain_login(&name, &password, "second login").await;
    let b_id = b.device_id().expect("device id").to_string();

    a.send(devices(DevicesCmd::Watch(Some(1))));
    let mut list = None;
    wait_for(&mut events, "both sessions, with keys", |e| {
        if let MatrixEvent::Devices(DevicesEvent::List { list: Ok(now), .. }) = e
            && now.sessions.len() == 2
            && now
                .sessions
                .iter()
                .any(|s| s.device_id == b_id && s.trust == SessionTrust::Unverified)
        {
            list = Some(now.clone());
        }
        list.is_some()
    })
    .await;
    let list = list.unwrap();
    assert!(list.vouched, "A trusts its own identity");
    let (own, other) = (&list.sessions[0], &list.sessions[1]);
    assert!(
        own.current && own.trust == SessionTrust::Verified,
        "{own:?}"
    );
    assert!(!other.current);
    assert_eq!(other.name.as_deref(), Some("second login"));
    let own_id = own.device_id.clone();

    // Rename the other session, then this one: the server has the names, and the
    // list follows without being asked.
    for (request, device_id, new) in [
        (1, &b_id, "  renamed phone "),
        (2, &own_id, "this one, renamed"),
    ] {
        a.send(devices(DevicesCmd::Rename {
            request,
            device_id: device_id.clone(),
            name: new.to_owned(),
        }));
        let (mut answered, mut listed) = (false, false);
        wait_for(&mut events, "the rename", |e| {
            match e {
                MatrixEvent::Devices(DevicesEvent::Renamed { request: r, result })
                    if *r == request =>
                {
                    assert_eq!(*result, Ok(()));
                    answered = true;
                }
                MatrixEvent::Devices(DevicesEvent::List { list: Ok(now), .. }) => {
                    listed = now.sessions.iter().any(|s| {
                        s.device_id == *device_id && s.name.as_deref() == Some(new.trim())
                    });
                }
                _ => {}
            }
            answered && listed
        })
        .await;
    }
    let on_server = b.devices().await.expect("devices").devices;
    let name_of = |id: &str| {
        on_server
            .iter()
            .find(|d| d.device_id == id)
            .and_then(|d| d.display_name.clone())
    };
    assert_eq!(name_of(&b_id).as_deref(), Some("renamed phone"));
    assert_eq!(name_of(&own_id).as_deref(), Some("this one, renamed"));

    // Signing out: the server asks for the password...
    let sign_out = |request, device_id: &str, password: Option<&str>| {
        a.send(devices(DevicesCmd::SignOut {
            request,
            device_id: device_id.to_owned(),
            password: password.map(|p| Zeroizing::new(p.to_owned())),
        }));
    };
    let outcome_of = |e: &MatrixEvent, wanted: u64| match e {
        MatrixEvent::Devices(DevicesEvent::SignedOut { request, outcome })
            if *request == wanted =>
        {
            Some(outcome.clone())
        }
        _ => None,
    };
    sign_out(3, &b_id, None);
    let mut outcome = None;
    wait_for(&mut events, "the server to ask for the password", |e| {
        outcome = outcome.take().or(outcome_of(e, 3));
        outcome.is_some()
    })
    .await;
    assert_eq!(outcome, Some(SignOutOutcome::NeedsPassword));
    // ...a wrong one is reported, and the session is still there...
    sign_out(4, &b_id, Some("not the password"));
    let mut outcome = None;
    wait_for(&mut events, "the wrong password to be refused", |e| {
        outcome = outcome.take().or(outcome_of(e, 4));
        outcome.is_some()
    })
    .await;
    assert_eq!(outcome, Some(SignOutOutcome::WrongPassword));
    b.whoami().await.expect("B is still logged in");
    // ...and the right one ends it: gone from the list, its token refused.
    sign_out(5, &b_id, Some(&password));
    let (mut outcome, mut alone) = (None, false);
    wait_for(&mut events, "the session to be signed out", |e| {
        outcome = outcome.take().or(outcome_of(e, 5));
        if let MatrixEvent::Devices(DevicesEvent::List { list: Ok(now), .. }) = e {
            alone = now.sessions.len() == 1 && now.sessions[0].device_id == own_id;
        }
        outcome.is_some() && alone
    })
    .await;
    assert_eq!(outcome, Some(SignOutOutcome::Done));
    b.whoami().await.expect_err("B was signed out");
    // This device is never signed out from here, password or not.
    sign_out(6, &own_id, Some(&password));
    let mut outcome = None;
    wait_for(&mut events, "the refusal", |e| {
        outcome = outcome.take().or(outcome_of(e, 6));
        outcome.is_some()
    })
    .await;
    assert!(
        matches!(&outcome, Some(SignOutOutcome::Failed(why)) if why.contains("Log out")),
        "{outcome:?}"
    );

    log_out(a, events).await;
    let _ = std::fs::remove_dir_all(root);
}

/// Keys written to a file by one device let another device of the account read a
/// message from before it existed: the file is new, private and never overwritten;
/// a wrong passphrase imports nothing; after the import the open timeline shows
/// the message without being opened again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn exported_keys_unlock_history_on_a_new_device() {
    use crate::model::{ItemRef, MsgKind};
    trace();
    let (name, password) = new_account("ratkeys").await;
    let a = plain_login(&name, &password, "first").await;
    let secret = format!("written before B existed, by {name}");
    let room = encrypted_room_with(&a, &secret).await;
    let room_id = room.room_id().to_string();

    let dir = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("exported").join("keys.txt");
    let pass = |text: &str| Zeroizing::new(text.to_owned());
    // No passphrase, no file.
    export_keys(&a, file.clone(), pass(""))
        .await
        .expect_err("an empty passphrase");
    assert!(!file.exists());
    let (count, written) = export_keys(&a, file.clone(), pass("correct horse"))
        .await
        .expect("export");
    assert!(count >= 1, "{count} keys");
    assert_eq!(written, file);
    let meta = std::fs::metadata(&file).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let exported = std::fs::read_to_string(&file).unwrap();
    assert!(
        exported.starts_with("-----BEGIN MEGOLM SESSION DATA-----"),
        "not the format Element reads"
    );
    assert!(!exported.contains(&secret) && !exported.contains(&room_id));
    // Never overwritten.
    let again = export_keys(&a, file.clone(), pass("another passphrase"))
        .await
        .expect_err("the file exists");
    assert!(again.contains("exists already"), "{again}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), exported);

    // Device B: matrix-rat, logged in after the message was sent. No backup, and A
    // is not syncing, so nobody gives it the key.
    let (b, mut events) = spawn(worker_paths(&dir, "b"));
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.clone(),
        password: password.clone().into(),
    });
    let mut opened = false;
    let mut locked = None;
    wait_for(&mut events, "B to see the locked message", |e| {
        match e {
            MatrixEvent::Rooms(rooms) if !opened && rooms.iter().any(|r| r.id == room_id) => {
                opened = true;
                b.send(MatrixCmd::OpenRoom {
                    room_id: room_id.clone(),
                    generation: 1,
                });
            }
            MatrixEvent::Timeline { messages, .. } => {
                if let Some(message) = messages.iter().find(|m| m.kind == MsgKind::Undecryptable) {
                    locked = Some((message.item.clone(), message.utd, message.body.clone()));
                }
            }
            _ => {}
        }
        locked.is_some()
    })
    .await;
    let (item, why, body) = locked.unwrap();
    eprintln!("shown as: {body} ({why:?})");
    assert!(why.is_some(), "a reason is given");
    assert!(body.starts_with("Unable to decrypt"), "{body}");
    let Some(ItemRef::Event(event_id)) = item else {
        panic!("the message has no event id");
    };

    // Trying again finds nothing: there is no backup and nobody to ask.
    b.send(MatrixCmd::RetryDecryption {
        room_id: room_id.clone(),
        event_id: event_id.clone(),
    });
    let mut retried = None;
    wait_for(&mut events, "the retry", |e| {
        if let MatrixEvent::DecryptionRetried {
            result,
            event_id: answered,
            ..
        } = e
        {
            assert_eq!(*answered, event_id);
            retried = Some(result.clone());
        }
        retried.is_some()
    })
    .await;
    assert_eq!(retried, Some(Ok(crate::matrix::Retried::StillLocked)));

    let import = |request, passphrase: &str| {
        b.send(devices(DevicesCmd::ImportKeys {
            request,
            path: file.clone(),
            passphrase: pass(passphrase),
        }));
    };
    let imported_of = |e: &MatrixEvent, wanted: u64| match e {
        MatrixEvent::Devices(DevicesEvent::Imported { request, result }) if *request == wanted => {
            Some(result.clone())
        }
        _ => None,
    };
    // A wrong passphrase imports nothing.
    import(1, "correct horse?");
    let mut result = None;
    wait_for(&mut events, "the wrong passphrase", |e| {
        result = result.take().or(imported_of(e, 1));
        result.is_some()
    })
    .await;
    let refused = result.unwrap().expect_err("a wrong passphrase");
    assert!(refused.starts_with("Wrong passphrase"), "{refused}");
    // The right one: the keys come in, and the open timeline shows the message.
    import(2, "correct horse");
    let (mut result, mut readable) = (None, false);
    wait_for(&mut events, "the import and the message", |e| {
        result = result.take().or(imported_of(e, 2));
        if let MatrixEvent::Timeline { messages, .. } = e {
            readable = messages
                .iter()
                .any(|m| m.body == secret && m.kind != MsgKind::Undecryptable);
        }
        result.is_some() && readable
    })
    .await;
    let (imported, total) = result.unwrap().expect("import");
    assert!(imported >= 1, "{imported} of {total}");
    assert_eq!(total, count);
    // Once more: nothing is new.
    import(3, "correct horse");
    let mut result = None;
    wait_for(&mut events, "the second import", |e| {
        result = result.take().or(imported_of(e, 3));
        result.is_some()
    })
    .await;
    assert_eq!(result, Some(Ok((0, count))));

    log_out(b, events).await;
    tidy(a, Some(room)).await;
    let _ = std::fs::remove_dir_all(dir);
}

/// A real export, published the safe way: nothing appears under the wanted name
/// until the file is complete; it is private; an existing file, a dangling link
/// and a folder at that name are left as they are; and nothing of the staging is
/// left behind, whether the export worked or not.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_real_export_is_published_complete_private_and_only_once() {
    trace();
    let (name, password) = new_account("ratexport").await;
    let a = plain_login(&name, &password, "first").await;
    let room = encrypted_room_with(&a, "something worth a key").await;
    let dir = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    let pass = || Zeroizing::new("correct horse".to_owned());
    let names = |dir: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };

    let file = dir.join("keys.txt");
    let (count, written) = export_keys(&a, file.clone(), pass()).await.expect("export");
    assert!(count >= 1);
    assert_eq!(written, file);
    let meta = std::fs::symlink_metadata(&file).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(meta.nlink(), 1, "the staged name is gone");
    assert_eq!(names(&dir), ["keys.txt"]);
    let exported = std::fs::read_to_string(&file).unwrap();
    assert!(exported.starts_with("-----BEGIN MEGOLM SESSION DATA-----"));
    assert!(
        exported
            .trim_end()
            .ends_with("-----END MEGOLM SESSION DATA-----")
    );

    // Something is there already: a file, a link to nowhere, a folder.
    let link = dir.join("link.txt");
    std::os::unix::fs::symlink(dir.join("elsewhere.txt"), &link).unwrap();
    let folder = dir.join("folder");
    std::fs::create_dir(&folder).unwrap();
    for taken in [&file, &link, &folder] {
        let refused = export_keys(&a, taken.clone(), pass())
            .await
            .expect_err("the name is taken");
        assert!(refused.contains("exists already"), "{refused}");
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), exported);
    assert!(!dir.join("elsewhere.txt").exists());
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(names(&dir), ["folder", "keys.txt", "link.txt"]);
    assert!(names(&folder).is_empty());
    // Into a folder that does not exist yet, and a second time under a new name.
    let deep = dir.join("new").join("keys-2.txt");
    export_keys(&a, deep.clone(), pass()).await.expect("export");
    assert_eq!(names(deep.parent().unwrap()), ["keys-2.txt"]);
    // A folder that cannot be written in: said, and nothing left anywhere.
    let locked = dir.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let refused = export_keys(&a, locked.join("keys.txt"), pass())
        .await
        .expect_err("a folder without write access");
    assert!(
        refused.starts_with("Could not write in that folder"),
        "{refused}"
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(names(&locked).is_empty());

    tidy(a, Some(room)).await;
    let _ = std::fs::remove_dir_all(dir);
}

/// The state of the key backup as the popup words it: for an account that has
/// none, and for one that has a backup and recovery, first on a device that
/// cannot read it and then, the recovery key entered, on one that can.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn backup_status_with_and_without_a_backup() {
    use crate::devices::backup_lines;
    use crate::matrix::verify::set_up_cross_signing;
    use crate::matrix::{
        BackupStatus, DeviceTrust, Identity, RecoveryStatus, SetUpOutcome, VerifyCmd,
    };
    trace();
    let words = |security: Security, (server, upload): &(ServerBackup, BackupUpload)| {
        backup_lines(Some(security), server, *upload)
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Without: a new account whose only device has set up cross-signing.
    let (name, password) = new_account("ratnobackup").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (w, mut events) = spawn(worker_paths(&root, "w"));
    w.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.clone(),
        password: password.clone().into(),
    });
    wait_for(
        &mut events,
        "no identity yet",
        |e| matches!(e, MatrixEvent::Security(s) if s.identity == Identity::Missing),
    )
    .await;
    w.send(MatrixCmd::Verification(VerifyCmd::SetUp {
        password: Some(password.clone().into()),
    }));
    w.send(devices(DevicesCmd::Watch(Some(1))));
    let (mut security, mut server) = (None, None);
    wait_for(&mut events, "a verified device without backup", |e| {
        match e {
            MatrixEvent::Security(s) => security = Some(*s),
            MatrixEvent::Devices(DevicesEvent::Backup {
                server: now,
                upload,
                ..
            }) => {
                server = Some((now.clone(), *upload));
            }
            _ => {}
        }
        security.is_some_and(|s| {
            s.device == DeviceTrust::Verified && s.recovery == RecoveryStatus::NotSetUp
        }) && matches!(server, Some((ServerBackup::Missing, _)))
    })
    .await;
    let security = security.unwrap();
    assert_eq!(security.backup, BackupStatus::Inactive);
    let text = words(security, &server.unwrap());
    eprintln!("without a backup:\n{text}\n");
    assert!(
        text.contains("There is no key backup on the server"),
        "{text}"
    );
    assert!(text.contains("Recovery is not set up"), "{text}");
    log_out(w, events).await;
    let _ = std::fs::remove_dir_all(root);

    // With: another account. A plain client sets up cross-signing and recovery
    // (which creates the backup) and writes a message, whose key is backed up.
    let (name, password) = new_account("ratbackup").await;
    let a = plain_login(&name, &password, "first").await;
    assert_eq!(
        set_up_cross_signing(&a, Some(password.clone().into())).await,
        SetUpOutcome::Done
    );
    let recovery_key = a
        .encryption()
        .recovery()
        .enable()
        .await
        .expect("recovery on A");
    let room = encrypted_room_with(&a, "something to back up").await;
    a.encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("room key backed up");

    // A new device of that account: the backup is there, but not for it.
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (b, mut events) = spawn(worker_paths(&root, "b"));
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.clone(),
        password: password.clone().into(),
    });
    b.send(devices(DevicesCmd::Watch(Some(1))));
    let (mut security, mut server) = (None::<Security>, None);
    let mut watching = false;
    wait_for(&mut events, "a backup this device cannot read", |e| {
        match e {
            // The command sent before the login was dropped with it.
            MatrixEvent::LoggedIn { .. } if !watching => {
                watching = true;
                b.send(devices(DevicesCmd::Watch(Some(1))));
            }
            MatrixEvent::Security(s) => security = Some(*s),
            MatrixEvent::Devices(DevicesEvent::Backup {
                server: now,
                upload,
                ..
            }) => {
                server = Some((now.clone(), *upload));
            }
            _ => {}
        }
        security.is_some_and(|s| s.recovery == RecoveryStatus::NeedsKey)
            && matches!(&server, Some((ServerBackup::Present { keys, .. }, _)) if *keys >= 1)
    })
    .await;
    let locked = security.unwrap();
    assert_eq!(locked.backup, BackupStatus::Inactive);
    let text = words(locked, server.as_ref().unwrap());
    assert!(
        text.starts_with("The server has a key backup (version "),
        "{text}"
    );
    eprintln!("with a backup, before the recovery key:\n{text}\n");
    assert!(
        text.contains("This device cannot read the backup: enter your recovery key."),
        "{text}"
    );

    // The recovery key entered (from here: at any time, not only at the start).
    b.send(MatrixCmd::Recover {
        key: recovery_key.into(),
    });
    let mut recovered = false;
    let in_use = came(&mut events, "the backup to be in use", |e| {
        match e {
            MatrixEvent::RecoverResult(result) => {
                assert_eq!(*result, Ok(crate::matrix::Recovered::All));
                recovered = true;
            }
            MatrixEvent::Security(s) => security = Some(*s),
            MatrixEvent::Devices(DevicesEvent::Backup {
                server: now,
                upload,
                ..
            }) => {
                server = Some((now.clone(), *upload));
            }
            _ => {}
        }
        recovered
            && security.is_some_and(|s| {
                s.backup == BackupStatus::Enabled && s.recovery == RecoveryStatus::Ready
            })
    })
    .await;
    // Which of the three did not come.
    assert!(
        in_use,
        "timed out waiting for the backup to be in use: recovered {recovered}, backup {:?}, \
         recovery {:?}",
        security.map(|s| s.backup),
        security.map(|s| s.recovery)
    );
    let text = words(security.unwrap(), server.as_ref().unwrap());
    eprintln!("after the recovery key:\n{text}\n");
    assert!(
        text.starts_with("The server has a key backup (version "),
        "{text}"
    );
    assert!(text.contains("This device has a backup key"), "{text}");
    assert!(text.contains("Recovery is set up"), "{text}");

    log_out(b, events).await;
    tidy(a, Some(room)).await;
    let _ = std::fs::remove_dir_all(root);
}
