use std::collections::HashMap;
use std::time::Duration;

use super::{MemberSyncCooldown, MembershipCheck, SharedRoomChecks};
use crate::matrix::people::shared_rooms::{
    SHARED_ROOM_CHECK_CAP, SHARED_ROOM_CHECK_TTL, SHARED_ROOM_COOLDOWN, SHARED_ROOM_COOLDOWN_CAP,
    SHARED_ROOM_INVALIDATION_CAP, SHARED_ROOM_INVALIDATION_TTL,
};
use crate::time::Instant;

#[test]
fn member_sync_cooldown_prunes_and_caps_entries() {
    let base = Instant::now();
    let cooldown = MemberSyncCooldown::default();
    cooldown.record_failure("!old:hs".to_owned(), base);
    assert!(cooldown.is_cooling_down("!old:hs", base + Duration::from_secs(10)));
    assert!(!cooldown.is_cooling_down("!old:hs", base + SHARED_ROOM_COOLDOWN));

    let later = base + SHARED_ROOM_COOLDOWN + Duration::from_secs(1);
    for i in 0..(SHARED_ROOM_COOLDOWN_CAP + 10) {
        cooldown.record_failure(format!("!r{i}:hs"), later + Duration::from_millis(i as u64));
    }
    let guard = cooldown.failed.lock().unwrap();
    assert!(!guard.contains_key("!old:hs"));
    assert_eq!(guard.len(), SHARED_ROOM_COOLDOWN_CAP);
}

#[test]
fn shared_room_checks_remembers_expires_caps_and_invalidates() {
    let base = Instant::now();
    let checks = SharedRoomChecks::default();
    let bob_member = MembershipCheck::Member {
        display_name: Some("Bob".to_owned()),
        avatar: None,
    };
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        bob_member.clone(),
        base,
        base,
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        base,
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        base,
    );

    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", base + Duration::from_secs(60)),
        Some(bob_member.clone())
    );
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", base + Duration::from_secs(60)),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", base + Duration::from_secs(60)),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(checks.get("!r2:hs", "@carol:hs", base), None);

    // Expires once SHARED_ROOM_CHECK_TTL has elapsed.
    assert_eq!(
        checks.get(
            "!r1:hs",
            "@bob:hs",
            base + SHARED_ROOM_CHECK_TTL - Duration::from_secs(1)
        ),
        Some(bob_member)
    );
    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", base + SHARED_ROOM_CHECK_TTL),
        None
    );

    // Targeted invalidation removes only the given (room, user).
    checks.remove_at("!r1:hs", "@bob:hs", base);
    assert_eq!(checks.get("!r1:hs", "@bob:hs", base), None);
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", base),
        Some(MembershipCheck::NotMember)
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", base),
        Some(MembershipCheck::NotMember)
    );

    checks.remove_room_at("!r1:hs", base);
    assert_eq!(checks.get("!r1:hs", "@carol:hs", base), None);
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", base),
        Some(MembershipCheck::NotMember)
    );

    checks.clear_at(base);
    assert_eq!(checks.get("!r2:hs", "@bob:hs", base), None);

    // Cap enforcement: expired entries are pruned first, then oldest entry is evicted.
    let cap_checks = SharedRoomChecks::default();
    cap_checks.record(
        "!expired:hs".to_owned(),
        "@old:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        base,
    );
    let later = base + SHARED_ROOM_CHECK_TTL + Duration::from_secs(1);
    for i in 0..(SHARED_ROOM_CHECK_CAP + 5) {
        let t = later + Duration::from_millis(i as u64);
        cap_checks.record(
            format!("!r{i}:hs"),
            "@u:hs".to_owned(),
            MembershipCheck::NotMember,
            t,
            t,
        );
    }
    let newest = later + Duration::from_millis((SHARED_ROOM_CHECK_CAP + 4) as u64);
    assert_eq!(cap_checks.get("!expired:hs", "@old:hs", newest), None);
    assert_eq!(cap_checks.get("!r0:hs", "@u:hs", newest), None);
    assert_eq!(cap_checks.get("!r4:hs", "@u:hs", newest), None);
    assert_eq!(
        cap_checks.get("!r5:hs", "@u:hs", newest),
        Some(MembershipCheck::NotMember)
    );
    let state = cap_checks.0.lock().unwrap();
    assert!(!state.entries.contains_key("!expired:hs"));
    let total: usize = state.entries.values().map(HashMap::len).sum();
    assert_eq!(total, SHARED_ROOM_CHECK_CAP);
}

#[test]
fn shared_room_checks_refuses_answers_asked_before_invalidation_and_bounds_marks() {
    let base = Instant::now();
    let t1 = base + Duration::from_secs(1);
    let t2 = base + Duration::from_secs(2);
    let t3 = base + Duration::from_secs(3);

    // 1. Targeted remove_at: refuses (room, user) asked at or before invalidation;
    //    other user in same room, other room, and asks strictly after invalidation stand.
    let checks = SharedRoomChecks::default();
    checks.remove_at("!r1:hs", "@bob:hs", t2);
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t2,
        t3,
    );
    assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(
        checks.get("!r1:hs", "@carol:hs", t3),
        Some(MembershipCheck::NotMember)
    );
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::Member {
            display_name: Some("Bob".to_owned()),
            avatar: None,
        },
        t3,
        t3,
    );
    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", t3),
        Some(MembershipCheck::Member {
            display_name: Some("Bob".to_owned()),
            avatar: None,
        })
    );

    // 2. remove_room_at: refuses every user in that room asked at or before invalidation;
    //    other rooms and queries strictly after invalidation stand.
    let checks = SharedRoomChecks::default();
    checks.remove_room_at("!r1:hs", t2);
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        t2,
        t3,
    );
    assert_eq!(checks.get("!r1:hs", "@bob:hs", t3), None);
    assert_eq!(checks.get("!r1:hs", "@carol:hs", t3), None);
    checks.record(
        "!r2:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    assert_eq!(
        checks.get("!r2:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );
    checks.record(
        "!r1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t3,
        t3,
    );
    assert_eq!(
        checks.get("!r1:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );

    // 3. clear_at counts for every room and user; queries strictly after clear_at stand.
    let checks = SharedRoomChecks::default();
    checks.clear_at(t2);
    checks.record(
        "!any1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t1,
        t3,
    );
    checks.record(
        "!any2:hs".to_owned(),
        "@carol:hs".to_owned(),
        MembershipCheck::NotMember,
        t2,
        t3,
    );
    assert_eq!(checks.get("!any1:hs", "@bob:hs", t3), None);
    assert_eq!(checks.get("!any2:hs", "@carol:hs", t3), None);
    checks.record(
        "!any1:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        t3,
        t3,
    );
    assert_eq!(
        checks.get("!any1:hs", "@bob:hs", t3),
        Some(MembershipCheck::NotMember)
    );

    // 4. Answers already older than SHARED_ROOM_INVALIDATION_TTL are refused even without
    //    a live invalidation mark (guards against pruned marks).
    let checks = SharedRoomChecks::default();
    let too_late = base + SHARED_ROOM_INVALIDATION_TTL;
    checks.record(
        "!slow:hs".to_owned(),
        "@bob:hs".to_owned(),
        MembershipCheck::NotMember,
        base,
        too_late,
    );
    assert_eq!(checks.get("!slow:hs", "@bob:hs", too_late), None);

    // 5. Invalidation marks prune after SHARED_ROOM_INVALIDATION_TTL and stay bounded by
    //    SHARED_ROOM_INVALIDATION_CAP; evicted oldest marks raise cleared_at fail-closed.
    let checks = SharedRoomChecks::default();
    checks.remove_at("!expired:hs", "@old:hs", base);
    let later = base + SHARED_ROOM_INVALIDATION_TTL + Duration::from_secs(1);
    for i in 0..(SHARED_ROOM_INVALIDATION_CAP + 5) {
        let t = later + Duration::from_millis(i as u64);
        if i % 2 == 0 {
            checks.remove_room_at(&format!("!r{i}:hs"), t);
        } else {
            checks.remove_at(&format!("!r{i}:hs"), "@u:hs", t);
        }
    }
    let newest = later + Duration::from_millis((SHARED_ROOM_INVALIDATION_CAP + 4) as u64);
    {
        let state = checks.0.lock().unwrap();
        assert!(!state.user_invalidated.contains_key("!expired:hs"));
        assert_eq!(state.invalidation_count(), SHARED_ROOM_INVALIDATION_CAP);
        assert_eq!(state.cleared_at, Some(later + Duration::from_millis(4)));
    }
    // Evicted mark at later+4ms still blocks older asks fail-closed...
    checks.record(
        "!r4:hs".to_owned(),
        "@u:hs".to_owned(),
        MembershipCheck::NotMember,
        later + Duration::from_millis(4),
        newest,
    );
    assert_eq!(checks.get("!r4:hs", "@u:hs", newest), None);
    // ...while an un-invalidated room asked after later+4ms still stands.
    let after_evicted = later + Duration::from_millis(5);
    checks.record(
        "!fresh:hs".to_owned(),
        "@u:hs".to_owned(),
        MembershipCheck::NotMember,
        after_evicted,
        newest,
    );
    assert_eq!(
        checks.get("!fresh:hs", "@u:hs", newest),
        Some(MembershipCheck::NotMember)
    );
}
