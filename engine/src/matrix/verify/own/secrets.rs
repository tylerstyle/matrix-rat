//! The account's keys, which a device that was just verified asks the other one for: when it asks
//! again, how often, and when it does not expect any.

use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use serde_json::Value;

use super::{OTHER, Pair, THIS, me, room_with, secret_requests_on};
use crate::matrix::crypto_handle::tests::them;
use crate::matrix::spaces::fake::Reply;
use crate::matrix::verify::signing_keys::{KEY_WAIT, MAX_SECRET_RETRIES, has_signing_keys};
use crate::matrix::verify::{Answer, DeviceTrust, VerifyCmd, VerifyStage};

/// Retry schedule for tests that expect secret recovery after dropped initial requests,
/// spaced far enough apart that each retry is flushed to the wire before the next slot
/// even under heavy CPU load.
const RETRY_KEY_WAIT: [(Duration, bool); 6] = [
    (Duration::ZERO, false),
    (Duration::from_millis(200), false),
    (Duration::from_millis(200), true),
    (Duration::from_millis(400), false),
    (Duration::from_millis(1000), true),
    (Duration::from_millis(600), false),
];

/// Schedule with three `ask` slots spaced cleanly apart to confirm `MAX_SECRET_RETRIES`
/// hard-caps at two distinct retries on the wire even under heavy load.
const THREE_ASK_WAIT: [(Duration, bool); 6] = [
    (Duration::ZERO, false),
    (Duration::from_millis(300), true),
    (Duration::from_millis(1200), true),
    (Duration::from_millis(1200), true),
    (Duration::from_millis(600), false),
    (Duration::from_millis(300), false),
];

/// Schedule whose first ask slot sits seconds after `Done`, so tests asserting that timely
/// keys or cancellation prevent a retry never race the retry clock under heavy load.
const DELAYED_KEY_WAIT: [(Duration, bool); 6] = [
    (Duration::ZERO, false),
    (Duration::from_millis(100), false),
    (Duration::from_millis(200), false),
    (Duration::from_millis(500), false),
    (Duration::from_millis(2200), true),
    (Duration::from_millis(600), false),
];

/// All three cross-signing secret names.
const CROSS_SIGNING_SECRETS: [&str; 3] = [
    "m.cross_signing.master",
    "m.cross_signing.self_signing",
    "m.cross_signing.user_signing",
];

/// When the old device has not yet marked this device trusted when the initial
/// `m.secret.request`s arrive (in real sessions typically because this device's `done`
/// overtook its `mac`, or if secret requests arrive before `done`), the old device drops
/// them all as untrusted. Once the old device signs this one, asking again recovers all
/// three cross-signing keys.
#[tokio::test(flavor = "multi_thread")]
async fn secret_requests_that_overtake_done_are_asked_again() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    pair.verifier.key_wait = &RETRY_KEY_WAIT;
    pair.home.lock().unwrap().hold_ours_done = true;

    let sas = pair.we_ask(VerifyCmd::Request).await;
    // New device confirms first; old device confirms into WaitingForDone and sends mac + done.
    pair.answers(Answer::Match).await;
    pair.they_confirm(&sas).await;

    // Wait until our initial secret requests have been sent AND delivered to `other` while
    // our `done` is still held, so `other` drops them as untrusted.
    pair.until(
        "initial secret requests dropped by untrusted peer",
        |pair| {
            !pair.home.lock().unwrap().held_ours_done.is_empty()
                && CROSS_SIGNING_SECRETS
                    .iter()
                    .all(|name| pair.secret_requests(name).len() == 1)
        },
    )
    .await;
    for _ in 0..3 {
        pair.round().await;
    }
    assert!(!pair.has_all_cross_signing().await);

    // Now `done` reaches `other`, which marks ours verified and uploads its signature.
    pair.home.lock().unwrap().release_ours_done();
    pair.until("verified with all signing keys after retry", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
            && pair.status.last().is_some_and(|s| {
                s.device == DeviceTrust::Verified && s.signing_keys && s.master_key
            })
    })
    .await;
    assert!(pair.has_all_cross_signing().await);
    assert!(pair.dummy_nudges() >= 1);
    for name in CROSS_SIGNING_SECRETS {
        assert!(
            pair.secret_requests(name).len() >= 2,
            "{name} should have been re-requested"
        );
    }
    pair.verifier.abandon().await;
}

/// Partial race loss: only one secret request overtakes `done` and is dropped by the old
/// device, while the other two arrive after `done` and succeed immediately (tested both
/// when the dropped key is `master` — where `has_signing_keys` is already true — and when
/// it is `user_signing`). Only the missing secret is asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn partial_secret_loss_when_some_requests_overtake_done_recovers_missing_keys() {
    for (dropped, kept) in [
        (
            "m.cross_signing.master",
            [
                "m.cross_signing.self_signing",
                "m.cross_signing.user_signing",
            ],
        ),
        (
            "m.cross_signing.user_signing",
            ["m.cross_signing.master", "m.cross_signing.self_signing"],
        ),
    ] {
        const PARTIAL_KEY_WAIT: [(Duration, bool); 6] = [
            (Duration::ZERO, false),
            (Duration::from_millis(500), false),
            (Duration::from_millis(2000), true),
            (Duration::from_millis(500), false),
            (Duration::from_millis(2000), true),
            (Duration::from_millis(1000), false),
        ];
        let mut pair = Pair::new(OTHER).await;
        pair.share_secrets = true;
        pair.verifier.key_wait = &PARTIAL_KEY_WAIT;
        {
            let mut home = pair.home.lock().unwrap();
            home.hold_ours_done = true;
            home.hold_secret_names = kept.iter().map(|s| (*s).to_owned()).collect();
        }

        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.answers(Answer::Match).await;
        pair.they_confirm(&sas).await;

        pair.until(
            "the overtaking secret request reaches peer before done",
            |pair| {
                let home = pair.home.lock().unwrap();
                !home.held_ours_done.is_empty()
                    && home.held_secret_requests.len() == kept.len()
                    && pair.secret_requests(dropped).len() == 1
            },
        )
        .await;
        // Let `other` process and drop the overtaking request while `done` is still held.
        for _ in 0..3 {
            pair.round().await;
        }
        // Release `done` followed by the two kept requests: `other` serves those two, but
        // the dropped one is still missing until our retry asks for it.
        pair.home.lock().unwrap().release_ours_done();
        pair.until("all cross-signing keys recovered", |pair| {
            pair.stage() == Some(&VerifyStage::Done)
                && pair
                    .status
                    .last()
                    .is_some_and(|s| s.signing_keys && s.master_key)
        })
        .await;
        assert!(pair.has_all_cross_signing().await, "dropped={dropped}");
        assert!(
            pair.secret_requests(dropped).len() >= 2,
            "dropped={dropped} should be requested again"
        );
        for name in kept {
            assert_eq!(
                pair.secret_requests(name).len(),
                1,
                "already-received {name} should not be requested again (dropped={dropped})"
            );
        }
        pair.verifier.abandon().await;
    }
}

/// A slow first answer (3 to 9 s) whose reply arrives after our retry at 3 s replaced its
/// `request_id` in the store is dropped by the SDK; the second question's reply must still
/// arrive before retry #2 (at 15 s) and bring all keys intact. Uses the real production
/// `KEY_WAIT` schedule.
#[tokio::test(flavor = "multi_thread")]
async fn slow_first_secret_reply_dropped_after_retry_is_recovered_by_the_second_request() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    // Use the exact production `KEY_WAIT` (retries at 3 s and 15 s). Hold the signature
    // until all 3 encrypted replies to the first request (R1) are captured so
    // `await_signing_keys` starts its 3 s clock only after R1's replies are safely
    // stashed, even under heavy load.
    {
        let mut home = pair.home.lock().unwrap();
        home.held = Some(Vec::new());
        home.hold_other_encrypted = Some(Vec::new());
    }

    let sas = pair.we_ask(VerifyCmd::Request).await;
    // Old device confirms first, so it trusts ours immediately and answers R1.
    pair.they_confirm(&sas).await;
    pair.until("mac arrives", |pair| {
        matches!(pair.stage(), Some(VerifyStage::Compare { .. }))
    })
    .await;
    pair.answers(Answer::Match).await;
    pair.until("first encrypted secret replies held before Done", |pair| {
        let home = pair.home.lock().unwrap();
        home.held.as_ref().is_some_and(|h| !h.is_empty())
            && home
                .hold_other_encrypted
                .as_ref()
                .is_some_and(|held| held.len() >= 3)
    })
    .await;
    // Stash R1's encrypted replies separately so they stay delayed past the 3 s retry.
    let slow_first_replies: Vec<Value> = std::mem::take(
        pair.home
            .lock()
            .unwrap()
            .hold_other_encrypted
            .as_mut()
            .unwrap(),
    );
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(pair.secret_requests(name).len(), 1);
    }
    assert!(!has_signing_keys(&pair.client).await);

    // Release the signature so `OURS` transitions to `Done` and starts `KEY_WAIT` at t=0.
    pair.home.lock().unwrap().other_is_back();
    pair.until("verified with signature", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
    })
    .await;
    let done_at = std::time::Instant::now();

    // Wait for production retry #1 at 3 s to replace R1 with R2 and send R2 to `other`.
    pair.until("retry #1 sent with new request_id", |pair| {
        CROSS_SIGNING_SECRETS
            .iter()
            .all(|name| pair.secret_requests(name).len() == 2)
    })
    .await;
    for name in CROSS_SIGNING_SECRETS {
        let ids = pair.secret_requests(name);
        assert_ne!(ids[0], ids[1], "{name} retry must use a fresh request_id");
    }
    // Wait until at least 4 s after Done (inside the 3–9 s slow-reply window) before
    // delivering the slow first replies, while keeping R2's replies held for a beat.
    while done_at.elapsed() < Duration::from_secs(4) {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    pair.until("R2 replies produced by peer", |pair| {
        pair.home
            .lock()
            .unwrap()
            .hold_other_encrypted
            .as_ref()
            .is_some_and(|held| held.len() >= 3)
    })
    .await;
    // Deliver ONLY the slow R1 replies now (~4 s) and confirm the SDK drops them because
    // R2 replaced R1 in the store.
    pair.home.lock().unwrap().for_us.extend(slow_first_replies);
    for _ in 0..4 {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !has_signing_keys(&pair.client).await,
        "SDK must drop slow R1 replies after R2 replaced them"
    );

    // Now release R2's replies (~4.5–5 s, well before retry #2 at 15 s): R2 brings all keys.
    {
        let mut home = pair.home.lock().unwrap();
        let second_replies = home.hold_other_encrypted.take().unwrap();
        home.for_us.extend(second_replies);
    }
    pair.until("R2 replies deliver all signing keys", |pair| {
        pair.status
            .last()
            .is_some_and(|s| s.signing_keys && s.master_key)
    })
    .await;
    assert!(pair.has_all_cross_signing().await);
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            2,
            "retry #2 should not fire once R2 brought {name}"
        );
    }
    pair.verifier.abandon().await;
}

/// When keys arrive promptly on the first request, no second request is ever sent.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_arrive_in_time_cause_no_second_request() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    pair.verifier.key_wait = &DELAYED_KEY_WAIT;

    let sas = pair.we_ask(VerifyCmd::Request).await;
    // Old device confirms first so initial secret requests succeed immediately.
    pair.they_confirm(&sas).await;
    pair.answers(Answer::Match).await;
    pair.until("verified with all keys and watcher done", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
            && !pair.is_busy()
            && pair
                .status
                .last()
                .is_some_and(|s| s.signing_keys && s.master_key)
    })
    .await;
    // `await_signing_keys` has already exited cleanly (`!is_busy()`); run a few more sync
    // rounds to ensure no late request is queued.
    for _ in 0..5 {
        pair.round().await;
    }
    assert!(pair.has_all_cross_signing().await);
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            1,
            "{name} arrived in time and must not be requested twice"
        );
    }
    pair.verifier.abandon().await;
}

/// If the other device never answers, secret requests are retried at most twice — both in
/// the production `KEY_WAIT` schedule and under the hard `MAX_SECRET_RETRIES` cap.
#[tokio::test(flavor = "multi_thread")]
async fn missing_keys_are_retried_at_most_twice() {
    // Check the production schedule invariants directly.
    let retry_times: Vec<Duration> = KEY_WAIT
        .iter()
        .scan(Duration::ZERO, |acc, &(delay, ask)| {
            *acc += delay;
            Some((*acc, ask))
        })
        .filter_map(|(at, ask)| ask.then_some(at))
        .collect();
    assert_eq!(retry_times.len(), usize::from(MAX_SECRET_RETRIES));
    assert_eq!(
        retry_times,
        [Duration::from_secs(3), Duration::from_secs(15)]
    );

    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    // Even with 3 `ask` slots in the schedule, `MAX_SECRET_RETRIES` caps at 2.
    pair.verifier.key_wait = &THREE_ASK_WAIT;
    pair.home.lock().unwrap().drop_other_encrypted = true;

    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    pair.until("key wait finishes", |pair| !pair.is_busy())
        .await;
    for _ in 0..10 {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!pair.has_all_cross_signing().await);
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            1 + usize::from(MAX_SECRET_RETRIES),
            "{name}: 1 initial request + at most 2 retries"
        );
    }
    pair.verifier.abandon().await;
}

/// No secret retry is sent while the other device's signature on this device is still
/// missing; once the signature arrives, asking again brings all keys.
#[tokio::test(flavor = "multi_thread")]
async fn no_secret_retry_before_the_other_device_signs_this_one() {
    let mut pair = Pair::new(OTHER).await;
    pair.share_secrets = true;
    pair.verifier.key_wait = &RETRY_KEY_WAIT;
    {
        let mut home = pair.home.lock().unwrap();
        home.held = Some(Vec::new());
        home.hold_ours_done = true;
    }

    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.answers(Answer::Match).await;
    pair.they_confirm(&sas).await;

    // Initial requests overtake `done` and are dropped by `other`.
    pair.until("initial requests dropped while done held", |pair| {
        !pair.home.lock().unwrap().held_ours_done.is_empty()
            && CROSS_SIGNING_SECRETS
                .iter()
                .all(|name| pair.secret_requests(name).len() == 1)
    })
    .await;
    for _ in 0..3 {
        pair.round().await;
    }
    // Release `done` so `other` signs into `held` (not yet visible on the server).
    pair.home.lock().unwrap().release_ours_done();
    pair.until("reaches Unsigned while signature is held", |pair| {
        pair.stage() == Some(&VerifyStage::Unsigned)
    })
    .await;
    // Wait past `RETRY_KEY_WAIT`'s first retry time (400 ms), bounded well below
    // `ASK_FOR_SIGNATURE` (10 s in tests) so the signature release below still lands in
    // time even under heavy load.
    let unsigned_at = std::time::Instant::now();
    while unsigned_at.elapsed() < Duration::from_millis(800) {
        pair.round().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for name in CROSS_SIGNING_SECRETS {
        assert_eq!(
            pair.secret_requests(name).len(),
            1,
            "{name} must not be retried before the other device's signature arrives"
        );
    }

    // Now the signature reaches the server: verification turns Done and retries bring keys.
    pair.home.lock().unwrap().other_is_back();
    pair.until("Done and all keys arrived after signature", |pair| {
        pair.stage() == Some(&VerifyStage::Done)
            && pair
                .status
                .last()
                .is_some_and(|s| s.signing_keys && s.master_key)
    })
    .await;
    assert!(pair.has_all_cross_signing().await);
    pair.verifier.abandon().await;
}

/// Stopping the verifier (logout) or starting a second verification cancels any pending
/// secret retry from the finished verification.
#[tokio::test(flavor = "multi_thread")]
async fn no_secret_retry_after_logout_or_second_verification() {
    // First ask is 2.5 s after Done: plenty of headroom for `stop()` or flow 2 to cancel
    // `await_signing_keys` even under heavy load, then we wait past 2.5 s to confirm 0 retries.
    const CANCEL_KEY_WAIT: [(Duration, bool); 4] = [
        (Duration::ZERO, false),
        (Duration::from_millis(2500), true),
        (Duration::from_millis(500), true),
        (Duration::from_millis(200), false),
    ];

    // Case 1: logout (`stop`) right after Done, before the first retry fires.
    {
        let mut pair = Pair::new(OTHER).await;
        pair.share_secrets = true;
        pair.verifier.key_wait = &CANCEL_KEY_WAIT;
        pair.home.lock().unwrap().drop_other_encrypted = true;

        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
        let done_at = std::time::Instant::now();
        for name in CROSS_SIGNING_SECRETS {
            assert_eq!(pair.secret_requests(name).len(), 1);
        }
        pair.verifier.stop().await;
        if let Some(left) = Duration::from_millis(3000).checked_sub(done_at.elapsed()) {
            tokio::time::sleep(left).await;
        }
        pair.client
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        for name in CROSS_SIGNING_SECRETS {
            assert_eq!(
                secret_requests_on(&pair.server, name).len(),
                1,
                "{name} must not be retried after logout"
            );
        }
    }

    // Case 2: a second verification begins right after Done, before the first retry fires.
    {
        let mut pair = Pair::new(OTHER).await;
        pair.share_secrets = true;
        pair.verifier.key_wait = &CANCEL_KEY_WAIT;
        pair.home.lock().unwrap().drop_other_encrypted = true;

        let sas = pair.we_ask(VerifyCmd::Request).await;
        let flow1 = sas.flow_id().as_str().to_owned();
        pair.both_confirm(&sas).await;
        assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
        let done_at = std::time::Instant::now();
        // Let both sides finish and garbage-collect flow 1's Done request before flow 2
        // begins: `matrix-sdk-crypto` 0.21's `insert_request` cancels both when an old
        // `Done` request has not yet been swept by a subsequent sync (`garbage_collect`).
        while !sas.is_done()
            || pair
                .client
                .encryption()
                .get_verification_request(me(), &flow1)
                .await
                .is_some()
            || pair.other.get_verification_request(me(), &flow1).is_some()
        {
            assert!(
                done_at.elapsed() < Duration::from_secs(10),
                "flow 1 was never swept"
            );
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Start a second verification (aborts `await_signing_keys` of flow 1).
        pair.verifier.handle(VerifyCmd::Request).await;
        pair.until("second verification starts", |pair| {
            pair.stage() == Some(&VerifyStage::Waiting)
        })
        .await;
        while done_at.elapsed() < Duration::from_millis(3000) {
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for name in CROSS_SIGNING_SECRETS {
            assert_eq!(
                pair.secret_requests(name).len(),
                1,
                "{name} must not be retried once a second verification has begun"
            );
        }
        pair.verifier.abandon().await;
    }
}

/// A device that nobody has signed yet is sent no signing keys: a request of another person is
/// for the devices that have them, while the signature is waited for and after that. It is
/// waited for so long, and no longer; then the status says that it came.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_waits_for_its_signature_expects_no_keys() {
    let refused = crate::verify::asked_without_keys(room_with().1.as_str());
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    pair.home.lock().unwrap().held = Some(Vec::new());
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unsigned".to_owned()));
    assert_eq!(pair.is_asked_by_them("$first:localhost").await, refused);
    assert!(pair.is_busy());
    pair.until("it has waited long enough", |pair| !pair.is_busy())
        .await;
    assert_eq!(pair.is_asked_by_them("$second:localhost").await, refused);
    assert_eq!(pair.ended(), (THIS, "Unsigned".to_owned()));
    let told = pair.stages.len();
    pair.home.lock().unwrap().other_is_back();
    pair.until("the signature", |pair| pair.was_verified())
        .await;
    assert_eq!(pair.stages.len(), told, "{:?}", pair.stages);
    pair.verifier.abandon().await;
}

/// Nor does one whose request did not get out, while it takes that back.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_takes_its_request_back_expects_no_keys() {
    let refused = crate::verify::asked_without_keys(room_with().1.as_str());
    let mut pair = Pair::new(OTHER).await;
    pair.knows_them(them().await.published()).await;
    pair.knows_our_own().await;
    pair.home.lock().unwrap().refuses = [Reply::Status(500, "{}".to_owned()), Reply::Never].into();
    pair.verifier.handle(VerifyCmd::Request).await;
    pair.until("the end", |pair| {
        pair.stage().is_some_and(VerifyStage::is_final)
    })
    .await;
    assert_eq!(pair.is_asked_by_them("$asked:localhost").await, refused);
    assert!(pair.is_busy());
    assert_eq!(pair.ended(), (THIS, "Cancelled".to_owned()));
    // All of them were asked, not one in particular.
    assert!(pair.stages.iter().all(|update| !update.one_device));
    pair.verifier.abandon().await;
}
