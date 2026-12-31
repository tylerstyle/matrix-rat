use std::sync::atomic::Ordering;
use std::time::Duration;

use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk::ruma::events::AnySyncMessageLikeEvent;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::room::message::MessageType;

use super::{FRESH_MS, addressed_to, in_room_step, is_fresh_at};
use crate::matrix::MatrixEvent;
use crate::matrix::direct::Door;
use crate::matrix::verify::own_identity::own_identity_verified;
use crate::matrix::verify::tests::next_update;
use crate::matrix::verify::{Answer, Incoming, Verifier, VerifyCmd, VerifyStage};

#[test]
fn only_requests_addressed_to_us_count() {
    use matrix_sdk::ruma::events::room::message::KeyVerificationRequestEventContent;
    use matrix_sdk::ruma::{owned_device_id, owned_user_id};
    let me = owned_user_id!("@me:example.org");
    let request = |to| {
        MessageType::VerificationRequest(KeyVerificationRequestEventContent::new(
            "verify".into(),
            vec![VerificationMethod::SasV1],
            owned_device_id!("DEVICE"),
            to,
        ))
    };
    assert!(addressed_to(&request(me.clone()), Some(&me)));
    assert!(!addressed_to(
        &request(owned_user_id!("@bob:example.org")),
        Some(&me)
    ));
    assert!(!addressed_to(&request(me.clone()), None));
    assert!(!addressed_to(&MessageType::text_plain("hi"), Some(&me)));
}

#[test]
fn steps_other_people_take_in_a_room_hurry_the_answer() {
    use matrix_sdk::ruma::user_id;
    let me = user_id!("@me:example.org");
    let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
    let event = |kind: &str, sender: &str, sent: u64| -> AnySyncMessageLikeEvent {
        // The check looks at type, sender and time only; the SDK has judged the
        // rest by then.
        let relates = serde_json::json!({ "rel_type": "m.reference", "event_id": "$request" });
        let content = match kind {
            "m.key.verification.ready" => serde_json::json!({
                "from_device": "DEVICE", "methods": ["m.sas.v1"], "m.relates_to": relates,
            }),
            "m.key.verification.start" => serde_json::json!({
                "from_device": "DEVICE",
                "method": "m.sas.v1",
                "key_agreement_protocols": ["curve25519-hkdf-sha256"],
                "hashes": ["sha256"],
                "message_authentication_codes": ["hkdf-hmac-sha256.v2"],
                "short_authentication_string": ["emoji"],
                "m.relates_to": relates,
            }),
            "m.key.verification.accept" => serde_json::json!({
                "method": "m.sas.v1",
                "key_agreement_protocol": "curve25519-hkdf-sha256",
                "hash": "sha256",
                "message_authentication_code": "hkdf-hmac-sha256.v2",
                "short_authentication_string": ["emoji"],
                "commitment": "a2V5",
                "m.relates_to": relates,
            }),
            "m.key.verification.key" => serde_json::json!({
                "key": "a2V5", "m.relates_to": relates,
            }),
            "m.key.verification.mac" => serde_json::json!({
                "mac": {}, "keys": "a2V5", "m.relates_to": relates,
            }),
            "m.key.verification.done" => serde_json::json!({ "m.relates_to": relates }),
            "m.key.verification.cancel" => serde_json::json!({
                "code": "m.user", "reason": "no", "m.relates_to": relates,
            }),
            // A message of ours that this device cannot read (yet).
            "m.room.encrypted" => serde_json::json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "a2V5",
                "sender_key": "a2V5",
                "device_id": "DEVICE",
                "session_id": "session",
            }),
            // The request itself: nothing is answered before the user accepts.
            "m.room.message" => serde_json::json!({
                "msgtype": "m.key.verification.request",
                "body": "verify",
                "from_device": "DEVICE",
                "methods": ["m.sas.v1"],
                "to": me,
            }),
            _ => panic!("no content for {kind}"),
        };
        serde_json::from_value(serde_json::json!({
            "type": kind,
            "event_id": "$step",
            "sender": sender,
            "origin_server_ts": sent,
            "content": content,
        }))
        .unwrap()
    };
    let them = "@them:example.org";
    for kind in [
        "m.key.verification.ready",
        "m.key.verification.start",
        "m.key.verification.accept",
        "m.key.verification.key",
        "m.key.verification.mac",
        "m.key.verification.done",
        "m.key.verification.cancel",
    ] {
        let live = event(kind, them, now);
        assert_eq!(live.event_type().to_string(), kind);
        assert!(in_room_step(&live, Some(me)), "{kind}");
        // Just loaded, but sent a while ago (or slightly ahead on an offset clock).
        assert!(in_room_step(
            &event(kind, them, now - FRESH_MS / 2),
            Some(me)
        ));
        assert!(in_room_step(
            &event(kind, them, now + FRESH_MS / 2),
            Some(me)
        ));
        // Our own steps (this device's, or another one's) need no answer from here.
        assert!(!in_room_step(&event(kind, me.as_str(), now), Some(me)));
        // History or far in the future.
        assert!(!in_room_step(
            &event(kind, them, now - 2 * FRESH_MS),
            Some(me)
        ));
        assert!(!in_room_step(
            &event(kind, them, now + 2 * FRESH_MS),
            Some(me)
        ));
    }
    for kind in ["m.room.message", "m.room.encrypted"] {
        let other = event(kind, them, now);
        assert_eq!(other.event_type().to_string(), kind);
        assert!(!in_room_step(&other, Some(me)), "{kind}");
    }
}

#[test]
fn freshness_window_is_symmetric() {
    use matrix_sdk::ruma::UInt;

    let ts = |ms: u64| MilliSecondsSinceUnixEpoch(UInt::new_saturating(ms));
    let now = ts(1_700_000_000_000);
    let at = now.get();
    let at_ms = u64::from(at);

    assert!(is_fresh_at(now, now));
    assert!(is_fresh_at(now, ts(at_ms - (FRESH_MS - 1))));
    assert!(!is_fresh_at(now, ts(at_ms - FRESH_MS)));
    assert!(is_fresh_at(now, ts(at_ms + (FRESH_MS - 1))));
    assert!(!is_fresh_at(now, ts(at_ms + FRESH_MS)));
}

/// Their request is not taken up then, and not declined either: that would end it for
/// the user's other devices, too.
#[tokio::test]
async fn a_request_to_a_device_that_is_not_verified_is_left_to_the_others() {
    use crate::matrix::crypto_handle::tests::{FLOW, ours_unverified, them};
    let (client, handle, ours) = ours_unverified().await;
    let theirs = them().await;
    ours.meets(&theirs).await;
    let (_, asked) = theirs.asks_for_real(&ours).await;
    ours.gets(&asked).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&client, &handle, tx, Door::default());
    verifier
        .on_incoming(Incoming {
            sender: theirs.user.to_owned(),
            flow_id: FLOW.to_owned(),
            fresh: true,
            event: None,
            again: false,
        })
        .await;
    let said = loop {
        match rx.recv().await.expect("no more events") {
            MatrixEvent::ActionFailed(said) => break said,
            MatrixEvent::Verification(update) => panic!("{update:?}"),
            _ => {}
        }
    };
    assert_eq!(
        said,
        "This device is not verified, and @them:localhost asks to verify you. Answer on a \
         verified device, or verify this one and let them ask again."
    );
    assert!(!verifier.busy());
    // It is not open here any more, where the SDK would end it with their next one.
    assert!(!handle.verifies(theirs.user).await);
}

/// The same goes for a device that is verified and lacks the signing keys: a comparison
/// there verifies nobody. While the keys may still come, it does not say so; that a
/// verification that is over still does something else is no reason to expect them.
#[tokio::test]
async fn a_request_to_a_device_without_the_signing_keys_is_left_to_the_others() {
    use crate::matrix::crypto_handle::tests::{FLOW, ours_unverified, them};
    for (runs, keys_may_come) in [(false, false), (true, false), (true, true)] {
        let (client, handle, ours) = ours_unverified().await;
        let encryption = client.encryption();
        let own = encryption.get_user_identity(ours.user).await;
        // (There is no server here for its signature.)
        let _ = own.unwrap().unwrap().verify().await;
        assert_eq!(own_identity_verified(&client).await, Some(true));
        let theirs = them().await;
        ours.meets(&theirs).await;
        let (_, asked) = theirs.asks_for_real(&ours).await;
        ours.gets(&asked).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&client, &handle, tx, Door::default());
        if runs {
            verifier.launch_for_test(std::future::pending());
            let running = verifier.running.as_ref().unwrap();
            running.finished.store(true, Ordering::SeqCst);
            // This device was verified a moment ago, and waits for them.
            running.awaits_keys.store(keys_may_come, Ordering::SeqCst);
        }
        verifier
            .on_incoming(Incoming {
                sender: theirs.user.to_owned(),
                flow_id: FLOW.to_owned(),
                fresh: true,
                event: None,
                again: false,
            })
            .await;
        if keys_may_come {
            let update = next_update(&mut rx, "U").await;
            assert_eq!(update.stage, VerifyStage::Requested);
            // It is left to another device after all.
            let leave = VerifyCmd::Answer {
                flow: update.flow,
                answer: Answer::Leave,
            };
            verifier.handle(leave).await;
        } else {
            let said = loop {
                match rx.recv().await.expect("no more events") {
                    MatrixEvent::ActionFailed(said) => break said,
                    MatrixEvent::Verification(update) => panic!("{update:?}"),
                    _ => {}
                }
            };
            assert_eq!(
                said,
                "This device lacks your signing keys, and @them:localhost asks to verify \
                 you. Answer on a device that has them, or get them (Settings → \
                 Encryption) and let them ask again."
            );
        }
        // This device is free for its own verification.
        while verifier.busy() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!handle.verifies(theirs.user).await);
        verifier.abandon().await;
    }
}
