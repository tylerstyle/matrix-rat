#[cfg(not(target_family = "wasm"))]
use std::ffi::OsStr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use matrix_sdk::Client;
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::encryption::{KeyExportError, RoomKeyImportError};
use matrix_sdk::ruma::api::client::uiaa::{AuthFlow, AuthType, UiaaInfo};
use zeroize::Zeroizing;

use super::{
    BackupUpload, Devices, DevicesCmd, DevicesEvent, ServerBackup, Session, SessionList,
    SessionTrust, SignOutOutcome, Staging, folder_of, import_error, password_offered,
};
use crate::matrix::dehydrated::Rest;
use crate::matrix::recovery::new_key::{self, Which};
use crate::matrix::recovery::{RecoveryKey, RecoveryOutcome};
use crate::matrix::{MatrixCmd, MatrixEvent, WorkerOptions};

fn flows(flows: &[&[AuthType]]) -> UiaaInfo {
    UiaaInfo::new(
        flows
            .iter()
            .map(|stages| AuthFlow::new(stages.to_vec()))
            .collect(),
    )
}

/// Each request the sessions popup waits on has a budget: a server that never
/// answers the list, a rename or a sign-out is told as too slow. Nothing ended either wait in
/// the browser, and natively only the SDK's timeouts and retries, a minute later.
#[tokio::test]
async fn a_server_that_does_not_answer_the_sessions_popup_is_told_as_too_slow() {
    use crate::matrix::spaces::fake;
    let server = fake::Server::answering(
        serde_json::json!({}),
        // (A sign-out asks `/delete_devices`.)
        Box::new(|request| {
            request
                .path
                .contains("devices")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let mut devices = Devices::new(client, events);
    devices.budget = Duration::from_millis(300);
    devices.handle(DevicesCmd::Watch(Some(1)));
    devices.handle(DevicesCmd::Rename {
        request: 2,
        device_id: "OTHER".to_owned(),
        name: "new name".to_owned(),
    });
    devices.handle(DevicesCmd::SignOut {
        request: 3,
        device_id: "OTHER".to_owned(),
        password: None,
    });
    let (mut listed, mut renamed, mut signed_out) = (None, None, None);
    let waited = tokio::time::timeout(Duration::from_secs(5), async {
        while listed.is_none() || renamed.is_none() || signed_out.is_none() {
            match shown.recv().await.expect("events closed") {
                MatrixEvent::Devices(DevicesEvent::List { watch: 1, list }) => {
                    listed = Some(list.map(|_| ()));
                }
                MatrixEvent::Devices(DevicesEvent::Renamed { request: 2, result }) => {
                    renamed = Some(result);
                }
                MatrixEvent::Devices(DevicesEvent::SignedOut {
                    request: 3,
                    outcome,
                }) => signed_out = Some(outcome),
                _ => {}
            }
        }
    })
    .await;
    assert!(waited.is_ok(), "the popup waited on");
    assert_eq!(
        listed,
        Some(Err(
            "Could not load the sessions: the server did not answer in time".to_owned()
        ))
    );
    assert_eq!(
        renamed,
        Some(Err(
            "Could not rename the session: the server did not answer in time".to_owned()
        ))
    );
    assert_eq!(
        signed_out,
        Some(SignOutOutcome::Failed(
            "Could not sign the session out: the server did not answer in time".to_owned()
        ))
    );
}

/// `serve` has no screen to offer recovery on: its worker neither asks the server
/// whether to offer it nor waits for the answer. The app's does.
#[tokio::test(flavor = "multi_thread")]
async fn serve_never_asks_whether_to_offer_recovery() {
    use crate::matrix::SecretStoreMode;
    use crate::matrix::spaces::fake;
    let server = fake::Server::start(serde_json::json!({})).await;
    let client = fake::client(&server).await;
    let (events, _shown) = crate::matrix::matrix_event_channel();
    let mut serve = Devices::new(client.clone(), events.clone());
    serve.offer_recovery_hint(&WorkerOptions::agent(SecretStoreMode::File));
    // Nothing started: no request, no wait.
    assert!(serve.tasks.is_empty());
    let mut app = Devices::new(client, events);
    app.offer_recovery_hint(&WorkerOptions::app(SecretStoreMode::File, false));
    assert_eq!(app.tasks.len(), 1);
}

#[test]
fn only_a_password_alone_counts_as_offered() {
    assert!(password_offered(&flows(&[&[AuthType::Password]])));
    // One way among several is enough.
    assert!(password_offered(&flows(&[
        &[AuthType::Sso],
        &[AuthType::Password]
    ])));
    // Single sign-on only, an authentication service, or nothing at all.
    assert!(!password_offered(&flows(&[&[AuthType::Sso]])));
    assert!(!password_offered(&flows(&[&[AuthType::OAuth]])));
    assert!(!password_offered(&flows(&[])));
    assert!(!password_offered(&flows(&[&[]])));
    // A password and something we cannot give.
    assert!(!password_offered(&flows(&[&[
        AuthType::Password,
        AuthType::EmailIdentity
    ]])));
    // ...unless that part is done already.
    let mut info = flows(&[&[AuthType::EmailIdentity, AuthType::Password]]);
    info.completed = vec![AuthType::EmailIdentity];
    assert!(password_offered(&info));
    // A password that was taken already is not asked for again.
    let mut info = flows(&[&[AuthType::Password]]);
    info.completed = vec![AuthType::Password];
    assert!(!password_offered(&info));
}

#[test]
fn debug_output_hides_secrets_names_and_paths() {
    let commands = [
        MatrixCmd::Devices(DevicesCmd::SignOut {
            request: 1,
            device_id: "PHONEDEVICE".into(),
            password: Some(Zeroizing::new("hunter2".to_owned())),
        }),
        MatrixCmd::Devices(DevicesCmd::Rename {
            request: 2,
            device_id: "PHONEDEVICE".into(),
            name: "secret name".into(),
        }),
        MatrixCmd::Devices(DevicesCmd::ExportKeys {
            request: 3,
            path: "/home/someone/keys.txt".into(),
            passphrase: Zeroizing::new("hunter2".to_owned()),
        }),
        MatrixCmd::Devices(DevicesCmd::ImportKeys {
            request: 4,
            path: "/home/someone/keys.txt".into(),
            passphrase: Zeroizing::new("hunter2".to_owned()),
        }),
    ];
    let session = Session {
        device_id: "PHONEDEVICE".into(),
        name: Some("secret name".into()),
        last_seen: Some(1),
        last_ip: Some("192.0.2.7".into()),
        current: false,
        trust: SessionTrust::Unverified,
    };
    let events = [
        MatrixEvent::Devices(DevicesEvent::List {
            watch: 1,
            list: Ok(SessionList {
                sessions: vec![session.clone()],
                vouched: true,
            }),
        }),
        MatrixEvent::Devices(DevicesEvent::Backup {
            watch: 1,
            server: ServerBackup::Present {
                keys: 3,
                version: "backup-version-9".into(),
            },
            upload: BackupUpload::Idle,
        }),
        MatrixEvent::Devices(DevicesEvent::Exported {
            request: 3,
            result: Ok((7, "/home/someone/keys.txt".into())),
        }),
        MatrixEvent::Devices(DevicesEvent::SignedOut {
            request: 1,
            outcome: SignOutOutcome::Web {
                url: Some("https://account.example.org/?device_id=PHONEDEVICE".into()),
            },
        }),
    ];
    let mut text = format!("{session:?}");
    for command in &commands {
        text.push_str(&format!("{command:?}"));
    }
    for event in &events {
        text.push_str(&format!("{event:?}"));
    }
    for secret in [
        "hunter2",
        "secret name",
        "someone",
        "keys.txt",
        "192.0.2.7",
        "account.example.org",
        "backup-version-9",
        "PHONEDEVICE",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    // What a failure was about, and which backup the server has.
    let failed = SignOutOutcome::Failed("Could not sign out PHONEDEVICE at example.org".into());
    let backup = ServerBackup::Present {
        keys: 7,
        version: "backup-version-9".into(),
    };
    let text = format!("{failed:?}{backup:?}");
    for secret in ["PHONEDEVICE", "example.org", "backup-version-9", "7"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("matrix-rat-keyfile-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// What the SDK does with the path it is given.
fn sdk_writes(staging: &mut Staging, name: &str, bytes: &[u8]) {
    let path = staging.path(OsStr::new(name));
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_key_file_is_staged_in_private_and_published_complete() {
    let dir = scratch("publish");
    let target = dir.join("keys.txt");
    let mut staging = Staging::create(&dir).unwrap();
    let mode = |path: &Path| {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
    };
    assert_eq!(mode(&staging.dir) & 0o777, 0o700);
    sdk_writes(&mut staging, "keys.txt", b"keys");
    // Nothing under the wanted name until it is finished.
    assert!(!target.exists());
    staging.publish(&target).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"keys");
    assert_eq!(mode(&target) & 0o777, 0o600);
    drop(staging);
    // The staging folder is gone, and the file has one name.
    assert_eq!(entries(&dir), ["keys.txt"]);
    assert_eq!(std::fs::metadata(&target).unwrap().nlink(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_key_file_never_replaces_anything_and_failures_leave_nothing() {
    let dir = scratch("refuse");
    // An existing file stays as it is.
    let target = dir.join("keys.txt");
    std::fs::write(&target, b"mine").unwrap();
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "keys.txt", b"keys");
    let refused = staging.publish(&target).unwrap_err();
    assert!(refused.contains("exists already"), "{refused}");
    drop(staging);
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");
    assert_eq!(entries(&dir), ["keys.txt"]);

    // A link that points nowhere is not followed, and nothing appears behind it.
    let link = dir.join("link.txt");
    std::os::unix::fs::symlink(dir.join("elsewhere.txt"), &link).unwrap();
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "link.txt", b"keys");
    let refused = staging.publish(&link).unwrap_err();
    assert!(refused.contains("exists already"), "{refused}");
    drop(staging);
    assert!(!dir.join("elsewhere.txt").exists());
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(entries(&dir), ["keys.txt", "link.txt"]);

    // Given up before publishing (the export failed): nothing is left.
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "other.txt", b"half");
    drop(staging);
    assert_eq!(entries(&dir), ["keys.txt", "link.txt"]);
    // Nothing written at all.
    let staging = Staging::create(&dir).unwrap();
    assert!(staging.publish(&dir.join("none.txt")).is_err());
    drop(staging);
    assert_eq!(entries(&dir), ["keys.txt", "link.txt"]);

    // The staging folder swapped for another one: not published, not cleaned out.
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "swapped.txt", b"keys");
    let moved = dir.join("moved-away");
    std::fs::rename(&staging.dir, &moved).unwrap();
    std::fs::create_dir(&staging.dir).unwrap();
    std::fs::write(staging.dir.join("swapped.txt"), b"theirs").unwrap();
    let refused = staging.publish(&dir.join("swapped.txt")).unwrap_err();
    assert!(refused.contains("replaced"), "{refused}");
    let theirs = staging.dir.clone();
    drop(staging);
    assert!(!dir.join("swapped.txt").exists());
    assert_eq!(
        std::fs::read(theirs.join("swapped.txt")).unwrap(),
        b"theirs"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_bare_file_name_means_the_current_folder() {
    assert_eq!(
        folder_of(Path::new("keys.txt").parent().unwrap()),
        Path::new(".")
    );
    assert_eq!(
        folder_of(Path::new("/tmp/keys.txt").parent().unwrap()),
        Path::new("/tmp")
    );
    // And works: staged and published next to where the tests run, then removed.
    let name = format!("matrix-rat-test-keys-{}.txt", std::process::id());
    let target = Path::new(&name);
    let parent = folder_of(target.parent().unwrap());
    let mut staging = Staging::create(parent).unwrap();
    sdk_writes(&mut staging, &name, b"keys");
    staging.publish(target).unwrap();
    drop(staging);
    assert_eq!(std::fs::read(target).unwrap(), b"keys");
    std::fs::remove_file(target).unwrap();
}

#[test]
fn import_errors_are_told_in_plain_words() {
    let wrong = import_error(&RoomKeyImportError::Export(KeyExportError::InvalidMac));
    assert!(wrong.starts_with("Wrong passphrase"), "{wrong}");
    let other = import_error(&RoomKeyImportError::Export(KeyExportError::InvalidHeaders));
    assert!(
        other.starts_with("This is not a key export file"),
        "{other}"
    );
    let missing = import_error(&RoomKeyImportError::Io(std::io::Error::from(
        std::io::ErrorKind::NotFound,
    )));
    assert!(missing.starts_with("Could not read the file"), "{missing}");
}

/// A client that nothing answers.
async fn offline() -> Client {
    Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap()
}

/// The window waits for each answer; what a change that went wrong left behind is looked at.
#[tokio::test]
async fn work_on_the_sessions_that_panics_is_answered_and_looked_at_again() {
    use futures::FutureExt as _;

    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut devices = Devices::new(offline().await, tx);
    for changes in [false, true] {
        let event = |result| DevicesEvent::Renamed { request: 9, result };
        let failed = Err("Could not do that.".to_owned());
        let work = async { panic!("a secret name") };
        if changes {
            devices.change("test", event, failed, work);
        } else {
            devices.answer("test", event, failed, work);
        }
        while devices.tasks.join_next().await.is_some() {}
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::Devices(DevicesEvent::Renamed {
                request: 9,
                result: Err(_),
            }))
        ));
        let looks_again = devices.refresh.notified().now_or_never().is_some();
        assert_eq!(looks_again, changes);
    }
}

async fn nothing_after<B>(_: RecoveryKey, _: B) -> (bool, Option<Rest>) {
    (true, None)
}

/// The browser gives no request up by itself, and the window with the key says "please wait"
/// and nothing else.
#[tokio::test]
async fn a_recovery_key_that_the_server_keeps_waiting_for_is_given_up() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut devices = Devices::new(offline().await, tx);
    tokio::time::pause();
    devices.new_key(9, async {
        let never = std::future::pending::<Result<(), _>>();
        new_key::make(&offline().await, Which::First, never, nothing_after).await
    });
    let told = tokio::time::timeout(Duration::from_secs(3_600), rx.recv()).await;
    assert!(matches!(
        told.expect("not answered"),
        Some(MatrixEvent::Devices(DevicesEvent::Recovery {
            request: 9,
            outcome: RecoveryOutcome::Failed(why),
        })) if why == "Could not set up recovery: the server did not answer in time"
    ));
}

/// The recovery key is on the screen when what is left to do begins: whatever becomes of
/// that, there is one answer.
#[tokio::test]
async fn making_a_recovery_key_is_answered_once() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut devices = Devices::new(offline().await, tx);
    devices.new_key(9, async {
        let stops = std::future::ready(Err::<(), _>(RecoveryOutcome::LosesCaught));
        new_key::make(&offline().await, Which::First, stops, nothing_after).await
    });
    while devices.tasks.join_next().await.is_some() {}
    devices.new_key(10, async {
        let panics = async { panic!("a secret key") };
        new_key::make(&offline().await, Which::First, panics, nothing_after::<()>).await
    });
    while devices.tasks.join_next().await.is_some() {}
    let told: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(matches!(
        &told[..],
        [
            MatrixEvent::Devices(DevicesEvent::Recovery {
                request: 9,
                outcome: RecoveryOutcome::LosesCaught,
            }),
            MatrixEvent::Devices(DevicesEvent::Recovery {
                request: 10,
                outcome: RecoveryOutcome::Failed(why),
            }),
        ] if why == "Setting up recovery failed unexpectedly."
    ));
}
