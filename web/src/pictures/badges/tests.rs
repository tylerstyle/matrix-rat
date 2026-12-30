use super::{play_badge, play_mark_visible};
use crate::pictures::tests::geometry;
use crate::pictures::{BackingScale, picture_band_rects};

#[test]
fn a_tiny_thumbnail_declared_large_gets_no_play_badge_and_does_not_panic() {
    // The review's case: an 8x8 thumbnail whose event declares 1920x1080, placed in a
    // 40x12 cell box. The backing canvas is capped at the bitmap (about 8x5), where the
    // badge's minimum size is larger than its maximum.
    let scale = BackingScale::new(9.0, 18.0, 2.0);
    let rects = picture_band_rects(8, 8, 40, 12, 0, 12, scale).unwrap();
    assert!(rects.canvas_w <= 8 && rects.canvas_h <= 8);
    assert!(play_mark_visible(0, 40, 12, 12));
    assert_eq!(play_badge(geometry(40, 12), scale, rects), None);
    // Only the bottom two rows of a picture 160 pixels wide: a canvas 16 pixels high.
    let band = picture_band_rects(160, 90, 40, 2, 10, 12, scale).unwrap();
    assert!(band.canvas_h < 20);
    assert!(play_mark_visible(10, 40, 2, 12));
    assert_eq!(play_badge(geometry(40, 2), scale, band), None);
}

#[test]
fn the_play_badge_fits_the_canvas_for_every_size_or_is_left_out() {
    let sides = [1, 2, 7, 8, 16, 23, 24, 25, 39, 40, 64, 199, 200, 320, 1920];
    for scale in [
        BackingScale::new(9.0, 18.0, 2.0),
        BackingScale::new(7.5, 15.0, 1.0),
        BackingScale::new(10.0, 20.0, 3.0),
    ] {
        for src_w in sides {
            for src_h in sides {
                for (w, total) in [(6, 2), (6, 12), (40, 2), (40, 12), (80, 30)] {
                    for h in 2..=total {
                        let skip = total - h;
                        let Some(rects) =
                            picture_band_rects(src_w, src_h, w, h, skip, total, scale)
                        else {
                            continue;
                        };
                        let Some(b) = play_badge(geometry(w, h), scale, rects) else {
                            continue;
                        };
                        let (cw, ch) = (f64::from(rects.canvas_w), f64::from(rects.canvas_h));
                        assert!(b.w >= 14.0 && b.h >= 10.0, "{src_w}x{src_h} in {w}x{h}");
                        let inside =
                            |at: f64, len: f64, room: f64| at >= 0.0 && at + len <= room + 1e-9;
                        assert!(inside(b.x, b.w, cw), "{src_w}x{src_h} in {w}x{h}");
                        assert!(inside(b.y, b.h, ch), "{src_w}x{src_h} in {w}x{h}");
                        assert!(b.radius >= 0.0 && b.radius <= b.h / 2.0);
                    }
                }
            }
        }
    }
}

#[test]
fn an_ordinary_video_thumbnail_keeps_its_play_badge() {
    let scale = BackingScale::new(9.0, 18.0, 2.0);
    let rects = picture_band_rects(320, 180, 40, 12, 0, 12, scale).unwrap();
    let badge = play_badge(geometry(40, 12), scale, rects).expect("a badge");
    assert!(badge.w >= 14.0 && badge.h >= 10.0);
    assert!(badge.y + badge.h <= f64::from(rects.canvas_h));
}

#[test]
fn play_mark_visibility_checks_bottom_row_and_minimum_box() {
    assert!(play_mark_visible(0, 6, 2, 2));
    assert!(play_mark_visible(8, 10, 2, 10));
    assert!(!play_mark_visible(0, 10, 8, 10)); // bottom clipped
    assert!(!play_mark_visible(0, 5, 2, 2)); // too narrow
    assert!(!play_mark_visible(0, 10, 1, 1)); // too short
}
