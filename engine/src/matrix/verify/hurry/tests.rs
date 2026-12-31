use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk::ruma::events::room::encrypted::RoomEncryptedEventContent;
use tokio::sync::Notify;

use super::{
    KeyRequestWakes, UTD_FRESH_MS, WAKE_BURST, WAKE_EVERY, WAKE_SESSIONS, WAKE_SETTLE,
    megolm_session, send_queued,
};
use crate::matrix::verify::incoming::within;
use crate::time::Instant;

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
