use super::*;

fn inline(id: u64, x: u16, y: u16, w: u16, h: u16, skip: u16, total: u16) -> PicturePlacement {
    PicturePlacement {
        id,
        anim_id: None,
        x,
        y,
        width: w,
        height: h,
        skip,
        total_rows: total,
        kind: PictureKind::Inline { play_mark: false },
        plays: false,
        gif_badge: false,
    }
}

fn no_anim<'a>() -> AnimContext<'a> {
    static NO: fn(u64) -> bool = |_| false;
    AnimContext {
        allowed: false,
        rev: 0,
        has_anim: &NO,
    }
}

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

fn geometry(w: u16, h: u16) -> PictureGeometry {
    PictureGeometry {
        x: 0,
        y: 0,
        w,
        h,
        skip: 0,
        total_rows: h,
    }
}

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

struct FakeHost {
    placements: Vec<PicturePlacement>,
    sizes: HashMap<u64, (u32, u32)>,
    failed: Vec<u64>,
    succeeded: Vec<u64>,
}

impl PictureHost for FakeHost {
    fn picture_placements(&self) -> &[PicturePlacement] {
        &self.placements
    }
    fn bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
        self.sizes.get(&id).copied()
    }
    fn report_picture_canvas_failed(&mut self, id: u64) {
        self.failed.push(id);
    }
    fn report_picture_canvas_ok(&mut self, id: u64) {
        self.succeeded.push(id);
    }
}

#[derive(Clone)]
struct FakeSlot {
    geom: PictureGeometry,
    backing: (u32, u32),
    still_id: u64,
}

#[derive(Default)]
struct FakeOps {
    creates: usize,
    repaints: usize,
    geom_updates: usize,
    destroys: usize,
    fail_id: Option<u64>,
    pinned_calls: Vec<Vec<u64>>,
}

impl PictureSlotOps<FakeSlot> for FakeOps {
    fn geometry(slot: &FakeSlot) -> PictureGeometry {
        slot.geom
    }
    fn backing(slot: &FakeSlot) -> (u32, u32) {
        slot.backing
    }
    fn still_id(slot: &FakeSlot) -> u64 {
        slot.still_id
    }
    fn apply_geometry(&mut self, slot: &mut FakeSlot, geom: PictureGeometry) {
        if slot.geom != geom {
            slot.geom = geom;
            self.geom_updates += 1;
        }
    }
    fn create<H: PictureHost>(
        &mut self,
        host: &H,
        key: PictureCanvasKey,
        still_id: u64,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> Option<FakeSlot> {
        if self.fail_id == Some(still_id) {
            return None;
        }
        let (sw, sh) = host.bitmap_size(still_id)?;
        let r = if key.is_viewer {
            viewer_zoomed_rects(sw, sh, geom.w, geom.h, scale, viewer_transform)?
        } else {
            picture_band_rects(sw, sh, geom.w, geom.h, geom.skip, geom.total_rows, scale)?
        };
        self.creates += 1;
        Some(FakeSlot {
            geom,
            backing: (r.canvas_w, r.canvas_h),
            still_id,
        })
    }
    fn repaint<H: PictureHost>(
        &mut self,
        slot: &mut FakeSlot,
        host: &H,
        key: PictureCanvasKey,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> bool {
        if self.fail_id == Some(slot.still_id) {
            return false;
        }
        let Some((sw, sh)) = host.bitmap_size(slot.still_id) else {
            return false;
        };
        let Some(r) = (if key.is_viewer {
            viewer_zoomed_rects(sw, sh, geom.w, geom.h, scale, viewer_transform)
        } else {
            picture_band_rects(sw, sh, geom.w, geom.h, geom.skip, geom.total_rows, scale)
        }) else {
            return false;
        };
        slot.backing = (r.canvas_w, r.canvas_h);
        self.repaints += 1;
        true
    }
    fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
        self.pinned_calls.push(anim_ids.to_vec());
    }
    fn destroy(&mut self, _slot: FakeSlot) {
        self.destroys += 1;
    }
}

#[test]
fn keyed_reconciliation_reuses_on_scroll_repaints_on_clip_and_destroys_on_failure() {
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![inline(10, 26, 10, 20, 8, 0, 8)],
        sizes: HashMap::from([(10, (400, 300)), (20, (400, 300))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let id = ViewerTransform::default();

    // Frame 1: create 1 slot.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
    assert_eq!(slots.len(), 1);
    assert_eq!(ops.creates, 1);
    assert_eq!(host.succeeded, vec![10]);

    // Frame 2: steady frame -> 0 DOM operations.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
    assert_eq!(
        (ops.creates, ops.repaints, ops.geom_updates, ops.destroys),
        (1, 0, 0, 0)
    );

    // Frame 3: whole picture scrolled up 3 rows -> updates CSS vars only, 0 repaints.
    host.placements = vec![inline(10, 26, 7, 20, 8, 0, 8)];
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
    assert_eq!(
        (ops.creates, ops.repaints, ops.geom_updates, ops.destroys),
        (1, 0, 1, 0)
    );

    // Frame 4: clipped at top (skip = 2, h = 6) -> key changes, recreates band.
    host.placements = vec![inline(10, 26, 1, 20, 6, 2, 8)];
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
    assert_eq!((ops.creates, ops.repaints, ops.destroys), (2, 0, 1));

    // Frame 5: duplicate picture 20 fails -> destroys ALL slots of id 20 and reports failure.
    ops.fail_id = Some(20);
    host.placements = vec![
        inline(20, 26, 2, 20, 4, 0, 4),
        inline(20, 26, 10, 20, 4, 0, 4),
    ];
    let failed = slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
    assert_eq!(failed, vec![20]);
    assert_eq!(host.failed, vec![20]);
    assert_eq!(slots.len(), 0);
    assert!(!slots.contains_id(20));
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

#[test]
fn release_ids_destroys_only_matching_slots_and_resyncs_cleanly() {
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![
            inline(10, 26, 2, 20, 6, 0, 6),
            inline(20, 26, 10, 20, 6, 0, 6),
        ],
        sizes: HashMap::from([(10, (400, 300)), (20, (400, 300))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let ident = ViewerTransform::default();
    slots.sync_with_host(&mut host, (9.0, 18.0), 2.0, 1, ident, no_anim(), &mut ops);
    assert_eq!(slots.len(), 2);
    assert_eq!(ops.destroys, 0);

    // Fast room leave releases inline picture 10 before the next animation frame draws.
    slots.release_ids(&[10], &mut ops);
    assert_eq!(slots.len(), 1);
    assert!(!slots.contains_id(10));
    assert!(slots.contains_id(20));
    assert_eq!(ops.destroys, 1);

    // Next frame only carries remaining picture 20: steady, zero extra DOM churn.
    host.placements = vec![inline(20, 26, 10, 20, 6, 0, 6)];
    slots.sync_with_host(&mut host, (9.0, 18.0), 2.0, 1, ident, no_anim(), &mut ops);
    assert_eq!((ops.creates, ops.destroys), (2, 1));

    // Re-entering a room that places 10 again creates it cleanly.
    host.placements = vec![
        inline(10, 26, 2, 20, 6, 0, 6),
        inline(20, 26, 10, 20, 6, 0, 6),
    ];
    slots.sync_with_host(&mut host, (9.0, 18.0), 2.0, 1, ident, no_anim(), &mut ops);
    assert_eq!(slots.len(), 2);
    assert_eq!(ops.creates, 3);
}

#[test]
fn gif_badge_geometry_fits_or_is_left_out_and_playing_swaps_cleanly() {
    let scale = BackingScale::new(9.0, 18.0, 2.0);
    // Tiny thumbnail declared large never panics.
    let tiny = picture_band_rects(8, 8, 40, 12, 0, 12, scale).unwrap();
    assert_eq!(gif_badge_rect(geometry(40, 12), scale, tiny), None);
    // Ordinary animated thumbnail gets a bottom-right GIF badge.
    let normal = picture_band_rects(320, 180, 40, 12, 0, 12, scale).unwrap();
    assert!(gif_badge_visible(0, 40, 12, 12));
    let badge = gif_badge_rect(geometry(40, 12), scale, normal).expect("gif badge");
    assert!(badge.w >= 24.0 && badge.h >= 10.0);
    assert!(badge.x + badge.w <= f64::from(normal.canvas_w) + 1e-9);
    assert!(badge.y + badge.h <= f64::from(normal.canvas_h) + 1e-9);

    // Playing flips cleanly on focus/hidden, anim_rev, and viewer zoom without churn on steady frames.
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![PicturePlacement {
            id: 77,
            anim_id: Some(770),
            x: 1,
            y: 1,
            width: 20,
            height: 10,
            skip: 0,
            total_rows: 10,
            kind: PictureKind::Viewer,
            plays: true,
            gif_badge: false,
        }],
        sizes: HashMap::from([(77, (240, 160))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let has_blob = |aid: u64| aid == 770;
    let ident = ViewerTransform::default();
    let anim_on = AnimContext {
        allowed: true,
        rev: 1,
        has_anim: &has_blob,
    };
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
    assert_eq!((ops.creates, ops.destroys), (1, 0));
    assert!(slots.slots.keys().all(|k| k.playing));

    // Steady frame -> zero DOM operations.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
    assert_eq!((ops.creates, ops.destroys, ops.repaints), (1, 0, 0));

    // Zoom in viewer -> swaps animated slot back to still canvas.
    let zoomed = ViewerTransform {
        scale: 2.0,
        pan_x_css: 0.0,
        pan_y_css: 0.0,
    };
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, zoomed, anim_on, &mut ops);
    assert_eq!((ops.creates, ops.destroys), (2, 1));
    assert!(slots.slots.keys().all(|k| !k.playing));

    // Return to 1x -> swaps back to animated slot.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
    assert_eq!((ops.creates, ops.destroys), (3, 2));
    assert!(slots.slots.keys().all(|k| k.playing));

    // Background/hidden -> destroys animated slot, mounts still canvas.
    let anim_off = AnimContext {
        allowed: false,
        rev: 1,
        has_anim: &has_blob,
    };
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_off, &mut ops);
    assert_eq!((ops.creates, ops.destroys), (4, 3));
    assert!(slots.slots.keys().all(|k| !k.playing));

    // Re-allow -> animates again; release_all_anims tears down cleanly.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
    assert!(slots.slots.keys().all(|k| k.playing));
    slots.release_all_anims(&mut ops);
    assert_eq!(slots.len(), 0);
}

#[test]
fn release_anim_ids_remounts_still_canvas_when_anim_rev_already_bumped() {
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![PicturePlacement {
            id: 88,
            anim_id: Some(880),
            x: 1,
            y: 1,
            width: 20,
            height: 10,
            skip: 0,
            total_rows: 10,
            kind: PictureKind::Inline { play_mark: false },
            plays: true,
            gif_badge: false,
        }],
        sizes: HashMap::from([(88, (240, 160))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let ident = ViewerTransform::default();
    let has_88 = |aid: u64| aid == 880;
    slots.sync_with_host(
        &mut host,
        (9.0, 18.0),
        1.0,
        1,
        ident,
        AnimContext {
            allowed: true,
            rev: 5,
            has_anim: &has_88,
        },
        &mut ops,
    );
    assert_eq!((ops.creates, ops.destroys), (1, 0));
    assert!(
        slots
            .slots
            .keys()
            .all(|k| k.anim_id == Some(880) && k.playing)
    );

    // Mimic `BitmapStore::insert_anim_blob` bumping `anim_rev` 5 -> 6 and evicting 880.
    slots.release_anim_ids(&[880], &mut ops);
    assert_eq!(slots.len(), 0);
    assert_eq!(ops.destroys, 1);

    let no_88 = |_aid: u64| false;
    slots.sync_with_host(
        &mut host,
        (9.0, 18.0),
        1.0,
        1,
        ident,
        AnimContext {
            allowed: true,
            rev: 6,
            has_anim: &no_88,
        },
        &mut ops,
    );
    assert_eq!(slots.len(), 1);
    assert_eq!(ops.creates, 2);
    assert!(slots.slots.keys().any(|k| k.id == 88 && !k.playing));
}

#[test]
fn release_all_anims_remounts_all_placements_as_still_when_disallowed() {
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![
            PicturePlacement {
                id: 1,
                anim_id: Some(101),
                x: 1,
                y: 1,
                width: 20,
                height: 8,
                skip: 0,
                total_rows: 8,
                kind: PictureKind::Inline { play_mark: false },
                plays: true,
                gif_badge: false,
            },
            PicturePlacement {
                id: 2,
                anim_id: Some(102),
                x: 1,
                y: 10,
                width: 20,
                height: 8,
                skip: 0,
                total_rows: 8,
                kind: PictureKind::Inline { play_mark: false },
                plays: true,
                gif_badge: false,
            },
        ],
        sizes: HashMap::from([(1, (240, 160)), (2, (240, 160))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let ident = ViewerTransform::default();
    let has_both = |aid: u64| aid == 101 || aid == 102;
    slots.sync_with_host(
        &mut host,
        (9.0, 18.0),
        1.0,
        1,
        ident,
        AnimContext {
            allowed: true,
            rev: 3,
            has_anim: &has_both,
        },
        &mut ops,
    );
    assert_eq!(slots.len(), 2);
    assert!(slots.slots.keys().all(|k| k.playing));

    slots.release_all_anims(&mut ops);
    assert_eq!(slots.len(), 0);
    assert_eq!(ops.destroys, 2);

    slots.sync_with_host(
        &mut host,
        (9.0, 18.0),
        1.0,
        1,
        ident,
        AnimContext {
            allowed: false,
            rev: 3,
            has_anim: &has_both,
        },
        &mut ops,
    );
    assert_eq!(slots.len(), 2);
    assert_eq!(ops.creates, 4);
    assert!(slots.slots.keys().any(|k| k.id == 1 && !k.playing));
    assert!(slots.slots.keys().any(|k| k.id == 2 && !k.playing));
}

#[test]
fn playing_slot_reuses_across_clipped_scroll_rows_and_bitmap_reload() {
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![PicturePlacement {
            id: 10,
            anim_id: Some(500),
            x: 4,
            y: 0,
            width: 20,
            height: 8,
            skip: 0,
            total_rows: 8,
            kind: PictureKind::Inline { play_mark: false },
            plays: true,
            gif_badge: false,
        }],
        sizes: HashMap::from([(10, (240, 160)), (11, (240, 160))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let ident = ViewerTransform::default();
    let has_500 = |aid: u64| aid == 500;
    let anim = AnimContext {
        allowed: true,
        rev: 1,
        has_anim: &has_500,
    };

    // Initial mount creates 1 slot and pins anim_id 500.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
    assert_eq!((ops.creates, ops.destroys, ops.geom_updates), (1, 0, 0));
    assert_eq!(ops.pinned_calls, vec![vec![500]]);

    // Steady frame: zero extra pin updates or DOM work.
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
    assert_eq!(ops.pinned_calls.len(), 1);

    // Scroll row-by-row across the top edge (skip 1..6, height 7..2) and bottom edge.
    for skip in 1..=6u16 {
        let h = 8 - skip;
        host.placements[0].skip = skip;
        host.placements[0].height = h;
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
    }
    assert_eq!((ops.creates, ops.destroys), (1, 0));
    assert_eq!(ops.geom_updates, 6);
    assert_eq!(ops.pinned_calls.len(), 1);

    // Bottom clip edge (skip = 0, height = 7..2, y moving down).
    for h in (2..=7u16).rev() {
        host.placements[0].skip = 0;
        host.placements[0].y = 20 - h;
        host.placements[0].height = h;
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
    }
    assert_eq!((ops.creates, ops.destroys), (1, 0));
    assert_eq!(ops.geom_updates, 12);

    // Releasing still bitmap 10 and reloading as bitmap 11 keeps the playing slot alive.
    slots.release_ids(&[10], &mut ops);
    assert_eq!(slots.len(), 1);
    assert_eq!((ops.creates, ops.destroys), (1, 0));
    host.placements[0].id = 11;
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
    assert_eq!((ops.creates, ops.destroys), (1, 0));

    // Room switch releases bitmap 11 and next frame has empty placements: must destroy
    // the retained playing slot and unpin anim_id 500 even though `last_placements` was
    // emptied by `release_ids`.
    slots.release_ids(&[11], &mut ops);
    host.placements.clear();
    slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
    assert_eq!(slots.len(), 0);
    assert_eq!((ops.creates, ops.destroys), (1, 1));
    assert_eq!(ops.pinned_calls.last(), Some(&vec![]));
}

#[test]
fn paused_placements_stay_pinned_and_avoid_evict_refetch_loop() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::bitmaps::AnimBlobCache;

    // 1. With `allowed: false`, placed anim_ids with blobs stay pinned, and
    //    `release_all_anims` leaves pins intact.
    let mut slots = PictureSlots::default();
    let mut ops = FakeOps::default();
    let mut host = FakeHost {
        placements: vec![
            PicturePlacement {
                id: 1,
                anim_id: Some(101),
                x: 1,
                y: 1,
                width: 20,
                height: 8,
                skip: 0,
                total_rows: 8,
                kind: PictureKind::Inline { play_mark: false },
                plays: true,
                gif_badge: false,
            },
            PicturePlacement {
                id: 2,
                anim_id: Some(102),
                x: 1,
                y: 10,
                width: 20,
                height: 8,
                skip: 0,
                total_rows: 8,
                kind: PictureKind::Inline { play_mark: false },
                plays: true,
                gif_badge: false,
            },
            PicturePlacement {
                id: 3,
                anim_id: Some(103),
                x: 1,
                y: 19,
                width: 20,
                height: 8,
                skip: 0,
                total_rows: 8,
                kind: PictureKind::Inline { play_mark: false },
                plays: false,
                gif_badge: true,
            },
        ],
        sizes: HashMap::from([(1, (240, 160)), (2, (240, 160)), (3, (240, 160))]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let has_101_102 = |aid: u64| aid == 101 || aid == 102;
    let ident = ViewerTransform::default();
    slots.sync_with_host(
        &mut host,
        (9.0, 18.0),
        1.0,
        1,
        ident,
        AnimContext {
            allowed: true,
            rev: 1,
            has_anim: &has_101_102,
        },
        &mut ops,
    );
    assert_eq!(ops.pinned_calls, vec![vec![101, 102]]);
    slots.release_all_anims(&mut ops);
    assert_eq!(
        ops.pinned_calls,
        vec![vec![101, 102]],
        "release_all_anims must leave pins intact"
    );
    slots.sync_with_host(
        &mut host,
        (9.0, 18.0),
        1.0,
        1,
        ident,
        AnimContext {
            allowed: false,
            rev: 1,
            has_anim: &has_101_102,
        },
        &mut ops,
    );
    assert_eq!(
        ops.pinned_calls,
        vec![vec![101, 102]],
        "allowed: false must keep placed anim_ids with blobs pinned"
    );

    // 2. 50-frame paused loop with real AnimBlobCache(3, 1000) and 4 placed GIFs:
    //    pinned placed IDs refuse eviction so requests stay bounded at 4 (zero loop).
    struct PinnedOps {
        cache: Rc<RefCell<AnimBlobCache<()>>>,
        inner: FakeOps,
    }
    impl PictureSlotOps<FakeSlot> for PinnedOps {
        fn geometry(slot: &FakeSlot) -> PictureGeometry {
            slot.geom
        }
        fn backing(slot: &FakeSlot) -> (u32, u32) {
            slot.backing
        }
        fn still_id(slot: &FakeSlot) -> u64 {
            slot.still_id
        }
        fn apply_geometry(&mut self, slot: &mut FakeSlot, geom: PictureGeometry) {
            self.inner.apply_geometry(slot, geom);
        }
        fn create<H: PictureHost>(
            &mut self,
            host: &H,
            key: PictureCanvasKey,
            still_id: u64,
            geom: PictureGeometry,
            scale: BackingScale,
            viewer_transform: ViewerTransform,
        ) -> Option<FakeSlot> {
            self.inner
                .create(host, key, still_id, geom, scale, viewer_transform)
        }
        fn repaint<H: PictureHost>(
            &mut self,
            slot: &mut FakeSlot,
            host: &H,
            key: PictureCanvasKey,
            geom: PictureGeometry,
            scale: BackingScale,
            viewer_transform: ViewerTransform,
        ) -> bool {
            self.inner
                .repaint(slot, host, key, geom, scale, viewer_transform)
        }
        fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
            self.cache.borrow_mut().set_pinned(anim_ids);
        }
        fn destroy(&mut self, slot: FakeSlot) {
            self.inner.destroy(slot);
        }
    }

    let cache = Rc::new(RefCell::new(AnimBlobCache::with_limits(3, 1000)));
    let mut paused_slots = PictureSlots::default();
    let mut paused_ops = PinnedOps {
        cache: Rc::clone(&cache),
        inner: FakeOps::default(),
    };
    let mut paused_host = FakeHost {
        placements: (1..=4u64)
            .map(|i| PicturePlacement {
                id: i,
                anim_id: Some(i * 100),
                x: 1,
                y: (i as u16) * 5,
                width: 20,
                height: 4,
                skip: 0,
                total_rows: 4,
                kind: PictureKind::Inline { play_mark: false },
                plays: false,
                gif_badge: true,
            })
            .collect(),
        sizes: HashMap::from([
            (1, (240, 160)),
            (2, (240, 160)),
            (3, (240, 160)),
            (4, (240, 160)),
        ]),
        failed: Vec::new(),
        succeeded: Vec::new(),
    };
    let mut no_room = HashSet::new();
    let mut total_requests = 0usize;
    for _ in 0..50 {
        let rev = cache.borrow().rev();
        let present: Vec<u64> = paused_host
            .placements
            .iter()
            .filter_map(|p| p.anim_id.filter(|&aid| cache.borrow().contains(aid)))
            .collect();
        for p in &mut paused_host.placements {
            let has = p.anim_id.is_some_and(|aid| present.contains(&aid));
            p.plays = has;
            p.gif_badge = !has;
        }
        let has_in_cache = |aid: u64| present.contains(&aid);
        paused_slots.sync_with_host(
            &mut paused_host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: false,
                rev,
                has_anim: &has_in_cache,
            },
            &mut paused_ops,
        );
        let mut to_fetch = Vec::new();
        for p in &paused_host.placements {
            let aid = p.anim_id.unwrap();
            if !cache.borrow().contains(aid) && !no_room.contains(&aid) {
                to_fetch.push(aid);
            }
        }
        if let Some(&aid) = to_fetch.first() {
            total_requests += 1;
            let outcome = cache.borrow_mut().insert(aid, (), 100);
            if !outcome.evicted.is_empty() {
                paused_slots.release_anim_ids(&outcome.evicted, &mut paused_ops);
                no_room.clear();
            }
            if !outcome.stored {
                no_room.insert(aid);
            }
        }
    }
    assert_eq!(cache.borrow().len(), 3);
    assert_eq!(total_requests, 4);
    assert!(cache.borrow().contains(100));
    assert!(cache.borrow().contains(200));
    assert!(cache.borrow().contains(300));
    assert!(!cache.borrow().contains(400));
    assert!(no_room.contains(&400));
    assert_eq!(
        paused_host
            .placements
            .iter()
            .filter(|p| !p.plays && p.gif_badge)
            .count(),
        1
    );
}

#[test]
fn dpr_watch_state_rearms_after_consumed_even_on_a_b_a_transition() {
    let mut watch = DprWatchState::default();
    assert!(watch.needs_arm(2.0));
    watch.mark_armed(2.0);
    assert!(!watch.needs_arm(2.0));
    assert!(watch.needs_arm(1.0));

    watch.on_fired();
    assert!(watch.needs_arm(2.0));
    watch.mark_armed(2.0);
    assert!(!watch.needs_arm(2.0));

    watch.clear();
    assert!(watch.needs_arm(2.0));
}
