use matrix_sdk::Client;
use zeroize::Zeroizing;

use super::{
    BackupUpload, DevicesCmd, DevicesEvent, ServerBackup, Session, SessionList, SessionTrust,
    SignOutOutcome,
};
use crate::matrix::{MatrixCmd, MatrixEvent};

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

/// A client that nothing answers.
pub(super) async fn offline() -> Client {
    Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap()
}
