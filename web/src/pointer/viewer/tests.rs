//! Zoom, moving a zoomed picture and Safari's scale; which swipes go to another picture; and
//! fingers on the key bar, which stays below the picture.

use super::*;

#[test]
fn viewer_zoom_pinch_pan_bounds_snap_and_safari_gestures() {
    let mut vz = ViewerZoom::default();
    let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0); // center (200, 320)
    assert!(!vz.is_zoomed());
    assert_eq!(vz.scale(), 1.0);
    assert_eq!(vz.pan_css(), (0.0, 0.0));

    // Single touch at 1x does not start pinch or pan; a short drag (< VIEWER_SWIPE_MIN_PX)
    // suppresses tap without stepping.
    assert_eq!(vz.down(0, 150.0, 320.0, rect), PinchStart::None);
    assert!(!vz.blocks_single_touch());
    assert_eq!(
        vz.move_to(0, 180.0, 320.0, rect),
        ViewerMove {
            changed: false,
            started_pan: false,
            started_swipe: true,
        }
    );
    assert_eq!(
        vz.up(0, 180.0, 320.0),
        ViewerUp {
            suppress_tap: true,
            swipe: None,
        }
    );

    // Second finger starts pinch and blocks single touch.
    assert_eq!(vz.down(1, 150.0, 320.0, rect), PinchStart::None);
    assert_eq!(vz.down(2, 250.0, 320.0, rect), PinchStart::Started);
    assert!(vz.blocks_single_touch());
    assert!(vz.is_pinching());

    // Pinch out from span 100 to span 250 around center -> scale 2.5, centered pan (0, 0).
    let mv = vz.move_to(2, 325.0, 320.0, rect);
    let mv2 = vz.move_to(1, 75.0, 320.0, rect);
    assert!(mv.changed || mv2.changed);
    assert!((vz.scale() - 2.5).abs() < 1e-6, "scale={}", vz.scale());
    assert!(vz.is_zoomed());
    assert!((vz.pan_css().0).abs() < 1e-6);
    assert!((vz.pan_css().1).abs() < 1e-6);

    // Lifting 1 finger keeps cooldown active until the 2nd finger lifts (no stray tap).
    assert_eq!(vz.up(2, 325.0, 320.0), ViewerUp::default());
    assert!(vz.blocks_single_touch());
    assert_eq!(vz.up(1, 75.0, 320.0), ViewerUp::default());
    assert!(!vz.blocks_single_touch());

    // Zoomed 1-finger small jitter (< MOVE_TOLERANCE_PX) keeps tap alive!
    assert_eq!(vz.down(3, 200.0, 320.0, rect), PinchStart::None);
    assert_eq!(
        vz.move_to(3, 204.0, 323.0, rect),
        ViewerMove {
            changed: false,
            started_pan: false,
            started_swipe: false,
        }
    );
    assert!(!vz.blocks_single_touch());
    assert_eq!(vz.up(3, 204.0, 323.0), ViewerUp::default()); // not panning -> caller emits Tap normally

    // Zoomed 1-finger drag (>= MOVE_TOLERANCE_PX) enters pan mode, clamps to bounds, and
    // reports suppress_tap=true with swipe=None on lift (NEVER steps while zoomed!).
    assert_eq!(vz.down(4, 200.0, 320.0, rect), PinchStart::None);
    let pan1 = vz.move_to(4, 250.0, 360.0, rect);
    assert_eq!(
        pan1,
        ViewerMove {
            changed: true,
            started_pan: true,
            started_swipe: false,
        }
    );
    assert!(vz.blocks_single_touch());
    assert!((vz.pan_css().0 - 50.0).abs() < 1e-6);
    assert!((vz.pan_css().1 - 40.0).abs() < 1e-6);
    // Drag past max pan -> clamped to box_w*(scale-1)/2 = 300, box_h*(scale-1)/2 = 450.
    let pan2 = vz.move_to(4, 1200.0, 1200.0, rect);
    assert!(pan2.changed);
    assert!((vz.pan_css().0 - 300.0).abs() < 1e-6);
    assert!((vz.pan_css().1 - 450.0).abs() < 1e-6);
    assert_eq!(
        vz.up(4, 1200.0, 1200.0),
        ViewerUp {
            suppress_tap: true,
            swipe: None,
        }
    );
    assert!(!vz.blocks_single_touch());

    // Pinching beyond 5.0 clamps to VIEWER_ZOOM_MAX; pinching back to <= 1.01 snaps to 1.0.
    vz.down(5, 100.0, 320.0, rect);
    vz.down(6, 200.0, 320.0, rect);
    vz.move_to(6, 500.0, 320.0, rect); // ratio 4.0 * 2.5 = 10 -> clamped 5.0
    assert_eq!(vz.scale(), VIEWER_ZOOM_MAX);
    vz.move_to(6, 130.0, 320.0, rect); // ratio 0.3 * 2.5 = 0.75 -> snapped 1.0, pan (0,0)
    assert_eq!(vz.scale(), 1.0);
    assert_eq!(vz.pan_css(), (0.0, 0.0));
    assert!(!vz.is_zoomed());
    assert_eq!(vz.up(5, 100.0, 320.0), ViewerUp::default());
    assert_eq!(vz.up(6, 130.0, 320.0), ViewerUp::default());

    // Safari gesture* suppresses concurrent pointermove double-stepping and clears cleanly.
    vz.down(7, 150.0, 320.0, rect);
    vz.down(8, 250.0, 320.0, rect);
    vz.start_scale();
    assert!(vz.blocks_single_touch());
    assert_eq!(
        vz.move_to(8, 350.0, 320.0, rect),
        ViewerMove {
            changed: false,
            started_pan: false,
            started_swipe: false,
        }
    );
    assert!(vz.feed_scale(2.0, 200.0, 320.0, rect));
    assert!((vz.scale() - 2.0).abs() < 1e-6);
    vz.end_scale();
    assert!(!vz.blocks_single_touch());
    assert_eq!(vz.touch_count(), 0);

    // Dropped pointerup recovery via reset_for_primary and sync_no_active_touches.
    vz.down(9, 150.0, 320.0, rect);
    vz.down(10, 250.0, 320.0, rect);
    assert!(vz.blocks_single_touch());
    vz.reset_for_primary(11);
    assert!(!vz.blocks_single_touch());
    assert_eq!(vz.touch_count(), 0);

    vz.down(11, 150.0, 320.0, rect);
    vz.down(12, 250.0, 320.0, rect);
    assert!(vz.blocks_single_touch());
    vz.sync_no_active_touches();
    assert!(!vz.blocks_single_touch());
    vz.reset();
    assert_eq!(vz.scale(), 1.0);

    // Aspect-aware pan clamping: a wide 3:1 image (1200x400) inside a 400x600 portrait box
    // fits at 400x(400/3). At 2.0x (zoom_h=266.67 < 600) vertical pan stays 0; at 5.0x
    // (zoom_h=666.67) vertical pan clamps to (666.67 - 600) / 2 = 33.33, never off-screen.
    let wide_box = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0).with_image_size(1200, 400);
    vz.down(20, 150.0, 320.0, wide_box);
    vz.down(21, 250.0, 320.0, wide_box);
    vz.move_to(21, 350.0, 320.0, wide_box); // 2.0x
    vz.up(20, 150.0, 320.0);
    vz.up(21, 350.0, 320.0);
    vz.down(22, 200.0, 320.0, wide_box);
    vz.move_to(22, 900.0, 900.0, wide_box);
    assert!((vz.pan_css().0 - 200.0).abs() < 1e-6);
    assert!((vz.pan_css().1).abs() < 1e-6, "pan_y={}", vz.pan_css().1);
    vz.up(22, 900.0, 900.0);

    vz.down(23, 150.0, 320.0, wide_box);
    vz.down(24, 250.0, 320.0, wide_box);
    vz.move_to(24, 550.0, 320.0, wide_box); // >= 5.0x -> clamped 5.0x
    vz.up(23, 150.0, 320.0);
    vz.up(24, 550.0, 320.0);
    vz.down(25, 200.0, 320.0, wide_box);
    vz.move_to(25, 200.0, 900.0, wide_box);
    let expected_max_y = (400.0 / 3.0 * 5.0 - 600.0) * 0.5;
    assert!(
        (vz.pan_css().1 - expected_max_y).abs() < 1e-6,
        "pan_y={} expected={expected_max_y}",
        vz.pan_css().1
    );
    vz.up(25, 200.0, 900.0);
}

/// The key bar stays under the picture. A thumb that rolls on a key of it, or slides off, means
/// the key.
#[test]
fn a_finger_that_comes_down_on_a_key_never_moves_or_changes_the_picture() {
    let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);
    let key = (200.0, 640.0);
    let as_it_was = |vz: &ViewerZoom| (vz.scale(), vz.pan_css());
    for zoomed in [false, true] {
        let mut vz = ViewerZoom::default();
        if zoomed {
            vz.finger_down(1, (150.0, 300.0), true, false, rect);
            vz.finger_down(2, (250.0, 300.0), false, false, rect);
            vz.move_to(2, 400.0, 300.0, rect);
            vz.up(2, 400.0, 300.0);
            vz.up(1, 150.0, 300.0);
        }
        assert_eq!(vz.is_zoomed(), zoomed);
        let before = as_it_was(&vz);
        // A roll on the key, and a slide to the side as far as for a swipe.
        for to in [
            (214.0, 641.0),
            (320.0, 641.0),
            (80.0, 641.0),
            (200.0, 300.0),
        ] {
            assert_eq!(vz.finger_down(3, key, true, true, rect), PinchStart::None);
            assert_eq!(vz.move_to(3, to.0, to.1, rect), ViewerMove::default());
            assert!(!vz.blocks_single_touch(), "{to:?}");
            assert_eq!(vz.up(3, to.0, to.1), ViewerUp::default());
            assert_eq!(as_it_was(&vz), before);
        }
        // A second finger ends what the first one held, wherever it comes down. Neither has the
        // picture then, whichever stays longer.
        for (second, on_a_key) in [((200.0, 300.0), false), ((100.0, 640.0), true)] {
            for longer in [3, 4] {
                vz.finger_down(3, key, true, true, rect);
                let started = vz.finger_down(4, second, false, on_a_key, rect);
                assert_eq!(started, PinchStart::Started);
                for pointer in [7 - longer, longer] {
                    assert_eq!(
                        vz.move_to(pointer, 20.0, 300.0, rect),
                        ViewerMove::default()
                    );
                    assert_eq!(vz.up(pointer, 20.0, 300.0), ViewerUp::default());
                }
                assert_eq!(as_it_was(&vz), before);
            }
        }
        // What a finger left behind whose lift was missed is not this one's, whose number it had.
        vz.finger_down(5, (100.0, 300.0), true, false, rect);
        vz.reset_for_primary(5);
        vz.finger_down(5, key, true, true, rect);
        assert_eq!(vz.move_to(5, 320.0, 640.0, rect), ViewerMove::default());
        assert_eq!(vz.up(5, 320.0, 640.0), ViewerUp::default());
        assert_eq!(as_it_was(&vz), before);
    }
}

/// One finger on the picture and the next one on the key bar below it are two on the picture.
#[test]
fn a_pinch_that_begins_on_the_picture_may_reach_onto_the_key_bar() {
    let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);
    let mut vz = ViewerZoom::default();
    let first = vz.finger_down(1, (200.0, 540.0), true, false, rect);
    assert_eq!(first, PinchStart::None);
    let second = vz.finger_down(2, (200.0, 640.0), false, true, rect);
    assert_eq!(second, PinchStart::Started);
    vz.move_to(1, 200.0, 340.0, rect);
    assert!(vz.is_zoomed());
}

#[test]
fn viewer_swipe_classifier_and_zoom_gating() {
    // Pure classifier checks.
    assert_eq!(classify_viewer_swipe(60.0, 0.0), Some(ViewerSwipe::Older));
    assert_eq!(classify_viewer_swipe(-60.0, 0.0), Some(ViewerSwipe::Newer));
    assert_eq!(classify_viewer_swipe(48.0, 32.0), Some(ViewerSwipe::Older)); // ratio 1.5
    assert_eq!(
        classify_viewer_swipe(-48.0, -32.0),
        Some(ViewerSwipe::Newer)
    );
    assert_eq!(classify_viewer_swipe(47.9, 0.0), None); // too short
    assert_eq!(classify_viewer_swipe(60.0, 45.0), None); // diagonal (ratio 1.33 < 1.5)
    assert_eq!(classify_viewer_swipe(10.0, 120.0), None); // vertical
    assert_eq!(classify_viewer_swipe(f64::NAN, 0.0), None);
    assert_eq!(classify_viewer_swipe(f64::INFINITY, 0.0), None);

    let mut vz = ViewerZoom::default();
    let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);

    // 1. Swipe right at 1.0x -> Older (Left), suppresses tap.
    assert_eq!(vz.down(1, 100.0, 300.0, rect), PinchStart::None);
    let mv = vz.move_to(1, 190.0, 308.0, rect);
    assert!(mv.started_swipe && !mv.started_pan && !mv.changed);
    assert_eq!(
        vz.up(1, 190.0, 308.0),
        ViewerUp {
            suppress_tap: true,
            swipe: Some(ViewerSwipe::Older),
        }
    );

    // 2. Swipe left at 1.0x -> Newer (Right), suppresses tap.
    assert_eq!(vz.down(2, 280.0, 300.0, rect), PinchStart::None);
    vz.move_to(2, 200.0, 295.0, rect);
    assert_eq!(
        vz.up(2, 180.0, 295.0),
        ViewerUp {
            suppress_tap: true,
            swipe: Some(ViewerSwipe::Newer),
        }
    );

    // 3. Fast flick (down straight to up with no intermediate move_to) still classifies!
    assert_eq!(vz.down(3, 100.0, 300.0, rect), PinchStart::None);
    assert_eq!(
        vz.up(3, 200.0, 305.0),
        ViewerUp {
            suppress_tap: true,
            swipe: Some(ViewerSwipe::Older),
        }
    );

    // 4. Short tap (< MOVE_TOLERANCE_PX) keeps tap alive and NEVER swipes.
    assert_eq!(vz.down(4, 200.0, 300.0, rect), PinchStart::None);
    assert_eq!(vz.move_to(4, 205.0, 303.0, rect), ViewerMove::default());
    assert_eq!(
        vz.up(4, 205.0, 303.0),
        ViewerUp {
            suppress_tap: false,
            swipe: None,
        }
    );

    // 5. Vertical drag and cancelled horizontal drag NEVER swipe.
    assert_eq!(vz.down(5, 200.0, 200.0, rect), PinchStart::None);
    vz.move_to(5, 210.0, 380.0, rect);
    assert_eq!(
        vz.up(5, 210.0, 380.0),
        ViewerUp {
            suppress_tap: true,
            swipe: None,
        }
    );
    assert_eq!(vz.down(6, 100.0, 300.0, rect), PinchStart::None);
    vz.move_to(6, 220.0, 300.0, rect);
    vz.cancel(6);
    assert!(!vz.blocks_single_touch());
    assert_eq!(vz.up(6, 220.0, 300.0), ViewerUp::default());

    // 6. 2-finger pinch (even after finger 1 moved slightly before finger 2 landed) NEVER swipes.
    assert_eq!(vz.down(7, 150.0, 300.0, rect), PinchStart::None);
    vz.move_to(7, 175.0, 300.0, rect);
    assert_eq!(vz.down(8, 250.0, 300.0, rect), PinchStart::Started);
    vz.move_to(8, 350.0, 300.0, rect); // zoom in -> ~2.0x
    assert!(vz.is_zoomed());
    assert_eq!(vz.up(8, 350.0, 300.0), ViewerUp::default());
    assert_eq!(vz.up(7, 175.0, 300.0), ViewerUp::default());

    // 7. Horizontal 1-finger drag while zoomed (> 1.0x) PANS and NEVER triggers a step!
    assert!(vz.is_zoomed());
    assert_eq!(vz.down(9, 100.0, 300.0, rect), PinchStart::None);
    let pan = vz.move_to(9, 260.0, 300.0, rect);
    assert!(pan.changed && pan.started_pan && !pan.started_swipe);
    assert_eq!(
        vz.up(9, 260.0, 300.0),
        ViewerUp {
            suppress_tap: true,
            swipe: None,
        }
    );
    assert!(vz.pan_css().0 > 0.0, "zoomed horizontal drag must pan");

    // 8. Pinching back out to 1.0x does not swipe on lift, and the next fresh 1-finger swipe works.
    vz.down(10, 100.0, 300.0, rect);
    vz.down(11, 300.0, 300.0, rect);
    vz.move_to(11, 150.0, 300.0, rect); // ratio 0.25 -> snaps 1.0x
    assert!(!vz.is_zoomed());
    assert_eq!(vz.up(11, 150.0, 300.0), ViewerUp::default());
    assert_eq!(vz.up(10, 100.0, 300.0), ViewerUp::default());
    vz.down(12, 100.0, 300.0, rect);
    vz.move_to(12, 200.0, 300.0, rect);
    assert_eq!(
        vz.up(12, 200.0, 300.0),
        ViewerUp {
            suppress_tap: true,
            swipe: Some(ViewerSwipe::Older),
        }
    );
}
