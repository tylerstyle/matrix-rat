use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;

use crate::matrix::dehydrated::Catching;
use crate::matrix::devices::tests::offline;
use crate::matrix::devices::{Devices, DevicesCmd, DevicesEvent, ServerBackup, SignOutOutcome};
use crate::matrix::keyring::SecretStoreMode;
use crate::matrix::spaces::fake;
use crate::matrix::{MatrixEvent, MatrixEventRx, WorkerOptions};

/// What the sessions popup is told of the list, a new name and a sign-out, without a network.
#[tokio::test]
async fn the_sessions_popup_says_without_a_network_that_the_server_could_not_be_reached() {
    const WHY: &str = "the server could not be reached";
    let (events, mut shown) = crate::matrix::matrix_event_channel();
    let server = crate::matrix::spaces::fake::Server::start(serde_json::json!({})).await;
    let client = crate::matrix::spaces::fake::client(&server).await;
    drop(server);
    let mut devices = Devices::new(client, events);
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
    let mut told = std::collections::BTreeSet::new();
    let waited = tokio::time::timeout(Duration::from_secs(30), async {
        while told.len() < 3 {
            match shown.recv().await.expect("events closed") {
                MatrixEvent::Devices(DevicesEvent::List { watch: 1, list }) => {
                    told.insert(list.map(|_| ()).unwrap_err());
                }
                MatrixEvent::Devices(DevicesEvent::Renamed { request: 2, result }) => {
                    told.insert(result.unwrap_err());
                }
                MatrixEvent::Devices(DevicesEvent::SignedOut {
                    request: 3,
                    outcome: SignOutOutcome::Failed(why),
                }) => {
                    told.insert(why);
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(waited.is_ok(), "only told: {told:?}");
    let expected = [
        format!("Could not load the sessions: {WHY}"),
        format!("Could not rename the session: {WHY}"),
        format!("Could not sign the session out: {WHY}"),
    ];
    assert_eq!(told, expected.into());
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

/// What the windows of the sessions and of the key backup show, each asked for with a request of its
/// own: how that ends, and whether the server has said it.
const ASKED: [&str; 3] = ["/devices", "/room_keys/version", "/dehydrated_device"];
type Known = [Option<bool>; 3];

/// Takes what the watch tells until it is `all` that is known.
async fn until(shown: &mut MatrixEventRx, known: &mut Known, all: Known) {
    // Less than the time after which it asks again by itself.
    let waited = tokio::time::timeout(Duration::from_secs(20), async {
        while *known != all {
            match shown.recv().await.expect("events closed") {
                MatrixEvent::Devices(DevicesEvent::List { list, .. }) => {
                    known[0] = Some(list.is_ok());
                }
                MatrixEvent::Devices(DevicesEvent::Backup { server, .. }) => {
                    known[1] = Some(server != ServerBackup::Unknown);
                }
                MatrixEvent::Devices(DevicesEvent::Catching { state, .. }) => {
                    known[2] = Some(!matches!(state, Catching::Unknown | Catching::Unreached));
                }
                _ => {}
            }
        }
    });
    assert!(waited.await.is_ok(), "{known:?} and not {all:?}");
}

/// How much the server was asked for, once nothing more comes. (What a first look brings, as the keys of
/// this device, can have the watch look again.)
async fn asked(server: &fake::Server) -> usize {
    let quiet = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let asked = server.requests().len();
            tokio::time::sleep(Duration::from_secs(1)).await;
            if server.requests().len() == asked {
                return asked;
            }
        }
    });
    quiet.await.expect("it asks on and on")
}

/// Whatever of it the server could not be asked for is asked again as the sync is back, and not only
/// by the clock. Where nothing is missing, a sync that is back costs no request.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_open_windows_lack_is_asked_as_the_sync_is_back() {
    for missing in [Some(0), Some(1), Some(2), None] {
        let connected = Arc::new(AtomicBool::new(false));
        let now = connected.clone();
        let answer = move |request: &fake::Request| {
            let what = ASKED.iter().position(|path| request.path.ends_with(path));
            if what.is_some() && what == missing && !now.load(Ordering::SeqCst) {
                return Some(fake::Reply::Cut);
            }
            if what == Some(0) {
                return Some(fake::Reply::Json(json!({ "devices": [] }).to_string()));
            }
            let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" }).to_string();
            let asks = what.is_some() || request.path.contains("/account_data/");
            asks.then_some(fake::Reply::Status(404, none))
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let patience = Some(Duration::from_secs(5));
        let (client, crypto) = fake::own_client(&server, patience).await;
        let (events, mut shown) = crate::matrix::matrix_event_channel();
        let mut devices = Devices::new(client, events);
        devices.catch_messages(&crypto, &WorkerOptions::app(SecretStoreMode::File, false));
        devices.handle(DevicesCmd::Watch(Some(1)));
        let mut known = Known::default();
        let first = std::array::from_fn(|what| Some(Some(what) != missing));
        until(&mut shown, &mut known, first).await;

        let before = asked(&server).await;
        connected.store(true, Ordering::SeqCst);
        devices.sync_is_back();
        if missing.is_some() {
            until(&mut shown, &mut known, [Some(true); 3]).await;
        } else {
            assert_eq!(asked(&server).await, before);
        }
    }
}
