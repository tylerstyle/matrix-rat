use std::time::Duration;

use crate::matrix::dehydrated::Rest;
use crate::matrix::devices::tests::offline;
use crate::matrix::devices::{Devices, DevicesEvent};
use crate::matrix::recovery::new_key::{self, Which};
use crate::matrix::recovery::{RecoveryKey, RecoveryOutcome};
use crate::matrix::{MatrixEvent, WorkerOptions};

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
