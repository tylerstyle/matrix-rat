use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::AnySyncMessageLikeEvent;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;
use matrix_sdk::ruma::events::room::encrypted::RoomEncryptedEventContent;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::{DeviceId, MilliSecondsSinceUnixEpoch, UserId};
use tokio::sync::Notify;
use tokio::sync::mpsc::unbounded_channel;

use super::{
    ANSWERED_ELSEWHERE, Answer, FRESH_MS, Incoming, JOIN_AT_MOST_EVERY, KeyRequestWakes, Running,
    STORED, SetUpOutcome, TWO_AT_ONCE, Target, UTD_FRESH_MS, Verifier, VerifyCmd, VerifyStage,
    VerifyUpdate, WAKE_BURST, WAKE_EVERY, WAKE_SESSIONS, WAKE_SETTLE, addressed_to, cancel_reason,
    device_label, in_room_step, is_fresh_at, know_member, megolm_session, membership, noted,
    own_identity_verified, recovery_states, send_queued, signature_arrived, unless_cancelled,
    verification_states, within,
};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::outbox::ByHand;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::rt;
use crate::time::Instant;

// `invite/on_a_server.rs` still takes them from here.
pub(in crate::matrix) use crate::matrix::testing::{
    first_device, new_account, plain_login, wait_for,
};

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

/// Whether this device is verified, and recovery's state, keep no waker for the
/// security watch's turns for other things (each change of anyone's devices), as
/// eyeball's `Subscriber` kept one each.
#[tokio::test]
async fn the_security_states_keep_no_waker_for_turns_of_the_watch_they_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = crate::matrix::left::testing::Server::default()
        .client()
        .await;
    let encryption = client.encryption();
    let mut bare = encryption.verification_state();
    assert!(
        kept_over_turns(&mut bare, 50) >= 50,
        "as the SDK hands it out"
    );
    let mut verification = verification_states(&encryption);
    assert_eq!(kept_over_turns(&mut verification, 50), 0);
    assert!(
        verification.kept() <= 1,
        "the verification state kept {} wakers",
        verification.kept()
    );
    let mut recovery = recovery_states(&encryption);
    assert_eq!(kept_over_turns(&mut recovery, 50), 0);
    assert!(
        recovery.kept() <= 1,
        "recovery's state kept {} wakers",
        recovery.kept()
    );
}

/// The SDK says that a comparison is over before it writes down what came of it.
#[tokio::test(start_paused = true)]
async fn what_the_store_learns_a_moment_late_still_counts() {
    let began = tokio::time::Instant::now();
    assert!(noted(|| async { began.elapsed() >= Duration::from_secs(3) }).await);
    assert!(noted(|| async { true }).await);
    let began = tokio::time::Instant::now();
    assert!(!noted(|| async { false }).await);
    assert!(began.elapsed() < Duration::from_secs(5));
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

#[test]
fn key_request_wakes_are_rationed() {
    let start = Instant::now();
    let at = |secs: u64| start + Duration::from_secs(secs);
    let mut wakes = KeyRequestWakes::new(start);
    // Before the first sync is through, and for a while after: nothing. But a
    // session that was only refused for that keeps its chance.
    assert!(!wakes.allow(at(0), "backlog", true, true));
    wakes.caught_up(at(5));
    assert!(!wakes.allow(at(6), "early", true, true));
    let live = 5 + WAKE_SETTLE.as_secs();
    assert!(wakes.allow(at(live + 1), "early", true, true));
    assert!(!wakes.allow(at(live + 1), "early", true, true));
    // History (a room being loaded) never wakes, and marks its session as seen.
    assert!(!wakes.allow(at(live + 1), "history", false, true));
    assert!(!wakes.allow(at(live + 2), "history", true, true));
    // A new message of a new session: one wake, and none for the next of it.
    assert!(wakes.allow(at(live + 2), "a", true, true));
    assert!(!wakes.allow(at(live + 2), "a", true, true));
    assert!(!wakes.allow(at(live + 600), "a", true, true));
    // The ration is used up: refused, but not forgotten.
    assert!(!wakes.allow(at(live + 2), "b", true, true));
    assert!(wakes.allow(at(live + 2 + WAKE_EVERY.as_secs()), "b", true, true));
    // No other verified device, so no request can be waiting: nothing is sent,
    // and the session keeps its chance for when there is one.
    assert!(!wakes.allow(at(live + 900), "c", true, false));
    assert!(wakes.allow(at(live + 901), "c", true, true));

    // A flood of new sessions: the burst, then one per interval, whatever comes.
    let mut wakes = KeyRequestWakes::new(start);
    wakes.caught_up(start);
    let base = WAKE_SETTLE.as_secs();
    let mut allowed = 0;
    for n in 0..10_000u64 {
        // Ten new sessions a second, for 1000 seconds.
        if wakes.allow(at(base + n / 10), &format!("s{n}"), true, true) {
            allowed += 1;
        }
    }
    let most = u64::from(WAKE_BURST) + 1000 / WAKE_EVERY.as_secs();
    assert!(allowed <= most, "{allowed} wakes, at most {most} expected");
    assert!(allowed >= most - 1, "{allowed} wakes");
    // The same flood from one session that is refused again and again: no more.
    let mut wakes = KeyRequestWakes::new(start);
    wakes.caught_up(start);
    let mut allowed = 0;
    for n in 0..10_000u64 {
        let session = if n % 2 == 0 {
            "same".to_owned()
        } else {
            format!("s{n}")
        };
        if wakes.allow(at(base + n / 10), &session, true, true) {
            allowed += 1;
        }
    }
    assert!(allowed <= most, "{allowed} wakes, at most {most} expected");
    // Never more than the burst within one interval.
    let mut wakes = KeyRequestWakes::new(start);
    wakes.caught_up(start);
    let mut times = Vec::new();
    for n in 0..3_000u64 {
        let now = start + WAKE_SETTLE + Duration::from_millis(n * 100);
        if wakes.allow(now, &format!("t{n}"), true, true) {
            times.push(now);
        }
    }
    for window in times.windows(WAKE_BURST as usize + 1) {
        assert!(
            window[WAKE_BURST as usize].duration_since(window[0]) >= WAKE_EVERY,
            "{times:?}"
        );
    }
    // After a quiet time the full burst is back, and no more than that.
    let later = base + 400 + 3600;
    let again = (0..10)
        .filter(|n| wakes.allow(at(later), &format!("u{n}"), true, true))
        .count();
    assert_eq!(again, WAKE_BURST as usize);
    // The memory of sessions is bounded, whatever is seen.
    for n in 0..(2 * WAKE_SESSIONS) {
        wakes.allow(at(later), &format!("old{n}"), false, true);
    }
    assert_eq!(wakes.seen.len(), WAKE_SESSIONS);
    // The time of the first sync is set once.
    let mut wakes = KeyRequestWakes::new(start);
    wakes.caught_up(at(0));
    wakes.caught_up(at(1000));
    assert!(wakes.allow(at(WAKE_SETTLE.as_secs()), "x", true, true));
}

#[test]
fn only_megolm_messages_have_a_session_to_ask_for() {
    let megolm: RoomEncryptedEventContent = serde_json::from_value(serde_json::json!({
        "algorithm": "m.megolm.v1.aes-sha2",
        "ciphertext": "a2V5",
        "sender_key": "a2V5",
        "device_id": "DEVICE",
        "session_id": "the-session",
    }))
    .unwrap();
    assert_eq!(megolm_session(&megolm), Some("the-session"));
    let olm: RoomEncryptedEventContent = serde_json::from_value(serde_json::json!({
        "algorithm": "m.olm.v1.curve25519-aes-sha2",
        "ciphertext": {},
        "sender_key": "a2V5",
    }))
    .unwrap();
    assert_eq!(megolm_session(&olm), None);
    // Sent two minutes ago or more is history.
    let now = MilliSecondsSinceUnixEpoch::now();
    let ago = |ms: u64| {
        MilliSecondsSinceUnixEpoch(matrix_sdk::ruma::UInt::new_saturating(
            u64::from(now.get()) - ms,
        ))
    };
    assert!(within(now, ago(1_000), UTD_FRESH_MS));
    assert!(!within(now, ago(UTD_FRESH_MS), UTD_FRESH_MS));
    // A clock that runs ahead is allowed for by the same amount.
    let ahead = |ms: u64| {
        MilliSecondsSinceUnixEpoch(matrix_sdk::ruma::UInt::new_saturating(
            u64::from(now.get()) + ms,
        ))
    };
    assert!(within(now, ahead(UTD_FRESH_MS - 1_000), UTD_FRESH_MS));
    assert!(!within(now, ahead(UTD_FRESH_MS), UTD_FRESH_MS));
}

#[test]
fn debug_output_hides_the_password() {
    let command = MatrixCmd::Verification(VerifyCmd::SetUp {
        password: Some(String::from("hunter2").into()),
    });
    assert!(!format!("{command:?}").contains("hunter2"));
}

/// A nudge the server never answers is given up after its bound, and the next wake
/// sends the next one. In the browser nothing else ended it, and every later nudge
/// waited behind it.
#[tokio::test]
async fn a_nudge_the_server_never_answers_does_not_hold_up_the_next() {
    use crate::matrix::spaces::fake;
    let server = fake::Server::answering(
        serde_json::json!({}),
        Box::new(|request| {
            request
                .path
                .contains("/sendToDevice/")
                .then_some(fake::Reply::Never)
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let wake = Arc::new(Notify::new());
    let nudges = tokio::spawn(send_queued(
        client,
        wake.clone(),
        Duration::from_millis(200),
    ));
    let sent = || {
        server
            .requests()
            .iter()
            .filter(|request| request.path.contains("/sendToDevice/"))
            .count()
    };
    let until = |n: usize| async move {
        while sent() < n {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    wake.notify_one();
    tokio::time::timeout(Duration::from_secs(5), until(1))
        .await
        .expect("the first nudge");
    wake.notify_one();
    let next = tokio::time::timeout(Duration::from_secs(3), until(2)).await;
    nudges.abort();
    assert!(next.is_ok(), "the next nudge waited behind the first");
}

/// The other side's steps can come faster than they are looked at, its `done` first
/// among them. Nothing is verified by that: the emoji are compared, and only when both
/// have confirmed them is it over, whatever came first.
#[tokio::test]
async fn steps_that_come_together_verify_nobody_before_the_comparison() {
    use crate::matrix::crypto_handle::tests::{FLOW, up_to_the_emoji};
    let two = up_to_the_emoji().await;
    two.they_are_done_already().await;
    let them = two.theirs.user;
    let encryption = two.client.encryption();
    let request = encryption.get_verification_request(them, FLOW).await;
    let request = request.expect("the request");
    assert!(request.is_done(), "the SDK calls the request done");

    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&two.client, &two.handle, tx, Door::default());
    verifier.launch(Some(request), Target::User(them.to_owned()));
    let stage = next_update(&mut rx, "U").await.stage;
    assert!(matches!(stage, VerifyStage::Compare { .. }), "{stage:?}");

    let their_mac = two.their_done_comes_first().await;
    two.ours.gets(&their_mac).await;
    // (There is no server here that could store it.)
    assert_eq!(next_update(&mut rx, "U").await.stage, VerifyStage::Saving);
    assert!(two.ours.trusts(&two.theirs).await);
}

/// A person is verified by the account's own identity. While this device has not
/// confirmed that, a comparison with them verifies nobody, and is not shown as if.
#[tokio::test]
async fn a_device_that_is_not_verified_verifies_nobody_else() {
    use crate::matrix::crypto_handle::tests::{FLOW, ours_unverified, up_to_the_emoji_of};
    let two = up_to_the_emoji_of(ours_unverified().await).await;
    let them = two.theirs.user;
    let encryption = two.client.encryption();
    let request = encryption.get_verification_request(them, FLOW).await;
    let request = request.expect("the request");
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&two.client, &two.handle, tx, Door::default());
    verifier.launch(Some(request), Target::User(them.to_owned()));
    let stage = next_update(&mut rx, "U").await.stage;
    assert!(matches!(stage, VerifyStage::Compare { .. }), "{stage:?}");
    let their_mac = two.their_done_comes_first().await;
    two.ours.gets(&their_mac).await;
    let stage = next_update(&mut rx, "U").await.stage;
    let VerifyStage::Cancelled { reason } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(
        reason,
        "You both confirmed, but this device is not verified, so @them:localhost does not \
         count as verified. Verify this device first, then them again."
    );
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

/// A server that takes requests and never answers does not hold up the end.
#[tokio::test(start_paused = true)]
async fn a_server_that_hangs_ends_the_wait_for_a_signature() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.local_addr().unwrap());
    let two = crate::matrix::crypto_handle::tests::up_to_the_emoji_at(&address).await;
    let began = tokio::time::Instant::now();
    let (door, hurry) = (Door::default(), Notify::new());
    assert!(!signature_arrived(&two.client, &door, two.theirs.user, &hurry).await);
    assert!(began.elapsed() < STORED * 2, "{:?}", began.elapsed());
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

/// A list of members fetched while the server was still making the chat counts as the
/// whole one, and whoever is missing in it gets no key.
#[tokio::test(flavor = "multi_thread")]
async fn someone_missing_in_an_early_list_gets_the_key_all_the_same() {
    use crate::matrix::invite::tests as inviting;
    use crate::matrix::spaces::fake::{ME, Reply};

    let complete = Arc::new(AtomicBool::new(false));
    let bob = inviting::keys_of(inviting::BOB, "BOBDEVICE").await;
    let (server, _client, room) = inviting::alice_in(vec![inviting::encryption()], Some(bob), {
        let complete = complete.clone();
        move |request| {
            (inviting::is_members(request) && complete.load(Ordering::SeqCst)).then(|| {
                let people = [(ME, "join"), (inviting::BOB, "join")];
                Reply::Json(inviting::member_list(&people).to_string())
            })
        }
    })
    .await;
    room.sync_members().await.unwrap();
    complete.store(true, Ordering::SeqCst);
    // What the SDK does by itself: Bob cannot read this.
    inviting::say(&room, "for nobody").await;
    assert_eq!(inviting::count(&server, inviting::is_to_device), 0);

    let bob = <&UserId>::try_from(inviting::BOB).unwrap();
    know_member(&room, bob, &Door::default()).await;
    inviting::say(&room, "for Bob").await;
    assert_eq!(inviting::count(&server, inviting::is_to_device), 1);
}

/// Alice, who has a chat with Bob: `memberships` says how he stands to it, one after
/// the other as the server is asked, the last from then on. (`none`: it knows of
/// nothing. `never`: no answer.)
struct AskingBob {
    server: crate::matrix::spaces::fake::Server,
    client: Client,
    verifier: Verifier,
    events: crate::matrix::MatrixEventRx,
}

impl AskingBob {
    async fn start(memberships: &'static [&'static str]) -> Self {
        Self::start_at(memberships, Door::default()).await
    }

    /// What Alice sends asks at this `door`.
    async fn start_at(memberships: &'static [&'static str], door: Door) -> Self {
        use std::sync::atomic::AtomicUsize;

        use serde_json::json;

        use crate::matrix::invite::tests as inviting;
        use crate::matrix::spaces::fake::{self, Reply};

        let asked = AtomicUsize::new(0);
        let syncs = AtomicUsize::new(0);
        let bob = inviting::keys_of(inviting::BOB, "BOBDEVICE").await;
        let (server, client, _room) = inviting::alice_in(Vec::new(), Some(bob), move |request| {
            let now = |n: usize| memberships[n.min(memberships.len() - 1)];
            let answer = if request.path.ends_with("/sync") {
                // Every answer has news of the chat, and says that it is Bob's.
                let n = syncs.fetch_add(1, Ordering::SeqCst);
                let room = fake::joined(false, vec![inviting::encryption()]);
                json!({
                    "next_batch": format!("s{n}"),
                    "rooms": { "join": { inviting::ROOM: room } },
                    "account_data": { "events": [{
                        "type": "m.direct",
                        "content": { inviting::BOB: [inviting::ROOM] },
                    }] },
                })
            } else if request
                .path
                .ends_with(&format!("/state/m.room.member/{}", inviting::BOB))
            {
                match now(asked.fetch_add(1, Ordering::SeqCst)) {
                    "never" => return Some(Reply::Never),
                    "none" => {
                        let error = json!({ "errcode": "M_NOT_FOUND", "error": "" });
                        return Some(Reply::Status(404, error.to_string()));
                    }
                    known => json!({ "membership": known }),
                }
            } else if inviting::is_members(request) {
                let last = asked.load(Ordering::SeqCst).saturating_sub(1);
                inviting::member_list(&[(fake::ME, "join"), (inviting::BOB, now(last))])
            } else {
                return None;
            };
            Some(Reply::Json(answer.to_string()))
        })
        .await;
        let (tx, events) = crate::matrix::matrix_event_channel();
        let mut verifier = Verifier::start(&client, &CryptoHandle::default(), tx, door);
        verifier
            .handle(VerifyCmd::RequestUser {
                user_id: inviting::BOB.to_owned(),
            })
            .await;
        Self {
            server,
            client,
            verifier,
            events,
        }
    }

    async fn next(&mut self) -> VerifyUpdate {
        next_update(&mut self.events, "Alice").await
    }

    /// The messages sent so far.
    fn sent(&self) -> usize {
        crate::matrix::invite::tests::count(&self.server, |request| {
            request.method == "PUT" && request.path.contains("/send/")
        })
    }

    async fn news(&self) {
        self.client
            .sync_once(matrix_sdk::config::SyncSettings::default())
            .await
            .unwrap();
    }
}

/// Where the server's answer tells nothing, they are asked for again, and not invited.
#[tokio::test]
async fn someone_who_never_was_in_the_chat_is_told_from_one_the_server_says_nothing_of() {
    use crate::matrix::invite::tests as inviting;
    use crate::matrix::spaces::fake::Reply;
    use serde_json::{Value, json};

    let refused = |status: u16, code: &str| {
        Reply::Status(status, json!({ "errcode": code, "error": "" }).to_string())
    };
    let says = |content: Value| Reply::Json(content.to_string());
    for (answer, expected) in [
        (says(json!({ "membership": "join" })), Ok(Some("join"))),
        (says(json!({ "membership": "leave" })), Ok(Some("leave"))),
        (refused(404, "M_NOT_FOUND"), Ok(None)),
        (refused(404, "M_UNRECOGNIZED"), Err(())),
        (refused(403, "M_FORBIDDEN"), Err(())),
        (
            says(json!({ "membership": "join", "displayname": 7 })),
            Err(()),
        ),
        (says(json!({})), Err(())),
    ] {
        let (_server, _client, room) = inviting::alice_in(Vec::new(), None, move |request| {
            let path = format!("/state/m.room.member/{}", inviting::BOB);
            request.path.ends_with(&path).then(|| answer.clone())
        })
        .await;
        let bob = <&UserId>::try_from(inviting::BOB).unwrap();
        let said = membership(&room, bob).await.map_err(|_| ());
        let expected = expected.map(|known| known.map(MembershipState::from));
        assert_eq!(said, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_asked_while_nothing_may_go_out() {
    for (paused, why) in [
        (true, "this tab is paused"),
        (false, "another tab is in use"),
    ] {
        let fence = tokio::sync::watch::Sender::new(!paused);
        let session = ByHand::new(&fence, std::time::Duration::ZERO);
        if paused {
            session.pause();
        }
        let mut asking = AskingBob::start_at(&["join"], Door::of(&session)).await;
        let ended = loop {
            let stage = asking.next().await.stage;
            if stage.is_final() {
                break stage;
            }
        };
        let reason = format!("Could not send the verification request: {why}");
        assert_eq!(ended, VerifyStage::Cancelled { reason });
        assert_eq!(asking.sent(), 0);
    }
}

/// A request from before someone is in the chat would be history to them.
#[tokio::test(flavor = "multi_thread")]
async fn someone_is_asked_only_once_they_are_in_the_chat() {
    let mut asking = AskingBob::start(&["invite", "invite", "join"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    assert_eq!(asking.next().await.stage, VerifyStage::Invited);
    assert_eq!(asking.sent(), 0);
    asking.news().await;
    // (The next question is a second away: this one is for the answer after that.)
    tokio::time::sleep(JOIN_AT_MOST_EVERY + Duration::from_millis(500)).await;
    assert_eq!(asking.sent(), 0, "asked before Bob was there");
    asking.news().await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    tokio::time::timeout(Duration::from_secs(10), async {
        while asking.sent() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Bob was never asked");
    // He can read it, and nobody invited him again.
    let requests = asking.server.requests();
    let at = |what: &str| requests.iter().position(|r| r.path.contains(what));
    assert!(at("/sendToDevice/").unwrap() < at("/send/").unwrap());
    assert_eq!(at("/invite"), None);
    asking.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_who_declines_the_invitation_is_not_asked() {
    let mut asking = AskingBob::start(&["invite", "leave"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    assert_eq!(asking.next().await.stage, VerifyStage::Invited);
    asking.news().await;
    let ended = asking.next().await.stage;
    assert!(
        matches!(&ended, VerifyStage::Cancelled { reason } if reason.contains("did not accept")),
        "{ended:?}"
    );
    assert_eq!(asking.sent(), 0);
    asking.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_someone_to_join_can_be_cancelled() {
    let mut asking = AskingBob::start(&["invite"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    let invited = asking.next().await;
    assert_eq!(invited.stage, VerifyStage::Invited);
    assert!(asking.verifier.busy());
    asking
        .verifier
        .handle(VerifyCmd::Answer {
            flow: invited.flow,
            answer: Answer::Cancel,
        })
        .await;
    let ended = asking.next().await.stage;
    assert!(matches!(ended, VerifyStage::Cancelled { .. }), "{ended:?}");
    assert!(!asking.verifier.busy());
    assert_eq!(asking.sent(), 0);
    asking.verifier.abandon().await;
}

/// Someone who had left the chat is invited again: once, also while the server does not
/// show the invitation yet (it refuses a second one).
#[tokio::test(flavor = "multi_thread")]
async fn someone_who_left_the_chat_is_invited_once() {
    let mut asking = AskingBob::start(&["leave", "none", "invite", "join"]).await;
    assert_eq!(asking.next().await.stage, VerifyStage::Waiting);
    assert_eq!(asking.next().await.stage, VerifyStage::Invited);
    tokio::time::timeout(Duration::from_secs(20), async {
        while asking.sent() == 0 {
            asking.news().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Bob was never asked");
    let invites = crate::matrix::invite::tests::count(&asking.server, |request| {
        request.path.ends_with("/invite")
    });
    assert_eq!(invites, 1);
    asking.verifier.abandon().await;
}

/// Cancel counts at once also while the server is being asked something, and nothing
/// goes out after it.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_asked_after_a_cancel() {
    use crate::matrix::invite::tests::count;

    let mut asking = AskingBob::start(&["never"]).await;
    let waiting = asking.next().await;
    assert_eq!(waiting.stage, VerifyStage::Waiting);
    let look = |request: &crate::matrix::spaces::fake::Request| {
        request.path.contains("/state/m.room.member/")
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while count(&asking.server, look) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server was not asked about Bob");
    asking
        .verifier
        .handle(VerifyCmd::Answer {
            flow: waiting.flow,
            answer: Answer::Cancel,
        })
        .await;
    let ended = asking.next().await.stage;
    assert!(matches!(ended, VerifyStage::Cancelled { .. }), "{ended:?}");
    assert_eq!(asking.sent(), 0);
    assert_eq!(count(&asking.server, |r| r.path.ends_with("/invite")), 0);
    asking.verifier.abandon().await;

    // What was cancelled already does not begin.
    let (answers, mut answer_rx) = unbounded_channel();
    answers.send(Answer::Cancel).unwrap();
    let mut began = false;
    let work = async { began = true };
    assert!(unless_cancelled(&mut answer_rx, work).await.is_err());
    assert!(!began);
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

/// The browser gives no request up by itself.
#[tokio::test(start_paused = true)]
async fn setting_encryption_up_is_given_up_when_the_server_never_answers() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let looking = std::future::ready(());
    let setting_up = super::set_up(tx, Arc::default(), std::future::pending(), looking);
    tokio::time::timeout(Duration::from_secs(3_600), setting_up)
        .await
        .expect("not answered");
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(why)))
            if why.starts_with("It is not known whether encryption was set up")
    ));
}

/// The server has the identity by then: "could not" would be wrong.
#[tokio::test(start_paused = true)]
async fn encryption_that_was_set_up_is_told_as_done_whatever_becomes_of_the_look_after_it() {
    let looks: [futures::future::LocalBoxFuture<'_, ()>; 2] = [
        Box::pin(std::future::pending()),
        Box::pin(async { panic!("a secret key") }),
    ];
    for looking in looks {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let made = std::future::ready(SetUpOutcome::Done);
        let setting_up = super::set_up(tx, Arc::default(), made, looking);
        let told = tokio::time::timeout(Duration::from_secs(3_600), setting_up).await;
        assert!(told.is_ok(), "not answered");
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done))
        ));
        assert!(rx.try_recv().is_err(), "told once");
    }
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

/// A panic inside `VerifyCmd::SetUp` emits `CrossSigningSetUp(Failed)` and
/// nudges `refresh` so `verify.setting_up` never wedges.
#[tokio::test]
async fn panicking_verify_set_up_emits_failed_and_notifies_refresh() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let refresh = Arc::new(Notify::new());
    let notified = refresh.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let making = async { panic!("synthetic verify set_up panic") };
    let looking = std::future::ready(());
    super::set_up(tx, Arc::clone(&refresh), making, looking).await;

    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(_)))
    ));
    tokio::time::timeout(Duration::from_millis(100), notified)
        .await
        .expect("refresh must be notified on verify::set_up panic");
}
