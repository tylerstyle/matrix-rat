use std::collections::HashSet;

use super::should_clear_sender_mismatch;
use crate::model::Shield;

#[test]
fn shield_suppression_covers_pending_settled_unbridged_and_other_shields() {
    let bot_keys: HashSet<String> = ["BOT_KEY_A".to_owned(), "BOT_KEY_B".to_owned()].into();
    let empty_keys = HashSet::new();

    // While the room's bridge fetch is pending, hold back SenderMismatch (no red ⚠ flash).
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        None,
        &empty_keys,
        true,
    ));
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("UNKNOWN_YET"),
        &empty_keys,
        true,
    ));
    // Once settled: matching bridge bot device key clears SenderMismatch (ghost or own).
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("BOT_KEY_A"),
        &bot_keys,
        false,
    ));
    assert!(should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("BOT_KEY_B"),
        &bot_keys,
        false,
    ));
    // Once settled: unrecognised key, missing key, unbridged room, or failed fetch keeps ⚠.
    assert!(!should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("ATTACKER_KEY"),
        &bot_keys,
        false,
    ));
    assert!(!should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        None,
        &bot_keys,
        false,
    ));
    assert!(!should_clear_sender_mismatch(
        Some(Shield::SenderMismatch),
        Some("BOT_KEY_A"),
        &empty_keys,
        false,
    ));
    // No other shield is ever cleared, whether pending or settled.
    for pending in [false, true] {
        for other in [
            None,
            Some(Shield::UnverifiedDevice),
            Some(Shield::IdentityChanged),
            Some(Shield::NotEncrypted),
            Some(Shield::Unconfirmed),
        ] {
            assert!(!should_clear_sender_mismatch(
                other,
                Some("BOT_KEY_A"),
                &bot_keys,
                pending,
            ));
        }
    }
}
