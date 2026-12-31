use std::time::Duration;

use crate::matrix::MatrixEvent;
use crate::matrix::devices::tests::offline;
use crate::matrix::devices::{Devices, DevicesCmd, DevicesEvent, SignOutOutcome};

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
