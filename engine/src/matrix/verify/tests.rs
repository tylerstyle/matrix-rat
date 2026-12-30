use std::future::{Future, pending};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::{StreamExt, pin_mut};
use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::encryption::identities::Device;
use matrix_sdk::encryption::verification::{
    SasState, VerificationRequest, VerificationRequestState,
};
use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};
use matrix_sdk::ruma::events::AnySyncMessageLikeEvent;
use matrix_sdk::ruma::events::key::verification::VerificationMethod;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::room::encrypted::RoomEncryptedEventContent;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::secret::request::{
    RequestAction, SecretName, ToDeviceSecretRequestEvent,
};
use matrix_sdk::ruma::{DeviceId, MilliSecondsSinceUnixEpoch, OwnedDeviceId, UserId};
use tokio::sync::Notify;
use tokio::sync::mpsc::unbounded_channel;

use super::{
    ANSWERED_ELSEWHERE, Answer, BackupStatus, DeviceTrust, FRESH_MS, Identity, Incoming,
    JOIN_AT_MOST_EVERY, KeyRequestWakes, Running, STORED, SasEmoji, Security, SetUpOutcome,
    TWO_AT_ONCE, Target, UTD_FRESH_MS, Verifier, VerifyCmd, VerifyStage, VerifyUpdate, WAKE_BURST,
    WAKE_EVERY, WAKE_SESSIONS, WAKE_SETTLE, addressed_to, cancel_reason, device_label,
    in_room_step, is_fresh_at, know_member, megolm_session, membership, noted,
    own_identity_verified, recovery_states, send_queued, set_up_cross_signing, signature_arrived,
    unless_cancelled, verification_states, within,
};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::outbox::ByHand;
use crate::matrix::{
    DevicesCmd, DevicesEvent, MatrixCmd, MatrixEvent, MatrixHandle, RecoveryStatus, SessionTrust,
    spawn,
};
use crate::paths::Paths;
use crate::rt::{self, JoinHandle};
use crate::time::Instant;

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

/// Creates a new account, so the test never touches the cross-signing keys of an
/// account someone else uses. Needs the server's registration token.
async fn register(homeserver: &str, name: &str, password: &str, token: &str) {
    let client = Client::builder()
        .homeserver_url(homeserver)
        .build()
        .await
        .expect("client");
    let mut request = RegisterRequest::new();
    request.username = Some(name.to_owned());
    request.password = Some(password.to_owned());
    // Only the account is needed; the devices come from the logins below.
    request.inhibit_login = true;
    let session = match client.matrix_auth().register(request.clone()).await {
        Ok(_) => return,
        Err(err) => err
            .as_uiaa_response()
            .unwrap_or_else(|| panic!("registration failed: {err}"))
            .session
            .clone(),
    };
    let mut auth = RegistrationToken::new(token.to_owned());
    auth.session = session;
    request.auth = Some(AuthData::RegistrationToken(auth));
    client
        .matrix_auth()
        .register(request)
        .await
        .expect("registration with token");
}

/// Waits for an event the check accepts, failing on errors.
pub(in crate::matrix) async fn wait_for(
    events: &mut crate::matrix::MatrixEventRx,
    what: &str,
    check: impl FnMut(&MatrixEvent) -> bool,
) {
    if !came(events, what, check).await {
        panic!("timed out waiting for {what}");
    }
}

/// As [`wait_for`], but false when it does not come in time: the caller says what
/// it saw instead.
pub(in crate::matrix) async fn came(
    events: &mut crate::matrix::MatrixEventRx,
    what: &str,
    check: impl FnMut(&MatrixEvent) -> bool,
) -> bool {
    came_within(events, what, Duration::from_secs(60), check).await
}

/// As [`came`], with a time limit of its own.
async fn came_within(
    events: &mut crate::matrix::MatrixEventRx,
    what: &str,
    limit: Duration,
    mut check: impl FnMut(&MatrixEvent) -> bool,
) -> bool {
    let wait = async {
        loop {
            let event = events.recv().await.expect("worker stopped");
            match &event {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("while waiting for {what}: {err}"),
                MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(err)) => {
                    panic!("set-up failed: {err}")
                }
                _ => {}
            }
            if check(&event) {
                return;
            }
        }
    };
    tokio::time::timeout(limit, wait).await.is_ok()
}

/// One side of a verification, driven the way the UI does: accept what comes in,
/// confirm the emoji (and remember them).
fn step(handle: &MatrixHandle, event: MatrixEvent, emoji: &mut Vec<SasEmoji>, done: &mut bool) {
    let update = match event {
        MatrixEvent::Verification(update) => update,
        MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
        _ => return,
    };
    let answer = |answer| {
        handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
            flow: update.flow,
            answer,
        }))
    };
    eprintln!(
        "flow {} with {}: {:?}",
        update.flow, update.peer, update.stage
    );
    assert!(update.own, "a verification with someone else");
    match update.stage {
        VerifyStage::Requested => answer(Answer::Accept),
        VerifyStage::Compare { emoji: shown, .. } => {
            *emoji = shown;
            answer(Answer::Match);
        }
        VerifyStage::Done => *done = true,
        VerifyStage::Cancelled { reason } => panic!("verification cancelled: {reason}"),
        _ => {}
    }
}

pub(in crate::matrix) fn trace() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
}

pub(in crate::matrix) fn homeserver() -> String {
    std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
}

/// A new account, named after `prefix` and the time. Returns name and password.
pub(in crate::matrix) async fn new_account(prefix: &str) -> (String, String) {
    let token = std::env::var("MATRIX_RAT_TEST_REGISTRATION_TOKEN")
        .unwrap_or_else(|_| "devtoken".to_owned());
    let stamp = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    // (Two programs that start together have the same time.)
    let name = format!("{prefix}{stamp}-{}", std::process::id());
    let password = format!("pw-{stamp}");
    register(&homeserver(), &name, &password, &token).await;
    (name, password)
}

/// matrix-rat workers on one new account: `a` with cross-signing set up (and
/// verified), `b` freshly logged in and unverified, and `a` aware of `b`.
struct Pair {
    /// The account's name.
    name: String,
    root: std::path::PathBuf,
    a: MatrixHandle,
    a_events: crate::matrix::MatrixEventRx,
    b: MatrixHandle,
    b_events: crate::matrix::MatrixEventRx,
}

pub(in crate::matrix) fn worker_paths(root: &std::path::Path, device: &str) -> Paths {
    let dir = root.join(device);
    let paths = Paths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        log_dir: dir.join("log"),
        runtime_dir: dir.join("run"),
        profile: device.into(),
    };
    paths.create_dirs().unwrap();
    paths
}

/// Logs a worker in and sets up cross-signing on the new account.
pub(in crate::matrix) async fn first_device(
    root: &std::path::Path,
    name: &str,
    password: &str,
) -> (MatrixHandle, crate::matrix::MatrixEventRx) {
    let (a, mut a_events) = spawn(worker_paths(root, "a"));
    a.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.to_owned(),
        password: password.to_owned().into(),
    });
    // A new account has no cross-signing until asked for it.
    wait_for(
        &mut a_events,
        "no identity on A",
        |e| matches!(e, MatrixEvent::Security(s) if s.identity == Identity::Missing),
    )
    .await;
    a.send(MatrixCmd::Verification(VerifyCmd::SetUp {
        password: Some(password.to_owned().into()),
    }));
    // The two pieces of news may come in either order.
    let (mut set_up, mut verified) = (false, false);
    wait_for(&mut a_events, "set-up and A verified", |e| {
        match e {
            MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done) => set_up = true,
            MatrixEvent::Security(s) => {
                verified = s.device == DeviceTrust::Verified && s.signing_keys;
            }
            _ => {}
        }
        set_up && verified
    })
    .await;
    (a, a_events)
}

async fn pair(prefix: &str) -> Pair {
    let (name, password) = new_account(prefix).await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (a, mut a_events) = first_device(&root, &name, &password).await;
    // Second device: unverified, with A to verify against.
    let (b, mut b_events) = spawn(worker_paths(&root, "b"));
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver(),
        username: name.clone(),
        password: password.into(),
    });
    wait_for(&mut b_events, "B unverified with A present", |e| {
        matches!(e, MatrixEvent::Security(s)
            if s.identity == Identity::Present
                && s.device == DeviceTrust::Unverified
                && s.other_devices
                && !s.signing_keys)
    })
    .await;
    // A ignores requests from devices it has not heard of yet.
    wait_for(
        &mut a_events,
        "A to learn about B",
        |e| matches!(e, MatrixEvent::Security(s) if s.devices == 2),
    )
    .await;
    Pair {
        name,
        root,
        a,
        a_events,
        b,
        b_events,
    }
}

/// Verified, with the private signing keys: B as it should end up.
fn with_keys(security: &Security) -> bool {
    security.device == DeviceTrust::Verified && security.signing_keys
}

/// Which device of a [`Pair`] presses "They match" first.
///
/// The flows start from a request, so the device that confirms second is not done
/// as it confirms: it sends its MAC and its done, and is done only on the other
/// side's done (`matrix-sdk-crypto` `inner_sas.rs:303-308`). It is on being done
/// that B, the device being verified, stores its requests for the signing keys, and
/// A answers them only once it trusts B, which it does on B's done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    /// B first; A once B says Confirmed. B then gets A's MAC and done close
    /// together, often in one sync, and sends its own done and its requests for the
    /// keys at once, side by side (the sync sends up to 20 requests at a time). A
    /// request that reaches A before B's done is refused, for good. A narrow
    /// window: it did not open in 40 runs, but nothing closes it.
    NewFirst,
    /// A first; B a moment later, as a person would, by when A's MAC has reached
    /// it. B's MAC and done are then on their way before B can be done, and A
    /// trusts B before B's requests for the keys exist: the safe order.
    OldFirst,
}

/// One side of a verification, driven the way the UI does: it accepts what comes
/// in and notes the comparison; [`Side::confirm`] presses "They match".
#[derive(Default)]
struct Side {
    /// The verification whose emoji are shown.
    compare: Option<u64>,
    emoji: Vec<SasEmoji>,
    answered: bool,
    /// Our confirmation is out, and the other side's is not in yet.
    confirmed: bool,
    done: bool,
}

impl Side {
    fn see(&mut self, name: &str, handle: &MatrixHandle, event: &MatrixEvent) {
        let update = match event {
            MatrixEvent::Verification(update) => update,
            MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => {
                panic!("{name}: {err}")
            }
            _ => return,
        };
        eprintln!(
            "{name}: flow {} with {}: {:?}",
            update.flow, update.peer, update.stage
        );
        assert!(update.own, "a verification with someone else");
        match &update.stage {
            VerifyStage::Requested => {
                handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Accept,
                }));
            }
            VerifyStage::Compare { emoji, .. } => {
                self.compare = Some(update.flow);
                self.emoji = emoji.clone();
            }
            VerifyStage::Confirmed => self.confirmed = true,
            VerifyStage::Done => self.done = true,
            VerifyStage::Cancelled { reason } => {
                panic!("{name}: verification cancelled: {reason}")
            }
            _ => {}
        }
    }

    /// Presses "They match", once the emoji are shown.
    fn confirm(&mut self, handle: &MatrixHandle) {
        if let Some(flow) = self.compare
            && !self.answered
        {
            self.answered = true;
            handle.send(MatrixCmd::Verification(VerifyCmd::Answer {
                flow,
                answer: Answer::Match,
            }));
        }
    }
}

impl Pair {
    /// Both sides answer and confirm, in `order`, until both are done. Returns the
    /// emoji both showed, and B's last status seen.
    async fn compare(&mut self, order: Order) -> (Vec<SasEmoji>, Option<Security>) {
        let (mut a, mut b) = (Side::default(), Side::default());
        // B gets signed by A and receives the private keys, without a restart. That
        // news comes once (the status is sent when it changes), and nothing holds it
        // back until this loop has seen A's Done: it is looked for from the start,
        // so it cannot go by unseen.
        let mut b_status = None;
        // When the second side presses "They match": see `Order`.
        let delay = match order {
            Order::NewFirst => Duration::ZERO,
            Order::OldFirst => Duration::from_secs(2),
        };
        let mut second_at: Option<tokio::time::Instant> = None;
        let run = async {
            while !(a.done && b.done) {
                // Once the time has come, the second side's own news drives it.
                let wake = second_at.filter(|at| *at > tokio::time::Instant::now());
                tokio::select! {
                    Some(event) = self.a_events.recv() => a.see("A", &self.a, &event),
                    Some(event) = self.b_events.recv() => {
                        if let MatrixEvent::Security(s) = &event {
                            b_status = Some(*s);
                        }
                        b.see("B", &self.b, &event);
                    }
                    () = async {
                        match wake {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => pending().await,
                        }
                    } => {}
                }
                let ((first, first_handle), (second, second_handle)) = match order {
                    Order::NewFirst => ((&mut b, &self.b), (&mut a, &self.a)),
                    Order::OldFirst => ((&mut a, &self.a), (&mut b, &self.b)),
                };
                first.confirm(first_handle);
                if first.confirmed && second_at.is_none() {
                    second_at = Some(tokio::time::Instant::now() + delay);
                }
                if second_at.is_some_and(|at| tokio::time::Instant::now() >= at) {
                    second.confirm(second_handle);
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(90), run)
            .await
            .expect("timed out during the verification");
        assert_eq!(a.emoji.len(), 7);
        assert_eq!(a.emoji, b.emoji, "both devices must show the same emoji");
        (a.emoji, b_status)
    }

    /// [`Pair::compare`], and B must end up verified with the keys passed over.
    async fn finish(&mut self, order: Order) -> Vec<SasEmoji> {
        let (emoji, b_status) = self.compare(order).await;
        if !b_status.as_ref().is_some_and(with_keys) {
            wait_for(
                &mut self.b_events,
                "B verified with the keys",
                |e| matches!(e, MatrixEvent::Security(s) if with_keys(s)),
            )
            .await;
        }
        emoji
    }

    /// After the comparison: whether B gets the keys within `window` of being
    /// verified. `last` is B's status as last seen.
    async fn b_keys_within(&mut self, mut last: Option<Security>, window: Duration) -> bool {
        loop {
            if last.as_ref().is_some_and(with_keys) {
                return true;
            }
            let verified = last.is_some_and(|s| s.device == DeviceTrust::Verified);
            let wait = if verified {
                window
            } else {
                Duration::from_secs(60)
            };
            let next = tokio::time::timeout(wait, async {
                loop {
                    match self.b_events.recv().await.expect("worker stopped") {
                        MatrixEvent::Security(s) => return s,
                        MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => {
                            panic!("B: {err}")
                        }
                        _ => {}
                    }
                }
            })
            .await;
            match next {
                Ok(status) => last = Some(status),
                Err(_) if verified => return false,
                Err(_) => panic!("B was never verified"),
            }
        }
    }

    async fn shut_down(self) {
        for (handle, mut events) in [(self.a, self.a_events), (self.b, self.b_events)] {
            handle.send(MatrixCmd::Shutdown);
            while events.recv().await.is_some() {}
        }
        let _ = std::fs::remove_dir_all(self.root);
    }
}

/// The next verification update, skipping other news.
async fn next_update(events: &mut crate::matrix::MatrixEventRx, what: &str) -> VerifyUpdate {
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

/// Two devices of one new account: the first sets up cross-signing, the second asks
/// it for verification, both confirm the emoji, and the second ends up verified,
/// with the signing keys passed over. Start the homeserver with
/// `scripts/dev-homeserver.sh`; then
/// `cargo test verify::tests -- --ignored --nocapture --test-threads=1`.
/// `MATRIX_RAT_TEST_HOMESERVER` and `MATRIX_RAT_TEST_REGISTRATION_TOKEN` override the
/// defaults `http://127.0.0.1:6167` and `devtoken`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn two_devices_verify_each_other() {
    trace();
    let mut pair = pair("ratverify").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    pair.finish(Order::OldFirst).await;
    pair.shut_down().await;
}

/// From the list of sessions: the verified device asks one particular session of the
/// account, the two compare emoji, and that session ends up verified (and is shown
/// so in the list). Both sessions are logged out at the end.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_chosen_session_is_verified() {
    use crate::matrix::{DevicesCmd, DevicesEvent, SessionTrust};
    trace();
    let mut pair = pair("ratchosen").await;
    pair.a.send(MatrixCmd::Devices(DevicesCmd::Watch(Some(1))));
    let mut other = None;
    wait_for(&mut pair.a_events, "the other session in the list", |e| {
        if let MatrixEvent::Devices(DevicesEvent::List { list: Ok(list), .. }) = e {
            other = list
                .sessions
                .iter()
                .find(|s| !s.current && s.trust == SessionTrust::Unverified)
                .map(|s| s.device_id.clone());
        }
        other.is_some()
    })
    .await;
    pair.a
        .send(MatrixCmd::Verification(VerifyCmd::RequestDevice {
            device_id: other.unwrap(),
        }));
    pair.finish(Order::OldFirst).await;
    // Asked afresh (the updates so far went by during the verification).
    pair.a.send(MatrixCmd::Devices(DevicesCmd::Watch(Some(1))));
    wait_for(&mut pair.a_events, "both sessions verified", |e| {
        matches!(e, MatrixEvent::Devices(DevicesEvent::List { list: Ok(list), .. })
            if list.sessions.len() == 2
                && list.sessions.iter().all(|s| s.trust == SessionTrust::Verified))
    })
    .await;
    for (handle, mut events) in [(pair.a, pair.a_events), (pair.b, pair.b_events)] {
        handle.send(MatrixCmd::Logout);
        wait_for(&mut events, "the logout", |e| {
            matches!(e, MatrixEvent::NeedLogin { .. })
        })
        .await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
    }
    let _ = std::fs::remove_dir_all(pair.root);
}

/// "Ask again" against the real SDK: the first request is withdrawn before the
/// second is made (otherwise the SDK cancels both), the other device sees the first
/// one cancelled and the second one arrive, and the second one works.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn asking_again_works() {
    trace();
    let mut pair = pair("ratretry").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    let b_flow = next_update(&mut pair.b_events, "B").await;
    assert_eq!(b_flow.stage, VerifyStage::Waiting);
    let first = next_update(&mut pair.a_events, "A").await;
    assert_eq!(first.stage, VerifyStage::Requested);
    // A leaves it unanswered; B asks again.
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Answer {
        flow: b_flow.flow,
        answer: Answer::Retry,
    }));
    let gone = next_update(&mut pair.a_events, "A").await;
    assert_eq!(gone.flow, first.flow);
    assert!(
        matches!(&gone.stage, VerifyStage::Cancelled { reason } if reason.contains("other side")),
        "{gone:?}"
    );
    let second = next_update(&mut pair.a_events, "A").await;
    assert!(second.flow > first.flow);
    assert_eq!(second.stage, VerifyStage::Requested);
    pair.a.send(MatrixCmd::Verification(VerifyCmd::Answer {
        flow: second.flow,
        answer: Answer::Accept,
    }));
    // From here on as usual; B must never see its request cancelled.
    pair.finish(Order::OldFirst).await;
    pair.shut_down().await;
}

/// The order with the window, new device first, between two matrix-rat devices
/// (see `Order::NewFirst`). It cannot be made to hit: B gets the keys all the same,
/// nearly always. When it hits, B stays verified without them; a few seconds tell
/// (the app's `KEYS_GRACE` is for people, not for this), and verifying again fixes
/// it. The test says which case it was, and never fails for the race itself.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn new_device_first_ends_with_the_keys() {
    trace();
    let mut pair = pair("ratnewfirst").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    let (_, b_status) = pair.compare(Order::NewFirst).await;
    if pair.b_keys_within(b_status, Duration::from_secs(8)).await {
        eprintln!("new device first: B got the signing keys (the race did not hit)");
    } else {
        eprintln!(
            "new device first: B is verified without the signing keys (the race hit); \
             verifying again"
        );
        pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
        pair.finish(Order::OldFirst).await;
    }
    pair.shut_down().await;
}

/// A plain SDK client (A) that has the account's signing keys, and a matrix-rat worker
/// (B), on one new account.
struct Beside {
    root: std::path::PathBuf,
    a: Client,
    a_sync: JoinHandle<()>,
    /// A's recovery key, if it set up recovery.
    recovery_key: Option<String>,
    b: MatrixHandle,
    b_events: crate::matrix::MatrixEventRx,
    /// What B said last about how it stands.
    b_status: Security,
    /// What B said last of a verification.
    b_stage: Option<VerifyStage>,
}

impl Beside {
    /// A sets up cross-signing (and recovery, if asked), and B logs in after it, and
    /// after `before_b`, which gets the name and the password of the account.
    async fn new<F: Future<Output = ()>>(
        prefix: &str,
        recovery: bool,
        before_b: impl FnOnce(String, String) -> F,
    ) -> Self {
        let (name, password) = new_account(prefix).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (a, a_sync) = plain_login(&name, &password).await;
        let recovery_key = if recovery {
            let enabled = a.encryption().recovery().enable().await;
            Some(enabled.expect("recovery on A"))
        } else {
            None
        };
        before_b(name.clone(), password.clone()).await;
        let (b, b_events) = spawn(worker_paths(&root, "b"));
        b.send(MatrixCmd::LoginPassword {
            homeserver: homeserver(),
            username: name,
            password: password.into(),
        });
        let mut beside = Self {
            root,
            a,
            a_sync,
            recovery_key,
            b,
            b_events,
            b_status: Security::default(),
            b_stage: None,
        };
        beside
            .stands("unverified with A present", |s| {
                s.identity == Identity::Present
                    && s.device == DeviceTrust::Unverified
                    && s.other_devices
            })
            .await;
        beside
    }

    /// Waits for an event of B's that the check accepts, and notes how B stands, and how
    /// its verification.
    async fn wait(&mut self, what: &str, mut check: impl FnMut(&MatrixEvent, &Security) -> bool) {
        // Changed keys do not end a waiting sync request on Continuwuity 26.11, and its
        // answer comes only once the 30 seconds of the next one are over as well: B may
        // learn of a signature a whole minute later.
        let limit = Duration::from_secs(100);
        let (status, stage) = (&mut self.b_status, &mut self.b_stage);
        let came = came_within(&mut self.b_events, what, limit, |event| {
            match event {
                MatrixEvent::Security(now) => *status = *now,
                MatrixEvent::Verification(update) => *stage = Some(update.stage.clone()),
                _ => {}
            }
            check(event, status)
        })
        .await;
        assert!(came, "B: timed out waiting for {what}: {:?}", self.b_status);
    }

    /// Waits until B stands as the check wants it.
    async fn stands(&mut self, what: &str, check: impl Fn(&Security) -> bool) {
        if !check(&self.b_status) {
            self.wait(what, |_, status| check(status)).await;
        }
    }

    /// This session in B's list of them, and whether B knows the identity behind the
    /// signatures in it for sure.
    fn listed(event: &MatrixEvent) -> Option<(crate::matrix::Session, bool)> {
        match event {
            MatrixEvent::Devices(DevicesEvent::List { list: Ok(list), .. }) => {
                let own = list.sessions.iter().find(|session| session.current)?;
                Some((own.clone(), list.vouched))
            }
            _ => None,
        }
    }

    fn list_sessions(&self, watch: Option<u64>) {
        self.b.send(MatrixCmd::Devices(DevicesCmd::Watch(watch)));
    }

    /// B's device as `client`, another one of the account, knows it, once it does.
    async fn known_to(&mut self, client: &Client) -> Device {
        self.list_sessions(Some(1));
        let mut listed = None;
        self.wait("its sessions", |event, _| {
            listed = Self::listed(event);
            listed.is_some()
        })
        .await;
        self.list_sessions(None);
        let (own, _) = listed.expect("just seen");
        assert_eq!(own.trust, SessionTrust::Unverified);
        let user_id = client.user_id().unwrap();
        let device_id = OwnedDeviceId::from(own.device_id);
        let encryption = client.encryption();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                // Its sync may tell of B's keys much later.
                crate::matrix::direct::identity_now(client, user_id)
                    .await
                    .unwrap();
                let device = encryption.get_device(user_id, &device_id).await;
                if let Some(device) = device.unwrap() {
                    return device;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
        .await
        .expect("B's keys never came")
    }

    /// A signs B's device by hand (`Device::verify`): the two compare nothing, and A
    /// sends no keys. Returns once B has the signature, as its list of sessions says:
    /// whether it knows the identity that made it for sure.
    async fn signed_by_a(&mut self) -> bool {
        let a = self.a.clone();
        let device = self.known_to(&a).await;
        self.list_sessions(Some(2));
        device.verify().await.expect("A signs B");
        let mut vouched = None;
        self.wait("the signature of A", |event, _| {
            vouched = Self::listed(event)
                .filter(|(own, _)| own.trust == SessionTrust::Verified)
                .map(|(_, vouched)| vouched);
            vouched.is_some()
        })
        .await;
        self.list_sessions(None);
        vouched.expect("just seen")
    }

    /// B asks for a verification with `ask`, `other` answers it, and both say that they
    /// match. Until B says so, nothing changes in how it stands. `other` confirms first,
    /// the safe order (`Order::OldFirst`): if B's confirmation reaches it while its own is
    /// on the way, its done can overtake that, and B then verifies nothing.
    ///
    /// Returns what B says then: that it is verified, or that `other` has not signed it.
    async fn compared_with(&mut self, other: &Client, ask: VerifyCmd) -> VerifyStage {
        let confirmed = Arc::new(Notify::new());
        let answering = tokio::spawn(answer_one_request(other.clone(), confirmed.clone()));
        self.b.send(MatrixCmd::Verification(ask));
        let before = self.b_status.device;
        let run = async {
            let mut answered = false;
            // News of a verification before this one may still come.
            let mut flow = None;
            loop {
                let update = match self.b_events.recv().await.expect("worker stopped") {
                    MatrixEvent::Security(now) => {
                        assert!(answered || now.device == before, "too early: {now:?}");
                        self.b_status = now;
                        continue;
                    }
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Verification(update) => update,
                    _ => continue,
                };
                eprintln!("B: flow {} {:?}", update.flow, update.stage);
                if update.stage == VerifyStage::Waiting {
                    flow = Some(update.flow);
                }
                if flow != Some(update.flow) {
                    continue;
                }
                // It is this device that is verified (again).
                assert!(update.own && update.this_device, "{update:?}");
                self.b_stage = Some(update.stage.clone());
                match update.stage {
                    VerifyStage::Compare { .. } => {
                        confirmed.notified().await;
                        // B has the other side's confirmation by then.
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        answered = true;
                        self.b.send(MatrixCmd::Verification(VerifyCmd::Answer {
                            flow: update.flow,
                            answer: Answer::Match,
                        }));
                    }
                    VerifyStage::Done | VerifyStage::Unsigned => return update.stage,
                    VerifyStage::Unconfirmed => panic!("it verified nothing"),
                    VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
                    _ => {}
                }
            }
        };
        let said = tokio::time::timeout(Duration::from_secs(90), run)
            .await
            .expect("timed out during the verification");
        tokio::time::timeout(Duration::from_secs(10), answering)
            .await
            .expect("the other device did not finish")
            .expect("the other device failed");
        said
    }

    /// The way out with another device: B asks A for a verification, and gets the
    /// signing keys.
    async fn verified_by_a(&mut self) {
        let a = self.a.clone();
        let said = self.compared_with(&a, VerifyCmd::Request).await;
        assert_eq!(said, VerifyStage::Done);
        self.stands("the signing keys", with_keys).await;
    }

    /// The way out with the recovery key: it brings the signing keys and the backup key.
    async fn recovered(&mut self) {
        let key = self.recovery_key.take().expect("a recovery key");
        self.stands("that it needs the recovery key", |s| {
            s.recovery == RecoveryStatus::NeedsKey
        })
        .await;
        self.b.send(MatrixCmd::Recover { key: key.into() });
        let mut recovered = false;
        self.wait("the signing keys and the backup", |event, status| {
            match event {
                MatrixEvent::RecoverResult(Ok(_)) => recovered = true,
                MatrixEvent::RecoverResult(Err(err)) => panic!("recovery failed: {err}"),
                _ => {}
            }
            recovered && with_keys(status) && status.backup == BackupStatus::Enabled
        })
        .await;
    }

    async fn shut_down(mut self) {
        self.b.send(MatrixCmd::Shutdown);
        while self.b_events.recv().await.is_some() {}
        self.a_sync.abort();
        let _ = std::fs::remove_dir_all(self.root);
    }
}

/// B, signed by hand from A: it has the signature, and stays unverified, because it never
/// compared the identity that made it with anything.
async fn signed_by_hand(prefix: &str, recovery: bool) -> Beside {
    let mut beside = Beside::new(prefix, recovery, |_, _| async {}).await;
    assert!(!beside.signed_by_a().await, "B knows the identity for sure");
    assert_eq!(beside.b_status.device, DeviceTrust::Unverified);
    assert!(!beside.b_status.signing_keys, "{:?}", beside.b_status);
    beside
}

/// A device that was only signed by hand is verified by a comparison, as any other.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn signed_by_hand_is_unverified_until_it_compared() {
    trace();
    let mut beside = signed_by_hand("ratbyhand", false).await;
    beside.verified_by_a().await;
    beside.shut_down().await;
}

/// The same with the recovery key.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn signed_by_hand_is_unverified_until_it_recovered() {
    trace();
    let mut beside = signed_by_hand("ratbyhandkey", true).await;
    beside.recovered().await;
    beside.shut_down().await;
}

/// B, verified without the signing keys: the state the race leaves, but every time. B
/// compares with a third device (C), which knows the account's identity for sure and has
/// none of the signing keys: so it cannot sign B, which says that it is not verified yet. A
/// gets B's requests for the keys and refuses, for good, since it does not trust B yet. Only
/// then A signs B, by hand, and sends no keys with that: B says by itself that it is verified.
async fn unkeyed(prefix: &str, recovery: bool) -> Beside {
    let mut third = None;
    let mut beside = Beside::new(prefix, recovery, |name, password| {
        let third = &mut third;
        async move {
            let c = another_login(&name, &password).await;
            let user_id = c.user_id().unwrap();
            let identity = crate::matrix::direct::identity_now(&c, user_id)
                .await
                .unwrap();
            let identity = identity.expect("the identity on C");
            identity.verify().await.expect("C trusts the identity");
            let status = c.encryption().cross_signing_status().await.unwrap();
            assert!(!status.has_self_signing && !status.has_user_signing);
            let c_sync = syncing(&c);
            *third = Some((c, c_sync));
        }
    })
    .await;
    let (c, c_sync) = third.expect("C");
    // The SDK has answered a request, or not, by when the handler for it runs.
    let (tx, mut asked) = unbounded_channel();
    beside
        .a
        .add_event_handler(move |ev: ToDeviceSecretRequestEvent| {
            let tx = tx.clone();
            async move {
                if let RequestAction::Request(wanted) = ev.content.action {
                    let _ = tx.send(wanted.name);
                }
            }
        });
    // C can only answer a device that it knows. (It is not signed itself, so a request
    // to all the verified devices would not reach it.)
    beside.known_to(&c).await;
    let device_id = c.device_id().unwrap().to_string();
    let said = beside
        .compared_with(&c, VerifyCmd::RequestDevice { device_id })
        .await;
    assert_eq!(said, VerifyStage::Unsigned);
    assert_eq!(beside.b_status.device, DeviceTrust::Unverified);
    c_sync.abort();
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut open = vec![
            SecretName::CrossSigningMasterKey,
            SecretName::CrossSigningSelfSigningKey,
            SecretName::CrossSigningUserSigningKey,
            SecretName::RecoveryKey,
        ];
        while !open.is_empty() {
            let name = asked.recv().await.expect("A stopped");
            open.retain(|wanted| *wanted != name);
        }
    })
    .await
    .expect("B never asked A for the keys");
    assert!(beside.signed_by_a().await, "B knows the identity");
    beside
        .stands("that it is verified", |s| s.device == DeviceTrust::Verified)
        .await;
    if beside.b_stage != Some(VerifyStage::Done) {
        beside
            .wait("the end of its verification", |event, _| {
                matches!(event, MatrixEvent::Verification(update)
                    if update.stage == VerifyStage::Done)
            })
            .await;
    }
    let status = &beside.b_status;
    assert!(crate::verify::keys_missing(status), "{status:?}");
    beside
}

/// B, verified without the signing keys, asks for a verification again, and gets them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn verified_without_keys_verify_again() {
    trace();
    let mut beside = unkeyed("ratagain", false).await;
    beside.verified_by_a().await;
    beside.shut_down().await;
}

/// The same with the recovery key.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn verified_without_keys_recovery_key() {
    trace();
    let mut beside = unkeyed("ratrecover", true).await;
    beside.recovered().await;
    beside.shut_down().await;
}

/// The other device as a plain SDK client (like Element would be): answers one
/// verification request and confirms the emoji. Notifies `confirmed` once its
/// confirmation is out.
async fn answer_one_request(client: Client, confirmed: Arc<Notify>) {
    let (tx, mut rx) = unbounded_channel();
    client.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
        let tx = tx.clone();
        async move {
            let _ = tx.send((ev.sender, ev.content.transaction_id.to_string()));
        }
    });
    let (user_id, flow_id) = rx.recv().await.expect("a request");
    let request = client
        .encryption()
        .get_verification_request(&user_id, &flow_id)
        .await
        .expect("known request");
    let changes = request.changes();
    pin_mut!(changes);
    request.accept().await.expect("accept");
    let sas = loop {
        if let VerificationRequestState::Transitioned { verification } = request.state()
            && let Some(sas) = verification.sas()
        {
            break sas;
        }
        changes.next().await.expect("request changes");
    };
    let sas_changes = sas.changes();
    pin_mut!(sas_changes);
    sas.accept().await.expect("accept the comparison");
    let mut answered = false;
    loop {
        match sas.state() {
            SasState::KeysExchanged { .. } if !answered => {
                sas.confirm().await.expect("confirm");
                answered = true;
                confirmed.notify_one();
            }
            SasState::Done { .. } => return,
            SasState::Cancelled(info) => panic!("cancelled: {}", info.reason()),
            _ => {}
        }
        sas_changes.next().await.expect("comparison changes");
    }
}

/// Encrypted history written before this device existed becomes readable once it is
/// verified: the other device sends the backup key, and the timeline decrypts the
/// old message by itself. The first device is a plain SDK client, because only it
/// can create the key backup that matrix-rat cannot set up yet. Same setup and
/// variables as `two_devices_verify_each_other`;
/// `cargo test history_unlocks -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn history_unlocks_after_verification() {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use crate::model::MsgKind;

    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let token = std::env::var("MATRIX_RAT_TEST_REGISTRATION_TOKEN")
        .unwrap_or_else(|_| "devtoken".to_owned());
    let stamp = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let name = format!("rathistory{stamp}");
    let password = format!("pw-{stamp}");
    register(&homeserver, &name, &password, &token).await;

    // Device A: cross-signing, recovery with a key backup, one encrypted message.
    let a = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .expect("client A");
    a.matrix_auth()
        .login_username(&name, &password)
        .send()
        .await
        .expect("login A");
    a.sync_once(SyncSettings::default()).await.expect("sync A");
    assert_eq!(
        set_up_cross_signing(&a, Some(password.clone().into())).await,
        SetUpOutcome::Done
    );
    a.encryption()
        .recovery()
        .enable()
        .await
        .expect("recovery on A");
    let mut create = CreateRoom::new();
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = a.create_room(create).await.expect("room");
    let secret = format!("written before B existed {stamp}");
    room.send(RoomMessageEventContent::text_plain(&secret))
        .await
        .expect("send");
    a.encryption()
        .backups()
        .wait_for_steady_state()
        .await
        .expect("room key backed up");
    let syncing = tokio::spawn({
        let a = a.clone();
        async move { a.sync(SyncSettings::default()).await }
    });
    // A confirms first, B a moment later: the safe order, `Order::OldFirst`.
    let a_confirmed = Arc::new(Notify::new());
    let answering = tokio::spawn(answer_one_request(a.clone(), a_confirmed.clone()));

    // Device B: matrix-rat. The message is there but cannot be read.
    let root = std::env::temp_dir().join(format!("matrix-rat-history-{stamp}"));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "b".into(),
    };
    paths.create_dirs().unwrap();
    let (b, mut events) = spawn(paths);
    b.send(MatrixCmd::LoginPassword {
        homeserver: homeserver.clone(),
        username: name.clone(),
        password: password.clone().into(),
    });
    let room_id = room.room_id().to_string();
    let mut opened = false;
    let mut locked = false;
    let mut ready = false;
    wait_for(&mut events, "B to see the locked message", |e| {
        match e {
            MatrixEvent::Rooms(rooms) if !opened && rooms.iter().any(|r| r.id == room_id) => {
                opened = true;
                b.send(MatrixCmd::OpenRoom {
                    room_id: room_id.clone(),
                    generation: 1,
                });
            }
            MatrixEvent::Timeline { messages, .. } => {
                locked |= messages.iter().any(|m| m.kind == MsgKind::Undecryptable);
            }
            MatrixEvent::Security(s) => ready = s.other_devices,
            _ => {}
        }
        locked && ready
    })
    .await;
    // A must have heard of B before B asks.
    let wait_for_a = async {
        let user_id = a.user_id().unwrap().to_owned();
        while a
            .encryption()
            .get_user_devices(&user_id)
            .await
            .unwrap()
            .devices()
            .count()
            < 2
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), wait_for_a)
        .await
        .expect("A never saw B");

    b.send(MatrixCmd::Verification(VerifyCmd::Request));
    let (mut emoji, mut done) = (Vec::new(), false);
    let run = async {
        while !done {
            let event = events.recv().await.expect("worker stopped");
            if matches!(&event, MatrixEvent::Verification(update)
                if matches!(update.stage, VerifyStage::Compare { .. }))
            {
                a_confirmed.notified().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            step(&b, event, &mut emoji, &mut done);
        }
    };
    tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("timed out during the verification");
    tokio::time::timeout(Duration::from_secs(10), answering)
        .await
        .expect("A did not finish")
        .expect("A failed");

    // No restart: the backup key arrives, and the old message decrypts.
    let (mut verified, mut backup, mut readable) = (false, false, false);
    wait_for(
        &mut events,
        "B verified, with backup, reading history",
        |e| {
            match e {
                MatrixEvent::Security(s) => {
                    verified = s.device == DeviceTrust::Verified;
                    backup = s.backup == BackupStatus::Enabled;
                }
                MatrixEvent::Timeline { messages, .. } => {
                    readable = messages
                        .iter()
                        .any(|m| m.body == secret && m.kind != MsgKind::Undecryptable);
                }
                _ => {}
            }
            verified && backup && readable
        },
    )
    .await;

    b.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    syncing.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// A plain SDK client (like Element) on a new account, with cross-signing, syncing
/// in the background.
async fn plain_client(prefix: &str) -> (Client, JoinHandle<()>) {
    let (name, password) = new_account(prefix).await;
    plain_login(&name, &password).await
}

/// A plain SDK client logged in to the account, which it sets up cross-signing for,
/// syncing in the background.
pub(in crate::matrix) async fn plain_login(name: &str, password: &str) -> (Client, JoinHandle<()>) {
    let client = another_login(name, password).await;
    assert_eq!(
        set_up_cross_signing(&client, Some(password.to_owned().into())).await,
        SetUpOutcome::Done
    );
    let syncing = syncing(&client);
    (client, syncing)
}

fn syncing(client: &Client) -> JoinHandle<()> {
    let client = client.clone();
    tokio::spawn(async move {
        let _ = client.sync(SyncSettings::default()).await;
    })
}

/// A plain SDK client logged in to the account, and no more than that: it has synced once.
pub(in crate::matrix) async fn another_login(name: &str, password: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .expect("client");
    client
        .matrix_auth()
        .login_username(name, password)
        .send()
        .await
        .expect("login");
    client
        .sync_once(SyncSettings::default())
        .await
        .expect("sync");
    client
}

/// An encrypted direct chat from `client` with `user`.
async fn direct_chat(client: &Client, user: &UserId) -> String {
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    let mut create = CreateRoom::new();
    create.invite = vec![user.to_owned()];
    create.is_direct = true;
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = client.create_room(create).await.expect("room");
    room.room_id().to_string()
}

/// Asks `user` for verification (in the direct chat), as Element would.
async fn request_user(client: &Client, user: &UserId) -> VerificationRequest {
    let identity = loop {
        if let Some(identity) = crate::matrix::direct::identity_now(client, user)
            .await
            .expect("keys")
        {
            break identity;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    identity
        .request_verification_with_methods(vec![VerificationMethod::SasV1])
        .await
        .expect("request")
}

/// The asking side, as Element plays it: begins the comparison once the other side
/// is ready, and confirms the emoji.
async fn run_requester(request: VerificationRequest) {
    run_requester_after(request, None).await;
}

/// The same, but it confirms the emoji only once `go` is notified, if given.
async fn run_requester_after(request: VerificationRequest, go: Option<Arc<Notify>>) {
    let changes = request.changes();
    pin_mut!(changes);
    let sas = loop {
        match request.state() {
            VerificationRequestState::Ready { .. } => {
                break request.start_sas().await.expect("start").expect("sas");
            }
            VerificationRequestState::Cancelled(info) => panic!("cancelled: {}", info.reason()),
            _ => {}
        }
        changes.next().await.expect("request changes");
    };
    let sas_changes = sas.changes();
    pin_mut!(sas_changes);
    loop {
        match sas.state() {
            SasState::KeysExchanged { .. } => {
                if let Some(go) = &go {
                    go.notified().await;
                }
                sas.confirm().await.expect("confirm");
            }
            SasState::Done { .. } => return,
            SasState::Cancelled(info) => panic!("cancelled: {}", info.reason()),
            _ => {}
        }
        sas_changes.next().await.expect("comparison changes");
    }
}

/// The worker `u` accepts the invitations to these rooms.
pub(in crate::matrix) async fn accept_invitations(
    u: &MatrixHandle,
    u_events: &mut crate::matrix::MatrixEventRx,
    rooms: &std::collections::HashSet<String>,
) {
    use std::collections::HashSet;

    use crate::matrix::RoomCategory;

    let mut asked = HashSet::new();
    let mut joined = HashSet::new();
    wait_for(u_events, "the invited one in the rooms", |e| {
        if let MatrixEvent::Rooms(listed) = e {
            for room in listed.iter().filter(|r| rooms.contains(&r.id)) {
                if room.category == RoomCategory::Invite {
                    if asked.insert(room.id.clone()) {
                        u.send(MatrixCmd::Join {
                            room_id: room.id.clone(),
                        });
                    }
                } else {
                    joined.insert(room.id.clone());
                }
            }
        }
        joined.len() == rooms.len()
    })
    .await;
}

/// `v` asks the worker of `u_id` for verification, until the worker has seen it: it
/// may not know V's device yet and then ignores the request. Returns the request and
/// the worker's number for it.
async fn ask_worker(
    v: &Client,
    u_id: &UserId,
    u_events: &mut crate::matrix::MatrixEventRx,
) -> (VerificationRequest, u64) {
    for _ in 0..4 {
        let request = request_user(v, u_id).await;
        let seen = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match u_events.recv().await.expect("worker stopped") {
                    MatrixEvent::Verification(update) => return update,
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await;
        match seen {
            Ok(update) => {
                assert_eq!(update.stage, VerifyStage::Requested);
                assert!(!update.own);
                assert_eq!(update.peer, v.user_id().unwrap().as_str());
                return (request, update.flow);
            }
            Err(_) => {
                let _ = request.cancel().await;
            }
        }
    }
    panic!("U never saw V's request");
}

/// The worker `u` and the plain client `v` verify each other, in a direct chat made
/// for it: afterwards the account of `u` trusts what `v` sends.
pub(in crate::matrix) async fn verify_each_other(
    u: &MatrixHandle,
    u_events: &mut crate::matrix::MatrixEventRx,
    u_id: &UserId,
    v: &Client,
) {
    let chat = direct_chat(v, u_id).await;
    accept_invitations(u, u_events, &[chat].into()).await;
    let (request, flow) = ask_worker(v, u_id, u_events).await;
    let answer = |answer| {
        u.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };
    answer(Answer::Accept);
    let requester = tokio::spawn(run_requester(request));
    loop {
        match next_update(u_events, "U").await.stage {
            VerifyStage::Compare { .. } => answer(Answer::Match),
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    requester.await.expect("V failed");
}

/// Once a verification of another person is shown as done, our signature on their
/// identity is on the server: whoever quits then keeps it. We confirm first here, so
/// that the other side's confirmation ends it: it comes with the sync of the rooms,
/// and the SDK would send the signature with the next round of the one for the
/// encryption, up to half a minute later.
/// `cargo test a_finished_verification -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_finished_verification_of_a_person_is_on_the_server() {
    let (name, password) = new_account("ratsigner").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (u, mut u_events) = first_device(&root, &name, &password).await;
    let (v, v_sync) = plain_client("ratsignee").await;
    let v_id = v.user_id().unwrap().to_owned();
    let u_id = UserId::parse(format!("@{name}:{}", v_id.server_name())).unwrap();
    let chat = direct_chat(&v, &u_id).await;
    accept_invitations(&u, &mut u_events, &[chat].into()).await;

    // Another device of ours, to see what the server has: it shows our signatures on
    // other people to us only.
    let witness = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .unwrap();
    witness
        .matrix_auth()
        .login_username(&name, &password)
        .send()
        .await
        .unwrap();
    let signed = async || {
        crate::matrix::direct::identity_now(&witness, &v_id)
            .await
            .unwrap()
            .expect("V has an identity")
            .master_key()
            .signatures()
            .get(&u_id)
            .is_some()
    };

    let (request, flow) = ask_worker(&v, &u_id, &mut u_events).await;
    let answer = |answer| {
        u.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };
    answer(Answer::Accept);
    let go = Arc::new(Notify::new());
    let requester = tokio::spawn(run_requester_after(request, Some(go.clone())));
    loop {
        match next_update(&mut u_events, "U").await.stage {
            VerifyStage::Compare { .. } => answer(Answer::Match),
            VerifyStage::Confirmed => {
                assert!(!signed().await, "signed before the other side confirmed");
                go.notify_one();
            }
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => {
                panic!("cancelled: {reason}")
            }
            _ => {}
        }
    }
    let done = crate::time::Instant::now();
    let at_once = signed().await;
    let mut there = at_once;
    while !there && done.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        there = signed().await;
    }
    assert!(
        at_once,
        "shown as done, but the server had no signature yet (there after a while: {there}, {:?})",
        done.elapsed()
    );
    requester.await.expect("V failed");
    u.send(MatrixCmd::Shutdown);
    while u_events.recv().await.is_some() {}
    v_sync.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// The other side says it is done while the emoji are still being compared: that
/// verifies nobody, and the comparison goes on. Once both have confirmed, it is over.
/// `cargo test a_done_before_the_comparison -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_done_before_the_comparison_is_over_verifies_nobody() {
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::ruma::events::key::verification::done::KeyVerificationDoneEventContent;
    use matrix_sdk::ruma::events::relation::Reference;

    let (name, password) = new_account("rathasty").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (u, mut u_events) = first_device(&root, &name, &password).await;
    let (v, v_sync) = plain_client("rathastyv").await;
    let u_id = UserId::parse(format!("@{name}:{}", v.user_id().unwrap().server_name())).unwrap();
    let chat = direct_chat(&v, &u_id).await;
    let room = v.get_room(&RoomId::parse(&chat).unwrap()).unwrap();
    accept_invitations(&u, &mut u_events, &[chat].into()).await;

    let (request, flow) = ask_worker(&v, &u_id, &mut u_events).await;
    let asked = matrix_sdk::ruma::EventId::parse(request.flow_id()).unwrap();
    let answer = |answer| {
        u.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };
    answer(Answer::Accept);
    let go = Arc::new(Notify::new());
    let requester = tokio::spawn(run_requester_after(request, Some(go.clone())));
    loop {
        match next_update(&mut u_events, "U").await.stage {
            VerifyStage::Compare { .. } => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    room.send(KeyVerificationDoneEventContent::new(Reference::new(asked)))
        .await
        .unwrap();
    let hasty = tokio::time::timeout(
        Duration::from_secs(5),
        next_update(&mut u_events, "U after the early done"),
    )
    .await;
    assert!(hasty.is_err(), "{:?}", hasty.map(|update| update.stage));

    answer(Answer::Match);
    loop {
        match next_update(&mut u_events, "U").await.stage {
            VerifyStage::Confirmed => go.notify_one(),
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    requester.await.expect("V failed");
    u.send(MatrixCmd::Shutdown);
    while u_events.recv().await.is_some() {}
    v_sync.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// Other people verify a matrix-rat user in a direct chat: the request names us and
/// is accepted; a second person asking meanwhile is declined (not left waiting);
/// the comparison ends with each side trusting the other.
/// `cargo test other_people -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn other_people_verify_in_a_direct_chat() {
    use std::collections::HashSet;

    trace();
    let (name, password) = new_account("ratpeer").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (u, mut u_events) = first_device(&root, &name, &password).await;
    let (v, v_sync) = plain_client("ratpeerv").await;
    let (w, w_sync) = plain_client("ratpeerw").await;
    let server = v.user_id().unwrap().server_name().to_owned();
    let u_id = UserId::parse(format!("@{name}:{server}")).unwrap();
    let chats: HashSet<String> =
        [direct_chat(&v, &u_id).await, direct_chat(&w, &u_id).await].into();

    // matrix-rat accepts both invitations.
    accept_invitations(&u, &mut u_events, &chats).await;

    // V asks.
    let (v_request, u_flow) = ask_worker(&v, &u_id, &mut u_events).await;

    // W asks meanwhile: U is busy and says no, rather than leave W waiting. (Again
    // U may not know W's device at first.)
    let mut declined = false;
    for _ in 0..4 {
        let w_request = request_user(&w, &u_id).await;
        let w_changes = w_request.changes();
        pin_mut!(w_changes);
        let cancelled = tokio::time::timeout(Duration::from_secs(10), async {
            while !w_request.is_cancelled() {
                w_changes.next().await;
            }
        })
        .await;
        if cancelled.is_ok() {
            declined = true;
            break;
        }
        let _ = w_request.cancel().await;
    }
    assert!(declined, "W's request was not declined");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match u_events.recv().await.expect("worker stopped") {
                MatrixEvent::ActionFailed(text) if text.starts_with("Declined") => return,
                MatrixEvent::Verification(update) => panic!("unexpected: {update:?}"),
                _ => {}
            }
        }
    })
    .await
    .expect("U did not say it declined");

    // U accepts V; V begins the comparison; both confirm.
    u.send(MatrixCmd::Verification(VerifyCmd::Answer {
        flow: u_flow,
        answer: Answer::Accept,
    }));
    let requester = tokio::spawn(run_requester(v_request));
    let began = crate::time::Instant::now();
    let run = async {
        loop {
            let update = next_update(&mut u_events, "U").await;
            assert_eq!(update.flow, u_flow);
            assert!(!update.own);
            match update.stage {
                VerifyStage::Compare { .. } => {
                    u.send(MatrixCmd::Verification(VerifyCmd::Answer {
                        flow: u_flow,
                        answer: Answer::Match,
                    }));
                }
                VerifyStage::Done => return,
                VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
                _ => {}
            }
        }
    };
    // Each step is answered at once (it takes two or three seconds here). An answer
    // that waits for the encryption sync's poll takes 30 seconds: see `send_queued`.
    tokio::time::timeout(Duration::from_secs(15), run)
        .await
        .expect("the verification took too long: are queued answers sent at once?");
    eprintln!("U done after {:?}", began.elapsed());
    tokio::time::timeout(Duration::from_secs(10), requester)
        .await
        .expect("V did not finish")
        .expect("V failed");
    eprintln!("V done after {:?}", began.elapsed());
    // V signed U's identity; it shows once V fetches it back from the server.
    let trusted = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let identity = crate::matrix::direct::identity_now(&v, &u_id).await;
            if identity.ok().flatten().is_some_and(|i| i.is_verified()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await;
    assert!(trusted.is_ok(), "V does not trust U after the verification");

    u.send(MatrixCmd::Shutdown);
    while u_events.recv().await.is_some() {}
    v_sync.abort();
    w_sync.abort();
    let _ = std::fs::remove_dir_all(root);
}

/// `v` asks the account of the pair for verification, until both devices show it: either
/// may not know V's device yet and then ignores the request. Returns the request and the
/// numbers that A and B have for it.
async fn ask_both(v: &Client, u_id: &UserId, pair: &mut Pair) -> (VerificationRequest, u64, u64) {
    for _ in 0..6 {
        let request = request_user(v, u_id).await;
        let (mut on_a, mut on_b) = (None, None);
        let look = async {
            loop {
                let (device, open, event) = tokio::select! {
                    event = pair.a_events.recv() => ("A", &mut on_a, event),
                    event = pair.b_events.recv() => ("B", &mut on_b, event),
                };
                let MatrixEvent::Verification(update) = event.expect("worker stopped") else {
                    continue;
                };
                eprintln!("{device}: flow {} {:?}", update.flow, update.stage);
                match update.stage {
                    VerifyStage::Requested => *open = Some(update.flow),
                    // One from before, which was withdrawn.
                    _ if *open == Some(update.flow) => *open = None,
                    _ => {}
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(12), look).await;
        assert!(!request.is_cancelled(), "nobody answered it");
        if let (Some(on_a), Some(on_b)) = (on_a, on_b) {
            return (request, on_a, on_b);
        }
        let _ = request.cancel().await;
    }
    panic!("A and B never showed V's request at the same time");
}

/// Someone asks an account with two verified devices, and both show it. Answered on one, it
/// is over on the other, whose buttons do nothing to it any more. Closed on one, it waits on
/// the other; and to decline it on one is to decline it.
/// `cargo test answered_on_one -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_request_is_answered_on_one_of_two_devices() {
    trace();
    let mut pair = pair("ratboth").await;
    pair.b.send(MatrixCmd::Verification(VerifyCmd::Request));
    pair.finish(Order::OldFirst).await;
    let (v, v_sync) = plain_client("ratbothv").await;
    let server = v.user_id().unwrap().server_name().to_owned();
    let u_id = UserId::parse(format!("@{}:{server}", pair.name)).unwrap();
    let chat = direct_chat(&v, &u_id).await;
    accept_invitations(&pair.a, &mut pair.a_events, &[chat].into()).await;
    let answer = |device: &MatrixHandle, flow, answer| {
        device.send(MatrixCmd::Verification(VerifyCmd::Answer { flow, answer }));
    };

    // Answered on A: B says so.
    let (request, on_a, on_b) = ask_both(&v, &u_id, &mut pair).await;
    answer(&pair.a, on_a, Answer::Accept);
    let first = request.flow_id().to_owned();
    let requester = tokio::spawn(run_requester(request));
    let gone = next_update(&mut pair.b_events, "B").await;
    let reason = ANSWERED_ELSEWHERE.to_owned();
    assert_eq!(gone.stage, VerifyStage::Cancelled { reason });
    answer(&pair.b, on_b, Answer::Cancel);
    loop {
        match next_update(&mut pair.a_events, "A").await.stage {
            VerifyStage::Compare { .. } => answer(&pair.a, on_a, Answer::Match),
            VerifyStage::Done => break,
            VerifyStage::Cancelled { reason } => panic!("cancelled: {reason}"),
            _ => {}
        }
    }
    requester.await.expect("V failed");
    // The SDK of V takes a new request for a second one at the same time, and ends both,
    // until a sync has it forget the one that is done.
    let forgotten = async {
        while (v.encryption().get_verification_request(&u_id, &first).await).is_some() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), forgotten)
        .await
        .expect("V never forgot the first request");

    // Closed on B, declined on A.
    let (request, on_a, on_b) = ask_both(&v, &u_id, &mut pair).await;
    answer(&pair.b, on_b, Answer::Leave);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!request.is_cancelled(), "B cancelled it for all");
    answer(&pair.a, on_a, Answer::Cancel);
    let declined = async {
        while !request.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(15), declined)
        .await
        .expect("V never heard that A declined");
    pair.shut_down().await;
    v_sync.abort();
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

/// Someone there is no chat with yet: the direct chat is made for the verification, and
/// the other person accepts the invitation some seconds later. They are then asked at
/// once, without a second try, and the two verify each other.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_person_is_verified_in_a_chat_made_for_it() {
    use crate::matrix::RoomCategory;

    trace();
    let (u_name, u_password) = new_account("ratfirstu").await;
    let (v_name, v_password) = new_account("ratfirstv").await;
    let u_root = std::env::temp_dir().join(format!("matrix-rat-{u_name}"));
    let v_root = std::env::temp_dir().join(format!("matrix-rat-{v_name}"));
    let ((u, mut u_events), (v, mut v_events)) = tokio::join!(
        first_device(&u_root, &u_name, &u_password),
        first_device(&v_root, &v_name, &v_password)
    );
    let v_id = format!("@{v_name}:localhost");
    u.send(MatrixCmd::Verification(VerifyCmd::RequestUser {
        user_id: v_id,
    }));

    let mut chat = None;
    wait_for(&mut v_events, "V invited", |e| {
        if let MatrixEvent::Rooms(listed) = e {
            chat = listed
                .iter()
                .find(|r| r.category == RoomCategory::Invite)
                .map(|r| r.id.clone());
        }
        chat.is_some()
    })
    .await;
    // A person reads the invitation first.
    tokio::time::sleep(Duration::from_secs(3)).await;
    v.send(MatrixCmd::Join {
        room_id: chat.expect("the chat"),
    });

    let (mut u_done, mut v_done) = (false, false);
    let began = crate::time::Instant::now();
    while !(u_done && v_done) {
        tokio::select! {
            update = next_update(&mut u_events, "U") => match update.stage {
                VerifyStage::Compare { .. } => u.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Match,
                })),
                VerifyStage::Done => u_done = true,
                VerifyStage::Cancelled { reason } => panic!("U: cancelled: {reason}"),
                _ => {}
            },
            update = next_update(&mut v_events, "V") => match update.stage {
                VerifyStage::Requested => v.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Accept,
                })),
                VerifyStage::Compare { .. } => v.send(MatrixCmd::Verification(VerifyCmd::Answer {
                    flow: update.flow,
                    answer: Answer::Match,
                })),
                VerifyStage::Done => v_done = true,
                VerifyStage::Cancelled { reason } => panic!("V: cancelled: {reason}"),
                _ => {}
            },
        }
    }
    eprintln!("verified {:?} after V joined", began.elapsed());
    for (handle, mut events) in [(u, u_events), (v, v_events)] {
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
    }
    let _ = std::fs::remove_dir_all(u_root);
    let _ = std::fs::remove_dir_all(v_root);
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
