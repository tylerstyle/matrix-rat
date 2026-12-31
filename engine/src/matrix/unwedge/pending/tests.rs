use std::time::Duration;

use matrix_sdk::ruma::user_id;

use super::PendingDevices;
use crate::matrix::unwedge::Candidate;
use crate::time::Instant;

#[test]
fn pending_devices_deduplicates_evicts_oldest_and_expires_after_ttl() {
    let t0 = Instant::now();
    let mut pending = PendingDevices::new(2, Duration::from_secs(15));
    let cand = |n: usize| Candidate {
        sender: user_id!("@alice:example.org").to_owned(),
        sender_key: format!("curveKey{n}"),
    };

    assert!(pending.is_empty());
    pending.push(cand(1), t0);
    // Duplicate push later must NOT refresh cand(1)'s expiry.
    pending.push(cand(1), t0 + Duration::from_secs(10));
    pending.push(cand(2), t0 + Duration::from_secs(5));
    assert_eq!(pending.candidates(t0 + Duration::from_secs(5)).len(), 2);

    // At capacity 2, pushing cand(3) evicts oldest (cand(1)) and keeps cand(2) + cand(3).
    pending.push(cand(3), t0 + Duration::from_secs(6));
    assert_eq!(
        pending.candidates(t0 + Duration::from_secs(6)),
        vec![cand(2), cand(3)]
    );

    // After cand(2) expires (t0 + 20 s >= added_at t0 + 5 s + 15 s), only cand(3) remains.
    assert_eq!(
        pending.candidates(t0 + Duration::from_secs(20)),
        vec![cand(3)]
    );

    // Re-test non-refreshed expiry directly.
    let mut p2 = PendingDevices::new(4, Duration::from_secs(15));
    p2.push(cand(1), t0);
    p2.push(cand(1), t0 + Duration::from_secs(14));
    assert!(p2.candidates(t0 + Duration::from_secs(15)).is_empty());
}

#[test]
fn pending_devices_take_matching_extracts_only_resolved_candidates() {
    let t0 = Instant::now();
    let mut pending = PendingDevices::new(4, Duration::from_secs(15));
    let a = Candidate {
        sender: user_id!("@alice:example.org").to_owned(),
        sender_key: "keyA".to_owned(),
    };
    let b = Candidate {
        sender: user_id!("@bob:example.org").to_owned(),
        sender_key: "keyB".to_owned(),
    };
    pending.push(a.clone(), t0);
    pending.push(b.clone(), t0 + Duration::from_secs(1));

    let taken = pending.take_matching(t0 + Duration::from_secs(2), |c| c == &a);
    assert_eq!(taken, vec![a]);
    assert_eq!(
        pending.candidates(t0 + Duration::from_secs(2)),
        vec![b.clone()]
    );

    pending.remove(&b);
    assert!(pending.is_empty());
}
