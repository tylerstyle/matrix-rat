use super::{
    DeleteOutcome, EventCacheReset, event_cache_reset_databases, event_cache_reset_outcome,
    take_event_cache_reset,
};
use crate::matrix::auth::kv::{Kv, MemoryKv};
use crate::matrix::auth::record::tests::{STORE, oauth_record};
use crate::matrix::auth::record::{PASSPHRASE, RECORD, Saved, read, write_new};

#[test]
fn event_cache_reset_targets_only_event_cache_db_and_preserves_crypto_state_and_session() {
    let local = MemoryKv::default();
    write_new(&local, &oauth_record(), "keep-this-passphrase").unwrap();

    let targets = event_cache_reset_databases(STORE);
    assert_eq!(targets, vec![format!("{STORE}::event_cache")]);
    // Never touch crypto, crypto-meta, state, media, backup, or localStorage session/passphrase.
    for protected in [
        STORE.to_owned(),
        format!("{STORE}::matrix-sdk-crypto"),
        format!("{STORE}::matrix-sdk-crypto-meta"),
        format!("{STORE}::matrix-sdk-state"),
        format!("{STORE}::media"),
        format!("{STORE}::event-cache"),
        RECORD.to_owned(),
        PASSPHRASE.to_owned(),
    ] {
        assert!(
            !targets.contains(&protected),
            "must never delete {protected}"
        );
    }
    // Invalid store prefixes produce an empty delete set.
    assert!(event_cache_reset_databases("mrw-0011223344aa").is_empty());
    assert!(event_cache_reset_databases("").is_empty());

    // Single crash within 60 s does NOT trigger reset and keeps timestamp for crash #2.
    let session = MemoryKv::default();
    let after_one = crate::crash::record_crash_loop(None, 1000);
    session
        .set(crate::crash::CRASH_LOOP_KEY, &after_one)
        .unwrap();
    assert_eq!(take_event_cache_reset(&session, Some(1005)), None);
    assert_eq!(
        session.get(crate::crash::CRASH_LOOP_KEY).as_deref(),
        Some("1000")
    );

    // Second crash AFTER > 60 s (at 1061) prunes first crash and does NOT trigger reset.
    let after_late =
        crate::crash::record_crash_loop(session.get(crate::crash::CRASH_LOOP_KEY).as_deref(), 1061);
    session
        .set(crate::crash::CRASH_LOOP_KEY, &after_late)
        .unwrap();
    assert_eq!(take_event_cache_reset(&session, Some(1065)), None);

    // Second crash WITHIN 60 s (1061 -> 1100) triggers CrashLoop reset once and clears key.
    let after_two =
        crate::crash::record_crash_loop(session.get(crate::crash::CRASH_LOOP_KEY).as_deref(), 1100);
    session
        .set(crate::crash::CRASH_LOOP_KEY, &after_two)
        .unwrap();
    assert_eq!(
        take_event_cache_reset(&session, Some(1110)),
        Some(EventCacheReset::CrashLoop)
    );
    assert_eq!(session.get(crate::crash::CRASH_LOOP_KEY), None);
    assert_eq!(take_event_cache_reset(&session, Some(1111)), None);

    // Explicit button request (`mr.reset_event_cache = "1"`) triggers Requested once and clears both keys.
    session.set(crate::crash::CRASH_LOOP_KEY, "1200").unwrap();
    session
        .set(crate::crash::RESET_EVENT_CACHE_KEY, "1")
        .unwrap();
    assert_eq!(
        take_event_cache_reset(&session, Some(1205)),
        Some(EventCacheReset::Requested)
    );
    assert_eq!(session.get(crate::crash::RESET_EVENT_CACHE_KEY), None);
    assert_eq!(session.get(crate::crash::CRASH_LOOP_KEY), None);

    // localStorage session and passphrase remain completely untouched.
    assert!(matches!(read(&local), Saved::Record(_)));
    assert_eq!(
        local.get(PASSPHRASE).as_deref(),
        Some("keep-this-passphrase")
    );
}

#[test]
fn event_cache_reset_outcome_reports_real_result_and_never_claims_reset_on_failure() {
    let (log_req, note_req) =
        event_cache_reset_outcome(EventCacheReset::Requested, DeleteOutcome::Deleted);
    assert_eq!(log_req, "message cache reset as requested");
    assert!(note_req.contains("Message cache was reset"));

    let (log_loop, note_loop) =
        event_cache_reset_outcome(EventCacheReset::CrashLoop, DeleteOutcome::Deleted);
    assert_eq!(log_loop, "message cache reset after repeated crash");
    assert!(note_loop.contains("after repeated crashes"));

    for reason in [EventCacheReset::Requested, EventCacheReset::CrashLoop] {
        let (log_blk, note_blk) = event_cache_reset_outcome(reason, DeleteOutcome::Blocked);
        assert!(log_blk.contains("skipped"), "{log_blk}");
        assert_eq!(
            note_blk,
            "Couldn't reset the message cache while another tab uses it."
        );
        assert!(!note_blk.contains("was reset"), "{note_blk}");

        let (log_unsup, note_unsup) = event_cache_reset_outcome(reason, DeleteOutcome::Unsupported);
        assert!(log_unsup.contains("skipped"), "{log_unsup}");
        assert!(
            note_unsup.contains("cannot be done in this browser"),
            "{note_unsup}"
        );
        assert!(!note_unsup.contains("try again"), "{note_unsup}");
        assert!(!note_unsup.contains("was reset"), "{note_unsup}");

        let (log_probe, note_probe) =
            event_cache_reset_outcome(reason, DeleteOutcome::ProbeTimedOut);
        assert!(log_probe.contains("could not check"), "{log_probe}");
        assert!(!log_probe.contains("cannot check"), "{log_probe}");
        assert!(note_probe.starts_with("Could not check"), "{note_probe}");
        assert!(!note_probe.contains("was reset"), "{note_probe}");

        for outcome in [DeleteOutcome::TimedOut, DeleteOutcome::Failed] {
            let (log, note) = event_cache_reset_outcome(reason, outcome);
            assert!(!log.contains("after repeated crash"), "{log}");
            assert!(!log.contains("as requested"), "{log}");
            assert!(!note.contains("was reset"), "{note}");
            assert!(note.starts_with("Couldn't reset"), "{note}");
        }
    }
}
