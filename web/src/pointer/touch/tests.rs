//! Tap, long press and swipe, also with a second finger; how quick a swipe has to be to go on by
//! itself; a finger whose lift the browser did not tell; that a tap keeps its cell when the grid
//! becomes smaller; and who gets a tap where something else has come under the finger.

use super::*;
use crate::pointer::tests::GRID;

/// Send and the keys of the bar are pressed by a finger that came down on them, and by no other:
/// a room may have been there as it came down, or a message. Nor does one that came down on them
/// do anything else.
#[test]
fn send_and_the_bars_keys_are_pressed_only_by_a_finger_that_came_down_on_them() {
    let enter = Some(BarKey::Enter);
    let room = Touched::Room("!room:example.org".into());
    let in_bar = Touched::BarRoom("!room:example.org".into());
    for touched in [
        room,
        in_bar,
        Touched::Chat { is_seen: true },
        Touched::Else(None),
    ] {
        let ends = |key, send| TouchFor::new(Some(&touched), key, send);
        assert_eq!(ends(enter, false), TouchFor::Nothing, "{touched:?}");
        assert_eq!(ends(None, true), TouchFor::Nothing, "{touched:?}");
        assert_eq!(ends(None, false), TouchFor::App, "{touched:?}");
    }
    let on_key = |key, send| TouchFor::new(Some(&Touched::Key), key, send);
    assert_eq!(on_key(enter, false), TouchFor::Key(BarKey::Enter));
    assert_eq!(on_key(None, true), TouchFor::Nothing);
    assert_eq!(on_key(None, false), TouchFor::Nothing);
    let on_send = |key, send| TouchFor::new(Some(&Touched::Send), key, send);
    assert_eq!(on_send(None, true), TouchFor::Send);
    assert_eq!(on_send(enter, false), TouchFor::Nothing);
    assert_eq!(on_send(None, false), TouchFor::Nothing);
}

/// Where the app could not say what the finger came down on, what is there as it leaves counts.
#[test]
fn a_finger_of_which_nothing_is_known_presses_what_is_there() {
    let enter = Some(BarKey::Enter);
    let unknown = |key, send| TouchFor::new(None, key, send);
    assert_eq!(unknown(enter, false), TouchFor::Key(BarKey::Enter));
    assert_eq!(unknown(None, true), TouchFor::Send);
    assert_eq!(unknown(None, false), TouchFor::App);
}

/// What a finger holds ends with its touch, whichever way that ends.
#[test]
fn a_long_press_is_known_until_its_touch_ends() {
    type Ends = fn(&mut TouchGesture);
    let ends: [Ends; 5] = [
        |touch| {
            touch.up(7, 900.0);
        },
        |touch| {
            touch.cancel(7);
        },
        TouchGesture::clear,
        |touch| touch.reset_for_primary(8),
        |touch| {
            // The next finger, on the same spot.
            touch.up(7, 900.0);
            touch.down(8, 100.0, 100.0, 1000.0, &GRID);
        },
    ];
    for (case, end) in ends.into_iter().enumerate() {
        let mut touch = TouchGesture::default();
        let generation = touch.down(7, 100.0, 100.0, 0.0, &GRID).unwrap();
        assert_eq!(touch.long_pressed(), None, "{case}");
        touch.long_press(7, generation).unwrap();
        let held = Some((generation, (100.0, 100.0)));
        assert_eq!(touch.long_pressed(), held, "{case}");
        // Another finger ends it only by one of these, and moving does not.
        touch.cancel(8);
        touch.move_to(7, 100.0, 300.0, 600.0, &GRID);
        assert_eq!(touch.long_pressed(), held, "{case}");
        end(&mut touch);
        assert_eq!(touch.long_pressed(), None, "{case}");
    }
}

#[test]
fn touch_tap_and_small_jitter() {
    let mut touch = TouchGesture::default();
    assert!(!touch.is_active());
    // Outside the grid is ignored.
    assert_eq!(touch.down(1, 10.0, 5.0, 0.0, &GRID), None);
    assert!(!touch.is_active());

    let token = touch.down(1, 45.0, 76.0, 10.0, &GRID).unwrap();
    assert!(touch.is_active());
    assert!(touch.tracks(1));
    // Small movement (< 10 px) keeps the tap alive.
    assert_eq!(touch.move_to(1, 50.0, 81.0, 20.0, &GRID), None);
    assert_eq!(touch.up(1, 30.0), Some(TouchEffect::Tap { cell: (5, 3) }));
    assert!(!touch.is_active());
    // A stale timer firing after lift does nothing.
    assert_eq!(touch.long_press(1, token), None);
}

#[test]
fn touch_long_press_fires_once_and_suppresses_tap_and_swipe() {
    let mut touch = TouchGesture::default();
    let token = touch.down(7, 90.0, 112.0, 0.0, &GRID).unwrap();
    // Slight jitter (< 10 px) still allows long press.
    assert_eq!(touch.move_to(7, 93.0, 115.0, 50.0, &GRID), None);
    // Wrong pointer or wrong generation is ignored.
    assert_eq!(touch.long_press(8, token), None);
    assert_eq!(touch.long_press(7, token + 1), None);
    assert_eq!(
        touch.long_press(7, token),
        Some(TouchEffect::LongPress { cell: (10, 5) })
    );
    // Moving or lifting after long press does not swipe or tap.
    assert_eq!(touch.move_to(7, 90.0, 200.0, 520.0, &GRID), None);
    assert_eq!(touch.up(7, 540.0), None);
    assert!(!touch.is_active());
}

/// Whoever stops what runs there aims at nothing that lies there. They may hold it, or move it on.
#[test]
fn a_finger_that_only_stops_is_no_tap_and_no_long_press_and_may_swipe() {
    let mut touch = TouchGesture::default();
    let token = touch.down(1, 50.0, 60.0, 0.0, &GRID).unwrap();
    touch.only_stops();
    assert_eq!(touch.move_to(1, 51.0, 61.0, 10.0, &GRID), None);
    assert_eq!(touch.up(1, 40.0), None);
    assert!(!touch.is_active());

    let held = touch.down(1, 50.0, 60.0, 100.0, &GRID).unwrap();
    assert_ne!(held, token);
    touch.only_stops();
    assert_eq!(touch.long_press(1, held), None);
    assert_eq!(touch.long_pressed(), None);
    let cell = GRID.cell_at(50.0, 60.0).unwrap();
    let moved = touch.move_to(1, 50.0, 60.0 + 2.0 * GRID.cell_height, 700.0, &GRID);
    assert_eq!(moved, Some(TouchEffect::Swipe { lines: -2, cell }));
    assert_eq!(touch.up(1, 1500.0), None);

    // The next one is a tap again.
    touch.down(1, 50.0, 60.0, 1600.0, &GRID).unwrap();
    assert_eq!(touch.up(1, 1650.0), Some(TouchEffect::Tap { cell }));
}

#[test]
fn touch_move_cancels_long_press_and_swipes_by_cell_heights() {
    let mut touch = TouchGesture::default();
    let token = touch.down(2, 100.0, 200.0, 0.0, &GRID).unwrap();
    // Moving >= 10 px enters swipe mode; 12 px < 18 px cell height so no scroll yet.
    assert_eq!(touch.move_to(2, 100.0, 212.0, 100.0, &GRID), None);
    // Long press is now cancelled.
    assert_eq!(touch.long_press(2, token), None);
    // 6 px more down = 18 px total -> -1 line (natural scrolling up) at start_cell.
    assert_eq!(
        touch.move_to(2, 100.0, 218.0, 200.0, &GRID),
        Some(TouchEffect::Swipe {
            lines: -1,
            cell: (11, 9),
        })
    );
    // 36 px more down (drifting horizontally too) -> -2 lines still at start_cell.
    assert_eq!(
        touch.move_to(2, 10.0, 254.0, 300.0, &GRID),
        Some(TouchEffect::Swipe {
            lines: -2,
            cell: (11, 9),
        })
    );
    // Dragging up 54 px -> +3 lines still at start_cell.
    assert_eq!(
        touch.move_to(2, 10.0, 200.0, 400.0, &GRID),
        Some(TouchEffect::Swipe {
            lines: 3,
            cell: (11, 9),
        })
    );
    // Lifting after pausing (> 80 ms) does not tap or glide.
    assert_eq!(touch.up(2, 500.0), None);
    assert!(!touch.is_active());
}

#[test]
fn second_finger_is_ignored_and_cancel_clears() {
    let mut touch = TouchGesture::default();
    let token = touch.down(1, 50.0, 60.0, 0.0, &GRID).unwrap();
    // A second finger is ignored completely.
    assert_eq!(touch.down(2, 150.0, 160.0, 10.0, &GRID), None);
    assert_eq!(touch.move_to(2, 150.0, 260.0, 20.0, &GRID), None);
    assert_eq!(touch.up(2, 30.0), None);
    assert!(!touch.cancel(2));
    assert!(touch.tracks(1));

    // Cancelling the tracked finger clears state and invalidates its timer.
    assert!(touch.cancel(1));
    assert!(!touch.is_active());
    assert_eq!(touch.long_press(1, token), None);
    assert_eq!(touch.up(1, 40.0), None);

    // A new touch gets a fresh token; the old token cannot fire it.
    let token2 = touch.down(1, 50.0, 60.0, 50.0, &GRID).unwrap();
    assert_ne!(token, token2);
    assert_eq!(touch.long_press(1, token), None);
    // Clearing (e.g. window blur / hidden tab) drops the touch and invalidates its timer.
    touch.clear();
    assert!(!touch.is_active());
    assert_eq!(touch.long_press(1, token2), None);

    let token3 = touch.down(1, 50.0, 60.0, 60.0, &GRID).unwrap();
    assert_eq!(
        touch.long_press(1, token3),
        Some(TouchEffect::LongPress { cell: (5, 2) })
    );
}

#[test]
fn touch_swipe_fling_launches_glide_and_pause_or_slow_suppresses() {
    let mut touch = TouchGesture::default();
    // Fast downward fling (~1.5 px/ms finger -> 1.5 * GLIDE_VELOCITY_GAIN launch):
    // emits GlideStart with positive boosted velocity.
    touch.down(1, 100.0, 100.0, 1000.0, &GRID).unwrap();
    touch.move_to(1, 100.0, 130.0, 1020.0, &GRID);
    touch.move_to(1, 100.0, 160.0, 1040.0, &GRID);
    touch.move_to(1, 100.0, 190.0, 1060.0, &GRID);
    let effect = touch.up(1, 1065.0);
    match effect {
        Some(TouchEffect::GlideStart {
            velocity_px_per_ms,
            cell,
        }) => {
            let expected = 1.5 * GLIDE_VELOCITY_GAIN;
            assert!(
                (velocity_px_per_ms - expected).abs() < 1e-6,
                "{velocity_px_per_ms} != {expected}"
            );
            assert_eq!(cell, (11, 4));
        }
        other => panic!("expected GlideStart, got {other:?}"),
    }

    // Fast fling capped at MAX_GLIDE_VELOCITY.
    touch.down(1, 100.0, 300.0, 2000.0, &GRID).unwrap();
    touch.move_to(1, 100.0, 200.0, 2010.0, &GRID); // -10 px/ms -> capped -MAX_GLIDE_VELOCITY
    match touch.up(1, 2012.0) {
        Some(TouchEffect::GlideStart {
            velocity_px_per_ms, ..
        }) => {
            assert_eq!(velocity_px_per_ms, -MAX_GLIDE_VELOCITY);
        }
        other => panic!("expected capped GlideStart, got {other:?}"),
    }

    // Pausing >= 80 ms before lifting suppresses glide.
    touch.down(1, 100.0, 100.0, 3000.0, &GRID).unwrap();
    touch.move_to(1, 100.0, 160.0, 3020.0, &GRID);
    assert_eq!(touch.up(1, 3110.0), None);

    // Slow drag (< MIN_GLIDE_VELOCITY 0.25 px/ms) suppresses glide even with gain.
    touch.down(1, 100.0, 100.0, 4000.0, &GRID).unwrap();
    touch.move_to(1, 100.0, 110.5, 4070.0, &GRID); // 0.15 px/ms inside 80 ms window
    assert_eq!(touch.up(1, 4075.0), None);
}

#[test]
fn touch_gesture_with_dropped_pointerup_recovers_on_primary() {
    let mut touch = TouchGesture::default();
    let token1 = touch.down(1, 45.0, 76.0, 10.0, &GRID).unwrap();
    assert_eq!(touch.active_pointer(), Some(1));

    // Pointer 1's pointerup was dropped; pointer 2 arrives as primary.
    touch.reset_for_primary(2);
    assert!(!touch.is_active());
    assert_eq!(touch.active_pointer(), None);
    // Old long-press timer for pointer 1 no longer fires.
    assert_eq!(touch.long_press(1, token1), None);

    assert!(touch.down(2, 90.0, 112.0, 50.0, &GRID).is_some());
    assert_eq!(touch.up(2, 80.0), Some(TouchEffect::Tap { cell: (10, 5) }));
}

#[test]
fn touch_tap_locks_cell_at_pointerdown_even_if_grid_shrinks() {
    let mut grid = Grid {
        left: 0.0,
        top: 0.0,
        cell_width: 10.0,
        cell_height: 20.0,
        columns: 40,
        rows: 30,
    };
    let mut touch = TouchGesture::default();
    // Tap starts on row 25 (e.g. composer before soft keyboard rises).
    let x = 155.0; // col 15
    let y = 510.0; // row 25
    let expected_cell = grid.cell_at(x, y).unwrap();
    assert_eq!(expected_cell, (15, 25));

    assert!(touch.down(1, x, y, 100.0, &grid).is_some());

    // Soft keyboard rises before pointerup, shrinking the grid so row 25 is no longer
    // inside it and (x, y) would map outside or to a different cell.
    grid.rows = 15;
    assert_eq!(grid.cell_at(x, y), None);

    // Micro-jitter (< MOVE_TOLERANCE_PX) keeps tap pending and still emits the
    // pointerdown cell on pointerup.
    assert_eq!(touch.move_to(1, x + 2.0, y - 3.0, 115.0, &grid), None);
    assert_eq!(
        touch.up(1, 130.0),
        Some(TouchEffect::Tap {
            cell: expected_cell
        })
    );
}
