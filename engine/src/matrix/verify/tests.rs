use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;

use super::{Answer, Running, Verifier, VerifyCmd, VerifyUpdate};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::rt;

// `invite/on_a_server.rs` still takes them from here.
pub(in crate::matrix) use crate::matrix::testing::{
    first_device, new_account, plain_login, wait_for,
};

#[test]
fn debug_output_hides_the_password() {
    let command = MatrixCmd::Verification(VerifyCmd::SetUp {
        password: Some(String::from("hunter2").into()),
    });
    assert!(!format!("{command:?}").contains("hunter2"));
}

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

/// The next verification update, skipping other news.
pub(super) async fn next_update(
    events: &mut crate::matrix::MatrixEventRx,
    what: &str,
) -> VerifyUpdate {
    let wait = async {
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::Verification(update) => {
                    eprintln!("{what}: flow {} {:?}", update.flow, update.stage);
                    return update;
                }
                MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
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
