use std::collections::HashMap;

use matrix_rat_engine::engine::{PictureKind, PicturePlacement};

use super::{ViewerTransform, picture_band_rects, viewer_zoomed_rects};
use crate::pictures::tests::{FakeHost, FakeOps, inline, no_anim};
use crate::pictures::{BackingScale, PictureSlots};

#[test]
fn band_rects_preserve_aspect_without_cropping_across_clips() {
    let scale = BackingScale::new(9.0, 18.0, 2.0);
    // 400x200 landscape bitmap in 20x10 cells (box 360x360 dev px at 2x).
    // Fitted image inside 360x360: 360x180 centered vertically -> y0 = 90, y1 = 270.
    let whole = picture_band_rects(400, 200, 20, 10, 0, 10, scale).unwrap();
    assert!(whole.non_empty);
    assert!(whole.canvas_w <= 400 && whole.canvas_h <= 200);
    assert_eq!(
        (whole.sx, whole.sy, whole.sw, whole.sh),
        (0.0, 0.0, 400.0, 200.0)
    );
    let on_screen_aspect = (whole.dw / f64::from(whole.canvas_w) * 360.0)
        / (whole.dh / f64::from(whole.canvas_h) * 360.0);
    assert!((on_screen_aspect - 2.0).abs() < 0.05, "{on_screen_aspect}");

    // Top-clipped (skip = 5, h = 5): visible band y in [180, 360], overlaps image [180, 270]
    // -> bottom half of source bitmap (sy = 100, sh = 100), drawn at top of canvas (dy = 0).
    let top_clipped = picture_band_rects(400, 200, 20, 5, 5, 10, scale).unwrap();
    assert!(top_clipped.non_empty);
    assert!(top_clipped.canvas_w <= 400 && top_clipped.canvas_h <= 200);
    assert!((top_clipped.sy - 100.0).abs() < 1e-6, "{top_clipped:?}");
    assert!((top_clipped.sh - 100.0).abs() < 1e-6, "{top_clipped:?}");
    assert!((top_clipped.dy - 0.0).abs() < 1e-6, "{top_clipped:?}");
    assert!((top_clipped.sw - 400.0).abs() < 1e-6, "{top_clipped:?}");

    // Bottom-clipped (skip = 0, h = 5): visible band y in [0, 180], overlaps image [90, 180]
    // -> top half of source bitmap (sy = 0, sh = 100), drawn at bottom half of canvas.
    let bot_clipped = picture_band_rects(400, 200, 20, 5, 0, 10, scale).unwrap();
    assert!(bot_clipped.non_empty);
    assert!((bot_clipped.sy - 0.0).abs() < 1e-6, "{bot_clipped:?}");
    assert!((bot_clipped.sh - 100.0).abs() < 1e-6, "{bot_clipped:?}");
    assert!(bot_clipped.dy > 0.0, "{bot_clipped:?}");

    // Both-clipped middle band (skip = 3, h = 4): visible band [108, 252], inside [90, 270].
    let mid = picture_band_rects(400, 200, 20, 4, 3, 10, scale).unwrap();
    assert!(mid.non_empty);
    assert!((mid.sy - 20.0).abs() < 1e-6, "{mid:?}");
    assert!((mid.sh - 160.0).abs() < 1e-6, "{mid:?}");
    assert!((mid.dy - 0.0).abs() < 1e-6, "{mid:?}");
    assert!((mid.dh - f64::from(mid.canvas_h)).abs() < 1e-6, "{mid:?}");

    // Portrait 80x240 in 10x12 cells (180x432 dev px at 2x): never crops, never upscales backing.
    let portrait = picture_band_rects(80, 240, 10, 12, 0, 12, scale).unwrap();
    assert!(portrait.non_empty);
    assert!(portrait.canvas_w <= 80 && portrait.canvas_h <= 240);
    assert_eq!(
        (portrait.sx, portrait.sy, portrait.sw, portrait.sh),
        (0.0, 0.0, 80.0, 240.0)
    );
    let p_aspect = (portrait.dw / f64::from(portrait.canvas_w) * 180.0)
        / (portrait.dh / f64::from(portrait.canvas_h) * 432.0);
    assert!((p_aspect - (80.0 / 240.0)).abs() < 0.02, "{p_aspect}");
}

#[test]
fn viewer_zoomed_rects_handles_identity_zoom_pan_and_bounds() {
    let scale = BackingScale::new(10.0, 20.0, 2.0);
    // Box 20x10 cells -> 400x400 dev px. Image 4000x2000 (2:1).
    let base = picture_band_rects(4000, 2000, 20, 10, 0, 10, scale).unwrap();
    let ident = viewer_zoomed_rects(4000, 2000, 20, 10, scale, ViewerTransform::default()).unwrap();
    assert_eq!(ident, base);

    // 2x centered zoom: 1x fit is 400x200 in 400x400; 2x is 800x400 -> fills full 400x400
    // box, cropping left/right quarters of source (sx=1000, sw=2000, sy=0, sh=2000).
    let z2 = viewer_zoomed_rects(
        4000,
        2000,
        20,
        10,
        scale,
        ViewerTransform {
            scale: 2.0,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        },
    )
    .unwrap();
    assert!(z2.non_empty);
    assert_eq!((z2.canvas_w, z2.canvas_h), (400, 400));
    assert!((z2.sx - 1000.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.sw - 2000.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.sy - 0.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.sh - 2000.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.dx - 0.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.dy - 0.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.dw - 400.0).abs() < 1e-6, "{z2:?}");
    assert!((z2.dh - 400.0).abs() < 1e-6, "{z2:?}");

    // 5x centered zoom: zoom_w = 2000, zoom_h = 1000 -> crops center 400/2000 = 800 src_w,
    // 400/1000 = 800 src_h (sx=1600, sy=600, sw=800, sh=800).
    let z5 = viewer_zoomed_rects(
        4000,
        2000,
        20,
        10,
        scale,
        ViewerTransform {
            scale: 5.0,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        },
    )
    .unwrap();
    assert!((z5.sx - 1600.0).abs() < 1e-6, "{z5:?}");
    assert!((z5.sy - 600.0).abs() < 1e-6, "{z5:?}");
    assert!((z5.sw - 800.0).abs() < 1e-6, "{z5:?}");
    assert!((z5.sh - 800.0).abs() < 1e-6, "{z5:?}");

    // Panning right (+100 CSS px = +200 dev px) shifts image right, showing more of the left
    // side (sx decreases by 200 / (0.1 * 5) = 400 -> sx=1200).
    let panned = viewer_zoomed_rects(
        4000,
        2000,
        20,
        10,
        scale,
        ViewerTransform {
            scale: 5.0,
            pan_x_css: 100.0,
            pan_y_css: -50.0,
        },
    )
    .unwrap();
    assert!((panned.sx - 1200.0).abs() < 1e-6, "{panned:?}");
    assert!((panned.sy - 800.0).abs() < 1e-6, "{panned:?}");
    assert!((panned.sw - 800.0).abs() < 1e-6, "{panned:?}");
    assert!((panned.sh - 800.0).abs() < 1e-6, "{panned:?}");

    // Wide 3:1 image (1200x400) inside a tall portrait phone box (1080x1920 dev px) keeps
    // full device-pixel backing across zoom scales (never crushed by the short height axis
    // and never reallocating backing dimensions as scale changes).
    let phone = BackingScale::new(10.0, 20.0, 3.0);
    let wide_15 = viewer_zoomed_rects(
        1200,
        400,
        36,
        32,
        phone,
        ViewerTransform {
            scale: 1.5,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        },
    )
    .unwrap();
    let wide_30 = viewer_zoomed_rects(
        1200,
        400,
        36,
        32,
        phone,
        ViewerTransform {
            scale: 3.0,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        },
    )
    .unwrap();
    assert_eq!((wide_15.canvas_w, wide_15.canvas_h), (1080, 1920));
    assert_eq!((wide_30.canvas_w, wide_30.canvas_h), (1080, 1920));

    // Transform change repaints ONLY viewer slot without touching inline slots.
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![
            inline(10, 0, 0, 10, 5, 0, 5),
            PicturePlacement {
                id: 99,
                anim_id: None,
                x: 1,
                y: 1,
                width: 20,
                height: 10,
                skip: 0,
                total_rows: 10,
                kind: PictureKind::Viewer,
                plays: false,
                gif_badge: false,
            },
        ],
        sizes: HashMap::from([(10, (400, 300)), (99, (4000, 2000))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    slots.sync_with_host(
        &mut host,
        (10.0, 20.0),
        2.0,
        1,
        ViewerTransform::default(),
        no_anim(),
        &mut ops,
    );
    assert_eq!((ops.creates, ops.repaints), (2, 0));
    slots.sync_with_host(
        &mut host,
        (10.0, 20.0),
        2.0,
        1,
        ViewerTransform {
            scale: 2.0,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        },
        no_anim(),
        &mut ops,
    );
    assert_eq!((ops.creates, ops.repaints), (2, 1));
}
