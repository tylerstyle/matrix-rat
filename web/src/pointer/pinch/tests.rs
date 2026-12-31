//! When two fingers make a step, and that the one that stays longer does nothing; Safari's scale;
//! and that after a lift that the browser did not tell the next finger works again.

use super::*;
use crate::pointer::tests::GRID;
use crate::pointer::{TouchEffect, TouchGesture};

#[test]
fn pinch_zoom_hysteresis_reanchor_cooldown_and_safari_scale() {
    let mut pinch = PinchZoom::default();
    assert!(!pinch.blocks_single_touch());

    // Single finger does not start pinch.
    assert_eq!(pinch.down(1, 100.0, 100.0, false), PinchStart::None);
    assert!(!pinch.blocks_single_touch());

    // Second finger (< 20 px span) still cancels single-touch gesture/glide and enters cooldown.
    assert_eq!(pinch.down(2, 110.0, 100.0, false), PinchStart::Started);
    assert!(pinch.blocks_single_touch());
    // Moving within < 20 px does not step, once >= 20 px it anchors without stepping.
    assert_eq!(pinch.move_to(2, 115.0, 100.0, false), 0);
    assert_eq!(pinch.move_to(2, 200.0, 100.0, false), 0); // anchored at 100 px

    // Jitter below 1.12 / above 1/1.12 produces 0 steps.
    assert_eq!(pinch.move_to(2, 211.0, 100.0, false), 0); // 111 / 100 = 1.11
    assert_eq!(pinch.move_to(2, 190.0, 100.0, false), 0); // 90 / 100 = 0.90 > 0.8928

    // Crossing 1.12 steps +1 and re-anchors to current distance (112 px).
    assert_eq!(pinch.move_to(2, 212.0, 100.0, false), 1);
    // Hysteresis prevents immediate flip back on small inward jitter (112 -> 104, ratio 0.928).
    assert_eq!(pinch.move_to(2, 204.0, 100.0, false), 0);
    // Continuing outward past 112 * 1.12 = 125.44 steps +1 again and re-anchors.
    assert_eq!(pinch.move_to(2, 226.0, 100.0, false), 1); // span 126
    // Pinching inward past 126 / 1.12 = 112.5 steps -1.
    assert_eq!(pinch.move_to(2, 212.0, 100.0, false), -1); // span 112

    // Lifting ONE finger clears active pinch, but keeps single-touch blocked until ALL lift!
    pinch.up(2);
    assert!(!pinch.is_pinching());
    assert!(pinch.blocks_single_touch());
    assert_eq!(pinch.move_to(1, 100.0, 200.0, false), 0);
    // Lifting the last finger clears cooldown.
    pinch.up(1);
    assert!(!pinch.blocks_single_touch());

    // When viewer_open == true, two fingers do NOT start pinch or step text size.
    assert_eq!(pinch.down(1, 100.0, 100.0, true), PinchStart::None);
    assert_eq!(pinch.down(2, 200.0, 100.0, true), PinchStart::None);
    assert!(!pinch.blocks_single_touch());
    assert_eq!(pinch.move_to(2, 300.0, 100.0, true), 0);
    pinch.up(1);
    pinch.up(2);

    // iOS Safari gesture* scale feed shares the same hysteresis and suppresses
    // concurrent two-pointer move_to steps so Safari never double-steps.
    assert_eq!(pinch.down(1, 100.0, 100.0, false), PinchStart::None);
    assert_eq!(pinch.down(2, 200.0, 100.0, false), PinchStart::Started);
    pinch.start_scale(false);
    assert!(pinch.blocks_single_touch());
    assert_eq!(pinch.move_to(2, 350.0, 100.0, false), 0); // suppressed while safari_active
    assert_eq!(pinch.feed_scale(1.10, false), 0);
    assert_eq!(pinch.feed_scale(1.13, false), 1);
    assert_eq!(pinch.feed_scale(1.08, false), 0); // hysteresis
    assert_eq!(pinch.feed_scale(1.27, false), 1); // 1.27 / 1.13 = 1.1239
    assert_eq!(pinch.feed_scale(1.13, false), -1); // 1.13 / 1.27 = 0.8898
    assert_eq!(pinch.feed_scale(2.0, true), 0); // ignored when viewer_open
    pinch.end_scale();
    assert!(!pinch.blocks_single_touch());
    pinch.up(2);
    pinch.up(1);
    assert!(!pinch.blocks_single_touch());
}

#[test]
fn safari_gesture_with_dropped_pointerup_unblocks_next_tap() {
    let mut pinch = PinchZoom::default();
    let mut touch = TouchGesture::default();

    // First finger starts, second finger joins, Safari gesturestart clears touch.
    assert!(touch.down(1, 50.0, 50.0, 0.0, &GRID).is_some());
    assert_eq!(pinch.down(1, 50.0, 50.0, false), PinchStart::None);
    assert_eq!(pinch.down(2, 150.0, 50.0, false), PinchStart::Started);
    touch.clear();
    pinch.start_scale(false);
    assert_eq!(pinch.feed_scale(1.20, false), 1);
    assert!(pinch.blocks_single_touch());

    // Grid rebuild drops pointerup for both pointers; only gestureend arrives.
    pinch.end_scale();
    assert!(!pinch.blocks_single_touch());
    assert_eq!(pinch.touch_count(), 0);

    // Next tap works immediately.
    assert!(touch.down(3, 60.0, 60.0, 100.0, &GRID).is_some());
    assert_eq!(touch.up(3, 120.0), Some(TouchEffect::Tap { cell: (6, 2) }));
}

#[test]
fn two_pointer_pinch_with_dropped_pointerup_recovers_on_primary_and_no_active_touches() {
    let mut pinch = PinchZoom::default();
    assert_eq!(pinch.down(1, 100.0, 100.0, false), PinchStart::None);
    assert_eq!(pinch.down(2, 200.0, 100.0, false), PinchStart::Started);
    assert_eq!(pinch.move_to(2, 240.0, 100.0, false), 1);
    assert!(pinch.blocks_single_touch());

    // Dropped pointerup: reset_for_primary clears orphaned pointers and cooldown.
    pinch.reset_for_primary(3);
    assert!(!pinch.blocks_single_touch());
    assert_eq!(pinch.touch_count(), 0);

    // Re-pinch, drop pointerup again, and recover via sync_no_active_touches.
    assert_eq!(pinch.down(3, 100.0, 100.0, false), PinchStart::None);
    assert_eq!(pinch.down(4, 200.0, 100.0, false), PinchStart::Started);
    assert!(pinch.blocks_single_touch());
    pinch.sync_no_active_touches();
    assert!(!pinch.blocks_single_touch());
    assert_eq!(pinch.touch_count(), 0);
}

#[test]
fn normal_two_finger_pinch_still_steps_and_blocks_until_lift() {
    let mut pinch = PinchZoom::default();
    assert_eq!(pinch.down(10, 100.0, 100.0, false), PinchStart::None);
    pinch.reset_for_primary(10); // primary pointer down keeps itself if already present
    assert_eq!(pinch.down(11, 200.0, 100.0, false), PinchStart::Started);
    assert!(pinch.blocks_single_touch());
    assert_eq!(pinch.move_to(11, 230.0, 100.0, false), 1);
    assert!(pinch.blocks_single_touch());
    pinch.up(11);
    // One finger still down -> still blocks single touch until it lifts.
    assert!(pinch.blocks_single_touch());
    pinch.up(10);
    assert!(!pinch.blocks_single_touch());
}
