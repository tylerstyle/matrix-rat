use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;

use crate::matrix::MatrixEvent;
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::spaces::fake;
use crate::matrix::verify::{Answer, Identity, Running, Verifier};
use crate::rt;

#[tokio::test]
async fn dropping_verifier_removes_handlers_and_stops_tasks() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .expect("client");
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let verifier = Verifier::start(&client, &CryptoHandle::default(), tx, Door::default());
    let refresh = Arc::downgrade(&verifier.refresh);

    drop(verifier);

    // Handlers stored on `client` and background tasks on `verifier` hold
    // strong refs to `refresh` and clones of `tx`; removing and aborting
    // them on drop must release every reference while `client` still lives.
    tokio::time::timeout(Duration::from_secs(2), async {
        while rx.recv().await.is_some() {}
        while refresh.strong_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("verifier handlers and tasks should tear down on drop");
    drop(client);
}

/// Normal shutdown (`stop`) tells an active verification task to cancel, whereas
/// abandoning a fenced session (`abandon`) aborts it locally without sending any
/// cancel request over the network.
#[tokio::test]
async fn abandon_aborts_running_verification_without_sending_cancel() {
    async fn make_verifier_with_flow() -> (Verifier, Arc<AtomicBool>) {
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _rx) = crate::matrix::matrix_event_channel();
        let mut verifier =
            Verifier::start(&client, &CryptoHandle::default(), events, Door::default());
        let (answers, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let told = Arc::new(AtomicBool::new(false));
        let told_task = told.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_task = finished.clone();
        let task = rt::spawn(async move {
            if let Some(Answer::Leave) = answer_rx.recv().await {
                told_task.store(true, Ordering::SeqCst);
            }
            finished_task.store(true, Ordering::SeqCst);
        });
        verifier.running = Some(Running {
            flow: 1,
            answers,
            finished,
            awaits_keys: Arc::default(),
            withdrawing: Arc::default(),
            task,
        });
        (verifier, told)
    }

    let (verifier_stop, told_stop) = make_verifier_with_flow().await;
    verifier_stop.stop().await;
    assert!(
        told_stop.load(Ordering::SeqCst),
        "a normal stop must let the verification end"
    );

    let (verifier_abandon, told_abandon) = make_verifier_with_flow().await;
    verifier_abandon.abandon().await;
    assert!(
        !told_abandon.load(Ordering::SeqCst),
        "abandon must abort locally without telling it anything"
    );
}

/// Which identity the account has is asked again as the sync is back, and not only by the clock.
#[tokio::test(flavor = "multi_thread")]
async fn how_the_encryption_stands_is_looked_at_again_as_the_sync_is_back() {
    let connected = Arc::new(AtomicBool::new(false));
    let now = connected.clone();
    let answer = move |request: &fake::Request| {
        let fails = request.path.ends_with("/keys/query") && !now.load(Ordering::SeqCst);
        fails.then_some(fake::Reply::Cut)
    };
    let server = fake::Server::answering(serde_json::json!({}), Box::new(answer)).await;
    let (client, crypto) = fake::own_client(&server, Some(Duration::from_secs(5))).await;
    let (events, mut told) = crate::matrix::matrix_event_channel();
    let verifier = Verifier::start(&client, &crypto, events, Door::default());
    let mut told_until = async |known: bool| {
        // Less than the time after which it asks again by itself.
        let waited = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let MatrixEvent::Security(now) = told.recv().await.expect("events closed")
                    && (now.identity != Identity::Unknown) == known
                {
                    return;
                }
            }
        });
        waited.await.is_ok()
    };
    assert!(told_until(false).await, "it could be asked all the same");
    // (What else has it look again at the start is over by then.)
    tokio::time::sleep(Duration::from_secs(1)).await;
    connected.store(true, Ordering::SeqCst);
    verifier.sync_is_back();
    assert!(told_until(true).await, "it was not asked again");
}
