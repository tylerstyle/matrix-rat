use std::time::Duration;

use matrix_sdk::ruma::{device_id, user_id};

use super::{Decision, Limiter, PeerDevice};
use crate::time::Instant;

#[test]
fn limiter_enforces_per_device_cooldown() {
    let t0 = Instant::now();
    let mut limiter = Limiter::new(
        Duration::from_secs(3600),
        Duration::ZERO,
        Duration::from_secs(600),
        10,
        256,
    );
    let p1 = PeerDevice {
        user: user_id!("@bot:example.org").to_owned(),
        device: device_id!("BOTDEV1").to_owned(),
    };
    let p2 = PeerDevice {
        user: user_id!("@bot:example.org").to_owned(),
        device: device_id!("BOTDEV2").to_owned(),
    };

    assert_eq!(limiter.check_and_reserve(p1.clone(), t0), Decision::SendNow);
    // Same device within 60 min is dropped.
    assert_eq!(
        limiter.check_and_reserve(p1.clone(), t0 + Duration::from_secs(3599)),
        Decision::Drop
    );
    // Different device of the same user is still allowed.
    assert_eq!(
        limiter.check_and_reserve(p2, t0 + Duration::from_secs(10)),
        Decision::SendNow
    );
    // Same device after 60 min is allowed again.
    assert_eq!(
        limiter.check_and_reserve(p1, t0 + Duration::from_secs(3600)),
        Decision::SendNow
    );
}

#[test]
fn limiter_enforces_global_spacing_and_sliding_window() {
    let t0 = Instant::now();
    let mut limiter = Limiter::new(
        Duration::from_secs(3600),
        Duration::from_secs(2),
        Duration::from_secs(600),
        3,
        256,
    );
    let peer = |n: usize| PeerDevice {
        user: user_id!("@bot:example.org").to_owned(),
        device: format!("DEV{n}").into(),
    };

    assert_eq!(limiter.check_and_reserve(peer(1), t0), Decision::SendNow);
    // Within 2 s spacing -> Wait(1500 ms).
    assert_eq!(
        limiter.check_and_reserve(peer(2), t0 + Duration::from_millis(500)),
        Decision::Wait(Duration::from_millis(1500))
    );
    assert_eq!(
        limiter.check_and_reserve(peer(2), t0 + Duration::from_secs(2)),
        Decision::SendNow
    );
    assert_eq!(
        limiter.check_and_reserve(peer(3), t0 + Duration::from_secs(4)),
        Decision::SendNow
    );
    // Sliding window (cap 3 in 600 s) is now full.
    assert_eq!(
        limiter.check_and_reserve(peer(4), t0 + Duration::from_secs(10)),
        Decision::Drop
    );
    // Once the first send ages past 600 s, one slot reopens.
    assert_eq!(
        limiter.check_and_reserve(peer(4), t0 + Duration::from_secs(600)),
        Decision::SendNow
    );
}

#[test]
fn limiter_evicts_oldest_device_at_capacity() {
    let t0 = Instant::now();
    let mut limiter = Limiter::new(
        Duration::from_secs(3600),
        Duration::ZERO,
        Duration::from_secs(600),
        100,
        2,
    );
    let peer = |n: usize| PeerDevice {
        user: user_id!("@bot:example.org").to_owned(),
        device: format!("DEV{n}").into(),
    };

    assert_eq!(limiter.check_and_reserve(peer(1), t0), Decision::SendNow);
    assert_eq!(
        limiter.check_and_reserve(peer(2), t0 + Duration::from_secs(1)),
        Decision::SendNow
    );
    assert_eq!(limiter.cooldowns.len(), 2);

    // Inserting peer(3) at capacity 2 evicts oldest (peer(1)) and keeps peer(2).
    assert_eq!(
        limiter.check_and_reserve(peer(3), t0 + Duration::from_secs(2)),
        Decision::SendNow
    );
    assert_eq!(limiter.cooldowns.len(), 2);
    assert!(!limiter.cooldowns.contains_key(&peer(1)));
    assert!(limiter.cooldowns.contains_key(&peer(2)));
    assert!(limiter.cooldowns.contains_key(&peer(3)));
}
