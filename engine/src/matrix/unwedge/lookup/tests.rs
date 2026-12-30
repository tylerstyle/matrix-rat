use std::sync::Mutex;
use std::time::Duration;

use matrix_sdk::ruma::{OwnedUserId, UserId, user_id};

use super::{PeerLookup, recheck_pending, resolve_initial};
use crate::matrix::unwedge::Candidate;
use crate::matrix::unwedge::limits::{
    GLOBAL_WINDOW, GLOBAL_WINDOW_MAX, Limiter, MAX_COOLDOWN_ENTRIES, PER_DEVICE_COOLDOWN,
    ROOM_SCAN_COOLDOWN,
};
use crate::matrix::unwedge::pending::PendingDevices;
use crate::time::Instant;

#[tokio::test]
async fn recheck_does_not_rescan_rooms_or_requery_spent_sender() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeLookup {
        sharing_users: Vec<OwnedUserId>,
        known_keys: Mutex<Vec<String>>,
        local_reads: AtomicUsize,
        room_scans: AtomicUsize,
        queries: AtomicUsize,
    }

    impl PeerLookup for FakeLookup {
        type Device = String;

        async fn local_device(&self, candidate: &Candidate) -> Option<Self::Device> {
            self.local_reads.fetch_add(1, Ordering::Relaxed);
            let keys = self.known_keys.lock().unwrap();
            keys.iter()
                .find(|k| k.as_str() == candidate.sender_key)
                .cloned()
        }

        async fn shares_encrypted_room(&self, sender: &UserId) -> bool {
            self.room_scans.fetch_add(1, Ordering::Relaxed);
            self.sharing_users.iter().any(|u| u == sender)
        }

        async fn query_user(&self, _sender: &UserId) -> bool {
            self.queries.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    let peer = user_id!("@peer:example.org").to_owned();
    let stranger = user_id!("@stranger:example.org").to_owned();
    let lookup = FakeLookup {
        sharing_users: vec![peer.clone()],
        known_keys: Mutex::new(Vec::new()),
        local_reads: AtomicUsize::new(0),
        room_scans: AtomicUsize::new(0),
        queries: AtomicUsize::new(0),
    };
    let mut query_limiter = Limiter::new(
        PER_DEVICE_COOLDOWN,
        Duration::ZERO,
        GLOBAL_WINDOW,
        GLOBAL_WINDOW_MAX,
        MAX_COOLDOWN_ENTRIES,
    );
    let mut scan_limiter = Limiter::new(
        ROOM_SCAN_COOLDOWN,
        Duration::ZERO,
        GLOBAL_WINDOW,
        GLOBAL_WINDOW_MAX,
        MAX_COOLDOWN_ENTRIES,
    );
    let mut pending = PendingDevices::default();
    let t0 = Instant::now();

    // 1. Unknown stranger: scans rooms once, sends 0 queries, parks in pending.
    let stranger_1 = Candidate {
        sender: stranger.clone(),
        sender_key: "fakeKey1".to_owned(),
    };
    assert!(
        resolve_initial(
            &lookup,
            stranger_1.clone(),
            t0,
            &mut query_limiter,
            &mut scan_limiter,
            &mut pending,
        )
        .await
        .is_none()
    );
    assert_eq!(lookup.room_scans.load(Ordering::Relaxed), 1);
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 0);

    // 2. Repeated 2 s re-checks must NEVER re-scan joined rooms or send queries.
    for step in 1..=5 {
        let resolved =
            recheck_pending(&lookup, t0 + Duration::from_secs(step * 2), &mut pending).await;
        assert!(resolved.is_empty());
    }
    assert_eq!(lookup.room_scans.load(Ordering::Relaxed), 1);
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 0);

    // 3. A second fake key from the same stranger within ROOM_SCAN_COOLDOWN skips the scan.
    let stranger_2 = Candidate {
        sender: stranger,
        sender_key: "fakeKey2".to_owned(),
    };
    assert!(
        resolve_initial(
            &lookup,
            stranger_2,
            t0 + Duration::from_secs(3),
            &mut query_limiter,
            &mut scan_limiter,
            &mut pending,
        )
        .await
        .is_none()
    );
    assert_eq!(lookup.room_scans.load(Ordering::Relaxed), 1);
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 0);

    // 4. Shared-room peer whose key is still missing after one query: 1 scan + 1 query.
    let peer_1 = Candidate {
        sender: peer.clone(),
        sender_key: "peerKey1".to_owned(),
    };
    assert!(
        resolve_initial(
            &lookup,
            peer_1.clone(),
            t0 + Duration::from_secs(4),
            &mut query_limiter,
            &mut scan_limiter,
            &mut pending,
        )
        .await
        .is_none()
    );
    assert_eq!(lookup.room_scans.load(Ordering::Relaxed), 2);
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 1);

    // 5. Once that peer's query cooldown is spent, a second candidate skips scanning rooms
    //    before touching the store even after ROOM_SCAN_COOLDOWN has elapsed.
    let peer_2 = Candidate {
        sender: peer,
        sender_key: "peerKey2".to_owned(),
    };
    assert!(
        resolve_initial(
            &lookup,
            peer_2,
            t0 + Duration::from_secs(60),
            &mut query_limiter,
            &mut scan_limiter,
            &mut pending,
        )
        .await
        .is_none()
    );
    assert_eq!(lookup.room_scans.load(Ordering::Relaxed), 2);
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 1);

    // 6. When background sync later populates a parked candidate's key locally, re-check
    //    resolves it with zero additional room scans or queries.
    lookup
        .known_keys
        .lock()
        .unwrap()
        .push("peerKey2".to_owned());
    let resolved = recheck_pending(&lookup, t0 + Duration::from_secs(62), &mut pending).await;
    assert_eq!(resolved, vec!["peerKey2".to_owned()]);
    assert_eq!(lookup.room_scans.load(Ordering::Relaxed), 2);
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 1);

    // 7. Distinct-sender to-device storm is globally capped at GLOBAL_WINDOW_MAX scans.
    for i in 0..(GLOBAL_WINDOW_MAX + 5) {
        let attacker = Candidate {
            sender: format!("@spammer{i}:example.org").try_into().unwrap(),
            sender_key: format!("spamKey{i}"),
        };
        assert!(
            resolve_initial(
                &lookup,
                attacker,
                t0 + Duration::from_secs(63),
                &mut query_limiter,
                &mut scan_limiter,
                &mut pending,
            )
            .await
            .is_none()
        );
    }
    assert_eq!(
        lookup.room_scans.load(Ordering::Relaxed),
        GLOBAL_WINDOW_MAX,
        "global scan budget must cap distinct-sender storms"
    );
    assert_eq!(lookup.queries.load(Ordering::Relaxed), 1);
}
