use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::DeviceId;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;

use super::{ANSWERED_ELSEWHERE, TWO_AT_ONCE, cancel_reason, device_label};
use crate::matrix::MatrixEvent;
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::verify::{Verifier, VerifyStage};

/// Whatever ended a verification, the user reads why in our own words, and that they
/// cancelled it only if they did.
#[test]
fn why_a_verification_ended_is_said_in_plain_words() {
    for (code, expected) in [
        ("m.timeout", "Timed out: nobody answered in time"),
        ("m.accepted", ANSWERED_ELSEWHERE),
        ("m.key_mismatch", "someone may be interfering"),
        ("m.user_mismatch", "someone may be interfering"),
        ("m.mismatched_commitment", "someone may be interfering"),
        ("m.mismatched_sas", "The emoji did not match"),
        ("m.unknown_method", "cannot compare emoji"),
        (
            "m.unknown_transaction",
            "does not know of this verification",
        ),
        ("m.unexpected_message", "did not understand each other"),
        ("m.invalid_message", "did not understand each other"),
        ("org.example.words", "did not understand each other"),
    ] {
        for by_us in [false, true] {
            let said = cancel_reason(&CancelCode::from(code), by_us, false);
            assert!(said.contains(expected), "{code}: {said}");
            assert!(!said.contains("Cancelled:"), "{code}: {said}");
            assert!(!said.contains("org.example"), "{code}: {said}");
        }
    }
    let user = |by_us, said_no| cancel_reason(&CancelCode::User, by_us, said_no);
    assert_eq!(user(true, true), "You cancelled the verification");
    assert_eq!(user(true, false), TWO_AT_ONCE);
    assert_eq!(
        user(false, false),
        "The other side cancelled the verification"
    );
}

/// A device's id is the other side's to choose, like its name: made safe to show.
#[test]
fn a_device_is_named_safely() {
    let device: &DeviceId = "DEV\u{1b}[2J\nICE\u{202e}".into();
    assert_eq!(device_label(None, device), "DEV[2J ICE");
    assert_eq!(
        device_label(Some("Phone\u{7}"), device),
        "Phone (DEV[2J ICE)"
    );
    let plain: &DeviceId = "ABCDEF".into();
    assert_eq!(device_label(Some("  "), plain), "ABCDEF");
}

/// A panic inside a verification flow clears `busy()` (`finished` becomes
/// true and the task ends) and emits a final `VerifyStage::Cancelled` update so the
/// verification popup and session never wedge permanently.
#[tokio::test]
async fn panicking_verification_flow_clears_busy_and_emits_cancelled() {
    let client = Client::builder()
        .homeserver_url("http://127.0.0.1:1")
        .build()
        .await
        .unwrap();
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&client, &CryptoHandle::default(), tx, Door::default());
    let flow_id = verifier.launch_for_test(async {
        panic!("synthetic verification flow panic");
    });

    let update = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match rx.recv().await {
                Some(MatrixEvent::Verification(u)) if u.flow == flow_id => break u,
                Some(_) => continue,
                None => panic!("events closed before verification failure arrived"),
            }
        }
    })
    .await
    .expect("timed out waiting for VerifyStage::Cancelled");

    assert!(
        matches!(update.stage, VerifyStage::Cancelled { ref reason } if reason.contains("unexpectedly")),
        "expected Cancelled stage, got {:?}",
        update.stage
    );
    assert!(
        !verifier.busy(),
        "panicking verification flow must release Verifier::busy()"
    );
    verifier.stop().await;
}

/// What follows the last stage (waiting for the signing keys) says nothing of the
/// verification: one that was told as done is not told as cancelled after that.
#[tokio::test]
async fn a_verification_that_was_told_as_done_is_not_cancelled_by_a_later_panic() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let finished = Arc::new(AtomicBool::new(false));
    let last_stage = finished.clone();
    let work = async move {
        last_stage.store(true, Ordering::SeqCst);
        panic!("a secret key");
    };
    let task = super::spawn_guarded_flow(7, "@a:x".into(), true, true, tx, finished, work);
    task.await.expect("caught");
    assert!(rx.try_recv().is_err(), "told a second end");
}
