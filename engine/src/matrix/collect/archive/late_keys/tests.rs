use std::collections::HashSet;
use std::time::Duration;

use anyhow::Result;
use matrix_sdk::deserialized_responses::{
    TimelineEvent, UnableToDecryptInfo, UnableToDecryptReason,
};
use matrix_sdk::ruma::RoomId;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk_base::crypto::store::types::RoomKeyInfo;
use serde_json::json;

use super::{
    UtdDecrypter, await_while_draining_keys, decrypt_utd_indices_with, drain_ready_keys,
    utd_indices_to_retry, utd_session_id, wait_for_room_keys,
};
use crate::collect::tests::AT;
use crate::matrix::collect::archive::Yielder;
use crate::matrix::collect::archive::pages::page_backward_from;
use crate::matrix::collect::archive::tests::{msg_json, plain_ev, rules};

#[tokio::test]
async fn wait_for_room_keys_handles_lag_idle_from_last_fetch_no_wait_and_room_filter() {
    use matrix_sdk_base::crypto::types::EventEncryptionAlgorithm;
    use matrix_sdk_base::crypto::vodozemac::Curve25519PublicKey;

    let mut yielder = Yielder::new();
    let target_room = matrix_sdk::ruma::room_id!("!target:example.org");
    let other_room = matrix_sdk::ruma::room_id!("!other:example.org");
    let sender_key = Curve25519PublicKey::from_bytes([7u8; 32]);
    let key_info = |room_id: &RoomId, sid: &str| RoomKeyInfo {
        algorithm: EventEncryptionAlgorithm::MegolmV1AesSha2,
        room_id: room_id.to_owned(),
        sender_key,
        session_id: sid.to_owned(),
    };
    let make_utd = |id: &str, sid: &str| {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": id,
            "sender": "@bob:example.org",
            "origin_server_ts": AT,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "k",
                "device_id": "D",
                "session_id": sid
            }
        }))
        .unwrap();
        TimelineEvent::from_utd(
            raw,
            UnableToDecryptInfo {
                session_id: Some(sid.to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        )
    };
    let evs = vec![
        make_utd("$u1", "missing-sess"),
        make_utd("$u2", "arrived-sess"),
    ];

    // 1. Missing keys: keys for ANOTHER room are ignored and do NOT reset the idle timer;
    //    stops at idle_wait (far below max_wait) and retries 0 UTDs.
    let (tx1, mut rx1) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream1 = futures::stream::poll_fn(move |cx| rx1.poll_recv(cx));
    futures::pin_mut!(stream1);
    let _ = tx1.send(Ok(vec![key_info(other_room, "missing-sess")]));
    let needed1: HashSet<String> = ["missing-sess".to_owned()].into_iter().collect();
    let mut arrived1 = HashSet::new();
    let mut lagged1 = false;
    let mut lag_count1 = 0usize;
    let t0 = crate::time::Instant::now();
    wait_for_room_keys(
        stream1,
        target_room,
        &needed1,
        &mut arrived1,
        &mut lagged1,
        &mut lag_count1,
        t0,
        Duration::from_secs(5),
        Duration::from_millis(80),
        &mut yielder,
    )
    .await;
    let elapsed1 = t0.elapsed();
    assert!(
        elapsed1 < Duration::from_millis(800),
        "missing key must stop at idle_wait, not 5 s (took {elapsed1:?})"
    );
    assert!(arrived1.is_empty());
    assert!(!lagged1);
    assert_eq!(lag_count1, 0);
    assert!(utd_indices_to_retry(&evs, &arrived1, lagged1).is_empty());

    // 2. (a) Broadcast lag: stream yields Err(()) without delivering the session ID ->
    //    `lagged` becomes true and `utd_indices_to_retry` falls back to ALL UTDs.
    let (tx_lag, mut rx_lag) =
        tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream_lag = futures::stream::poll_fn(move |cx| rx_lag.poll_recv(cx));
    futures::pin_mut!(stream_lag);
    let _ = tx_lag.send(Err(()));
    drop(tx_lag);
    let mut arrived_lag = HashSet::new();
    let mut lagged = false;
    let mut lag_count = 0usize;
    wait_for_room_keys(
        stream_lag,
        target_room,
        &needed1,
        &mut arrived_lag,
        &mut lagged,
        &mut lag_count,
        crate::time::Instant::now(),
        Duration::from_secs(5),
        Duration::from_millis(80),
        &mut yielder,
    )
    .await;
    assert!(lagged, "Lagged stream error must flip lagged=true");
    assert_eq!(lag_count, 1);
    assert_eq!(utd_indices_to_retry(&evs, &arrived_lag, lagged), vec![0, 1]);

    // 3. (b) Idle clock starts at `last_page_fetch`: if `last_page_fetch` is already
    //    older than `idle_wait`, `wait_for_room_keys` returns immediately (0 wait).
    let (_tx_old, mut rx_old) =
        tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream_old = futures::stream::poll_fn(move |cx| rx_old.poll_recv(cx));
    futures::pin_mut!(stream_old);
    let old_fetch = crate::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(90)).await;
    let mut arrived_old = HashSet::new();
    let mut lagged_old = false;
    let mut lag_count_old = 0usize;
    let t_old = crate::time::Instant::now();
    wait_for_room_keys(
        stream_old,
        target_room,
        &needed1,
        &mut arrived_old,
        &mut lagged_old,
        &mut lag_count_old,
        old_fetch,
        Duration::from_secs(5),
        Duration::from_millis(60),
        &mut yielder,
    )
    .await;
    assert!(
        t_old.elapsed() < Duration::from_millis(40),
        "expired idle window from last_page_fetch must return immediately (took {:?})",
        t_old.elapsed()
    );

    // 4. (c) M3 fallback (`first_page_failed`) sets `fetched_any_page = false` so no
    //    server-key wait is triggered at all.
    let failed = page_backward_from(
        &rules(),
        100,
        None,
        &mut yielder,
        |_| {},
        |_, _| async { None },
    )
    .await;
    assert!(failed.first_page_failed);
    assert!(!failed.fetched_any_page);
    assert!(failed.last_page_fetch.is_none());

    // 5. (e) Arrived key for `target_room` (backup OR to-device): stops immediately well
    //    before idle_wait and selects ONLY the UTD whose session arrived.
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream2 = futures::stream::poll_fn(move |cx| rx2.poll_recv(cx));
    futures::pin_mut!(stream2);
    let info2 = key_info(target_room, "arrived-sess");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = tx2.send(Ok(vec![info2]));
    });
    let needed2: HashSet<String> = ["arrived-sess".to_owned()].into_iter().collect();
    let mut arrived2 = HashSet::new();
    let mut lagged2 = false;
    let mut lag_count2 = 0usize;
    let t1 = crate::time::Instant::now();
    wait_for_room_keys(
        stream2,
        target_room,
        &needed2,
        &mut arrived2,
        &mut lagged2,
        &mut lag_count2,
        t1,
        Duration::from_secs(5),
        Duration::from_secs(1),
        &mut yielder,
    )
    .await;
    assert!(
        t1.elapsed() < Duration::from_millis(400),
        "must stop immediately once all needed sessions arrive"
    );
    assert!(!lagged2);
    assert_eq!(lag_count2, 0);
    assert_eq!(utd_indices_to_retry(&evs, &arrived2, lagged2), vec![1]);

    // 6. Concurrent draining during page fetch avoids lag on a capacity-10 broadcast
    //    channel when 25 session batches arrive while the page future is pending.
    let (btx, mut brx) = tokio::sync::broadcast::channel::<Vec<RoomKeyInfo>>(10);
    let bstream = futures::stream::unfold(&mut brx, |rx| async move {
        match rx.recv().await {
            Ok(v) => Some((Ok(v), rx)),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => Some((Err(n), rx)),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
        }
    });
    futures::pin_mut!(bstream);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let room_owned = target_room.to_owned();
    tokio::spawn(async move {
        for i in 0..25 {
            let _ = btx.send(vec![RoomKeyInfo {
                algorithm: EventEncryptionAlgorithm::MegolmV1AesSha2,
                room_id: room_owned.clone(),
                sender_key,
                session_id: format!("conc-sess-{i}"),
            }]);
            tokio::task::yield_now().await;
        }
        let _ = done_tx.send(());
    });
    let mut arrived_c = HashSet::new();
    let mut lagged_c = false;
    let mut lag_count_c = 0usize;
    let _ = await_while_draining_keys(
        done_rx,
        Some(bstream.as_mut()),
        target_room,
        &mut arrived_c,
        &mut lagged_c,
        &mut lag_count_c,
    )
    .await;
    let _ = drain_ready_keys(
        bstream.as_mut(),
        target_room,
        &mut arrived_c,
        &mut lagged_c,
        &mut lag_count_c,
    )
    .await;
    assert!(
        !lagged_c,
        "concurrent draining must not lag capacity-10 channel"
    );
    assert_eq!(lag_count_c, 0);
    assert_eq!(arrived_c.len(), 25);
}

#[tokio::test]
async fn grouped_utd_retry_probes_once_per_session_over_thousand_events() {
    struct MockDecrypter {
        good_session: &'static str,
        attempts: usize,
    }
    impl UtdDecrypter for MockDecrypter {
        async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent> {
            self.attempts += 1;
            let sid = utd_session_id(event)?;
            if sid == self.good_session {
                let id = event.event_id()?.to_string();
                Some(plain_ev(msg_json(&id, "@a:x", AT, "decrypted")))
            } else {
                None
            }
        }
    }

    const TOTAL: usize = 1_000;
    let sessions = ["sess-missing-a", "sess-good", "sess-missing-b"];
    let mut events = Vec::with_capacity(TOTAL);
    let mut good_count = 0usize;
    for i in 0..TOTAL {
        let sid = sessions[i % 3];
        if sid == "sess-good" {
            good_count += 1;
        }
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": format!("$utd-{i}"),
            "sender": "@a:x",
            "origin_server_ts": AT + i as u64,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "key",
                "device_id": "DEV",
                "session_id": sid
            }
        }))
        .unwrap();
        events.push(TimelineEvent::from_utd(
            raw,
            UnableToDecryptInfo {
                session_id: Some(sid.to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        ));
    }
    assert_eq!(good_count, 333);

    let mut yielder = Yielder::new();
    let mut mock = MockDecrypter {
        good_session: "sess-good",
        attempts: 0,
    };
    let all_indices: Vec<usize> = (0..TOTAL).collect();
    decrypt_utd_indices_with(&mut events, all_indices, &mut yielder, &mut mock).await;

    // 3 sessions probed once each, plus the decryptable session's remaining (good_count - 1)
    // events; the two undecryptable sessions stop after their single probe.
    let expected_attempts = 3 + (good_count - 1);
    assert_eq!(mock.attempts, expected_attempts);
    assert_eq!(
        events.iter().filter(|e| !e.kind.is_utd()).count(),
        good_count
    );
    assert_eq!(
        events.iter().filter(|e| e.kind.is_utd()).count(),
        TOTAL - good_count
    );
}
