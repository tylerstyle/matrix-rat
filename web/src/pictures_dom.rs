//! DOM layer for browser real message and viewer `<canvas>` pictures and animated
//! `<div class="mr-picture mr-picture-anim"><img>` overlays (`#avatars`).
//!
//! Still frames draw directly from `BitmapStore::get(id)` via `drawImage` (zero RGBA
//! copy into wasm). Animated pictures mount a `blob:` URL backed by a JS `Blob` from
//! `BitmapStore::anim_blob(id)` only when eligible, visible, focused, uncovered, and
//! unzoomed; every destroy, replace, eviction, `release_ids`, `clear`, `pagehide`, and
//! `Shell::stop` clears `src` and revokes the `blob:` URL synchronously.

use matrix_rat_engine::engine::App;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    CanvasRenderingContext2d, Element, HtmlCanvasElement, HtmlElement, HtmlImageElement, Url,
};

use crate::bitmaps::BitmapStore;
use crate::dom;
use crate::pictures::{
    self, AnimContext, BackingScale, PictureBandRects, PictureCanvasKey, PictureGeometry,
    PictureHost, PictureSlotOps, PictureSlots, ViewerTransform,
};

struct CanvasSlot {
    canvas: HtmlCanvasElement,
    geom: PictureGeometry,
    backing: (u32, u32),
}

impl CanvasSlot {
    fn apply_geometry(&mut self, next: PictureGeometry) {
        if self.geom == next {
            return;
        }
        apply_geom_props(&self.canvas.style(), self.geom, next);
        self.geom = next;
    }

    fn destroy(self) {
        // Zero dimensions before detaching so the browser releases the 2D backing store
        // immediately rather than waiting for garbage collection.
        self.canvas.set_width(0);
        self.canvas.set_height(0);
        self.canvas.remove();
    }
}

struct AnimSlot {
    root: HtmlElement,
    img: HtmlImageElement,
    blob_url: Option<String>,
    geom: PictureGeometry,
}

impl AnimSlot {
    fn apply_geometry(&mut self, next: PictureGeometry) {
        if self.geom == next {
            return;
        }
        apply_geom_props(&self.root.style(), self.geom, next);
        self.geom = next;
    }

    fn teardown(&mut self) {
        if let Some(url) = self.blob_url.take() {
            let _ = self.img.remove_attribute("src");
            let _ = Url::revoke_object_url(&url);
        }
        self.root.remove();
    }

    fn destroy(mut self) {
        self.teardown();
    }
}

impl Drop for AnimSlot {
    fn drop(&mut self) {
        self.teardown();
    }
}

enum PictureSlot {
    Still(CanvasSlot),
    Anim(AnimSlot),
}

fn apply_geom_props(
    style: &web_sys::CssStyleDeclaration,
    prev: PictureGeometry,
    next: PictureGeometry,
) {
    if prev.x != next.x {
        let _ = style.set_property("--mr-av-x", &next.x.to_string());
    }
    if prev.y != next.y {
        let _ = style.set_property("--mr-av-y", &next.y.to_string());
    }
    if prev.w != next.w {
        let _ = style.set_property("--mr-av-w", &next.w.to_string());
    }
    if prev.h != next.h {
        let _ = style.set_property("--mr-av-h", &next.h.to_string());
    }
}

struct DomOps<'a> {
    container: &'a Element,
    bitmaps: Option<&'a mut BitmapStore>,
}

impl PictureSlotOps<PictureSlot> for DomOps<'_> {
    fn geometry(slot: &PictureSlot) -> PictureGeometry {
        match slot {
            PictureSlot::Still(s) => s.geom,
            PictureSlot::Anim(a) => a.geom,
        }
    }

    fn backing(slot: &PictureSlot) -> (u32, u32) {
        match slot {
            PictureSlot::Still(s) => s.backing,
            PictureSlot::Anim(_) => (0, 0),
        }
    }

    fn apply_geometry(&mut self, slot: &mut PictureSlot, geom: PictureGeometry) {
        match slot {
            PictureSlot::Still(s) => s.apply_geometry(geom),
            PictureSlot::Anim(a) => a.apply_geometry(geom),
        }
    }

    fn create<H: PictureHost>(
        &mut self,
        _host: &H,
        key: PictureCanvasKey,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> Option<PictureSlot> {
        let bitmaps = self.bitmaps.as_deref_mut()?;
        let document = dom::document()?;
        if key.playing
            && let Some(slot) = create_anim_slot(self.container, &document, bitmaps, key, geom)
        {
            bitmaps.touch_anim_blob(key.id);
            return Some(PictureSlot::Anim(slot));
        }

        let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        let Some(backing) = paint_canvas(&canvas, bitmaps, key, geom, scale, viewer_transform)
        else {
            canvas.set_width(0);
            canvas.set_height(0);
            return None;
        };

        let classes = canvas.class_list();
        let kind_class = if key.is_viewer {
            "mr-picture-viewer"
        } else {
            "mr-picture-inline"
        };
        let _ = classes.add_2("mr-picture", kind_class);

        let style = canvas.style();
        let _ = style.set_property("--mr-av-x", &geom.x.to_string());
        let _ = style.set_property("--mr-av-y", &geom.y.to_string());
        let _ = style.set_property("--mr-av-w", &geom.w.to_string());
        let _ = style.set_property("--mr-av-h", &geom.h.to_string());

        if self.container.append_child(&canvas).is_err() {
            canvas.set_width(0);
            canvas.set_height(0);
            return None;
        }
        Some(PictureSlot::Still(CanvasSlot {
            canvas,
            geom,
            backing,
        }))
    }

    fn repaint<H: PictureHost>(
        &mut self,
        slot: &mut PictureSlot,
        _host: &H,
        key: PictureCanvasKey,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> bool {
        let PictureSlot::Still(canvas_slot) = slot else {
            return true;
        };
        let Some(bitmaps) = self.bitmaps.as_deref() else {
            return false;
        };
        match paint_canvas(
            &canvas_slot.canvas,
            bitmaps,
            key,
            geom,
            scale,
            viewer_transform,
        ) {
            Some(backing) => {
                canvas_slot.backing = backing;
                true
            }
            None => false,
        }
    }

    fn destroy(&mut self, slot: PictureSlot) {
        match slot {
            PictureSlot::Still(s) => s.destroy(),
            PictureSlot::Anim(a) => a.destroy(),
        }
    }
}

fn create_anim_slot(
    container: &Element,
    document: &web_sys::Document,
    bitmaps: &BitmapStore,
    key: PictureCanvasKey,
    geom: PictureGeometry,
) -> Option<AnimSlot> {
    let blob = bitmaps.anim_blob(key.id)?;
    let url = Url::create_object_url_with_blob(blob).ok()?;
    let root: HtmlElement = document
        .create_element("div")
        .ok()?
        .dyn_into()
        .ok()
        .or_else(|| {
            let _ = Url::revoke_object_url(&url);
            None
        })?;
    let img: HtmlImageElement = document
        .create_element("img")
        .ok()?
        .dyn_into()
        .ok()
        .or_else(|| {
            let _ = Url::revoke_object_url(&url);
            None
        })?;
    let kind_class = if key.is_viewer {
        "mr-picture-viewer"
    } else {
        "mr-picture-inline"
    };
    let _ = root
        .class_list()
        .add_3("mr-picture", "mr-picture-anim", kind_class);
    let _ = img.class_list().add_1("mr-picture-anim-img");
    let _ = img.set_attribute("alt", "");
    let _ = img.set_attribute("draggable", "false");
    img.set_src(&url);

    let style = root.style();
    let _ = style.set_property("--mr-av-x", &geom.x.to_string());
    let _ = style.set_property("--mr-av-y", &geom.y.to_string());
    let _ = style.set_property("--mr-av-w", &geom.w.to_string());
    let _ = style.set_property("--mr-av-h", &geom.h.to_string());
    let _ = style.set_property("--mr-av-skip", &key.skip.to_string());
    let _ = style.set_property("--mr-av-total-h", &key.total_rows.to_string());

    if root.append_child(&img).is_err() || container.append_child(&root).is_err() {
        let _ = img.remove_attribute("src");
        let _ = Url::revoke_object_url(&url);
        root.remove();
        return None;
    }
    Some(AnimSlot {
        root,
        img,
        blob_url: Some(url),
        geom,
    })
}

pub(crate) struct PictureLayer {
    container: Element,
    state: PictureSlots<PictureSlot>,
}

impl PictureLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let container = dom::element("avatars").ok_or("no #avatars")?;
        Ok(Self {
            container,
            state: PictureSlots::default(),
        })
    }

    /// Mirrors `app.picture_placements()` into `#avatars` at the current `(cell_size, dpr)`,
    /// skipping all DOM work when neither placements nor backing scale nor viewer transform
    /// nor animation eligibility changed.
    #[expect(clippy::too_many_arguments, reason = "per-frame browser sync snapshot")]
    pub(crate) fn sync(
        &mut self,
        app: &mut App,
        bitmaps: &mut BitmapStore,
        cell_size: (f32, f32),
        dpr: f64,
        theme_rev: u64,
        viewer_transform: ViewerTransform,
        animate_allowed: bool,
    ) {
        let anim_rev = bitmaps.anim_rev();
        // Snapshot eligible animation IDs before passing `&mut bitmaps` into `DomOps`.
        let anim_ids: Vec<u64> = if animate_allowed {
            app.picture_placements()
                .iter()
                .filter(|p| p.plays && bitmaps.has_anim_blob(p.id))
                .map(|p| p.id)
                .collect()
        } else {
            Vec::new()
        };
        let has_anim_cached = |id: u64| anim_ids.contains(&id);
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: Some(bitmaps),
        };
        let _ = self.state.sync_with_host(
            app,
            cell_size,
            dpr,
            theme_rev,
            viewer_transform,
            AnimContext {
                allowed: animate_allowed,
                rev: anim_rev,
                has_anim: &has_anim_cached,
            },
            &mut ops,
        );
    }

    /// Whether `dpr` differs from the backing scale last synced while picture canvases are
    /// visible.
    pub(crate) fn dpr_changed(&self, dpr: f64) -> bool {
        self.state.dpr_changed(dpr)
    }

    /// Destroys every picture `<canvas>` / animated `<img>` whose bitmap `id` is in `ids`
    /// immediately so backing buffers and `blob:` URLs release before closing `ImageBitmap`s.
    pub(crate) fn release_ids(&mut self, ids: &[u64]) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: None,
        };
        self.state.release_ids(ids, &mut ops);
    }

    /// Destroys only animated `<img>` overlays for `ids` (after `AnimBlobCache` eviction).
    pub(crate) fn release_anim_ids(&mut self, ids: &[u64]) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: None,
        };
        self.state.release_anim_ids(ids, &mut ops);
    }

    /// Destroys all active animated `<img>` overlays immediately (e.g. on `pagehide`).
    pub(crate) fn release_all_anims(&mut self) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: None,
        };
        self.state.release_all_anims(&mut ops);
    }

    /// Removes every picture `<canvas>` / animated `<img>` and releases all buffers and URLs.
    pub(crate) fn clear(&mut self) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: None,
        };
        self.state.clear(&mut ops);
    }
}

fn paint_canvas(
    canvas: &HtmlCanvasElement,
    bitmaps: &BitmapStore,
    key: PictureCanvasKey,
    geom: PictureGeometry,
    scale: BackingScale,
    viewer_transform: ViewerTransform,
) -> Option<(u32, u32)> {
    let bitmap = bitmaps.get(key.id)?;
    let (bw, bh) = (bitmap.width(), bitmap.height());
    let rects = if key.is_viewer {
        let zoom_str = format!("{:.2}", viewer_transform.scale.clamp(1.0, 5.0));
        if canvas.get_attribute("data-zoom").as_deref() != Some(&zoom_str) {
            let _ = canvas.set_attribute("data-zoom", &zoom_str);
        }
        pictures::viewer_zoomed_rects(bw, bh, geom.w, geom.h, scale, viewer_transform)?
    } else {
        pictures::picture_band_rects(bw, bh, geom.w, geom.h, key.skip, key.total_rows, scale)?
    };

    if canvas.width() != rects.canvas_w {
        canvas.set_width(rects.canvas_w);
    }
    if canvas.height() != rects.canvas_h {
        canvas.set_height(rects.canvas_h);
    }
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    ctx.clear_rect(
        0.0,
        0.0,
        f64::from(rects.canvas_w),
        f64::from(rects.canvas_h),
    );
    ctx.set_image_smoothing_enabled(true);
    let _ = js_sys::Reflect::set(
        ctx.as_ref(),
        &JsValue::from_str("imageSmoothingQuality"),
        &JsValue::from_str("high"),
    );

    if rects.non_empty {
        ctx.draw_image_with_image_bitmap_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
            bitmap, rects.sx, rects.sy, rects.sw, rects.sh, rects.dx, rects.dy, rects.dw, rects.dh,
        )
        .ok()?;
    }

    if key.play_mark && pictures::play_mark_visible(key.skip, geom.w, geom.h, key.total_rows) {
        paint_play_mark(&ctx, geom, scale, rects);
    }
    if key.gif_badge && pictures::gif_badge_visible(key.skip, geom.w, geom.h, key.total_rows) {
        paint_gif_badge(&ctx, geom, scale, rects);
    }

    Some((rects.canvas_w, rects.canvas_h))
}

fn theme_prop(name: &str, fallback: &str) -> String {
    dom::document()
        .and_then(|doc| doc.document_element())
        .and_then(|el| el.dyn_into::<HtmlElement>().ok())
        .and_then(|root| root.style().get_property_value(name).ok())
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

fn paint_round_pill(
    ctx: &CanvasRenderingContext2d,
    bx: f64,
    by: f64,
    badge_w: f64,
    badge_h: f64,
    radius: f64,
    bg: &str,
) {
    ctx.begin_path();
    ctx.move_to(bx + radius, by);
    let _ = ctx.arc_to(bx + badge_w, by, bx + badge_w, by + badge_h, radius);
    let _ = ctx.arc_to(bx + badge_w, by + badge_h, bx, by + badge_h, radius);
    let _ = ctx.arc_to(bx, by + badge_h, bx, by, radius);
    let _ = ctx.arc_to(bx, by, bx + badge_w, by, radius);
    ctx.close_path();
    ctx.set_fill_style_str(bg);
    ctx.fill();
}

fn paint_play_mark(
    ctx: &CanvasRenderingContext2d,
    geom: PictureGeometry,
    scale: BackingScale,
    rects: PictureBandRects,
) {
    let Some(pictures::PlayBadge {
        x: bx,
        y: by,
        w: badge_w,
        h: badge_h,
        radius,
    }) = pictures::play_badge(geom, scale, rects)
    else {
        return;
    };

    let bg = theme_prop("--mr-primary", "#7e9cd8");
    let fg = theme_prop("--mr-on-primary", "#16161d");

    ctx.save();
    paint_round_pill(ctx, bx, by, badge_w, badge_h, radius, &bg);

    // Centered ▶ triangle.
    let cx = bx + badge_w * 0.52;
    let cy = by + badge_h * 0.5;
    let tri_h = badge_h * 0.46;
    let tri_w = tri_h * 0.9;
    ctx.begin_path();
    ctx.move_to(cx - tri_w * 0.45, cy - tri_h * 0.5);
    ctx.line_to(cx + tri_w * 0.55, cy);
    ctx.line_to(cx - tri_w * 0.45, cy + tri_h * 0.5);
    ctx.close_path();
    ctx.set_fill_style_str(&fg);
    ctx.fill();
    ctx.restore();
}

fn paint_gif_badge(
    ctx: &CanvasRenderingContext2d,
    geom: PictureGeometry,
    scale: BackingScale,
    rects: PictureBandRects,
) {
    let Some(pictures::GifBadge {
        x: bx,
        y: by,
        w: badge_w,
        h: badge_h,
        radius,
        font_px,
    }) = pictures::gif_badge_rect(geom, scale, rects)
    else {
        return;
    };

    let bg = theme_prop("--mr-primary", "#7e9cd8");
    let fg = theme_prop("--mr-on-primary", "#16161d");

    ctx.save();
    paint_round_pill(ctx, bx, by, badge_w, badge_h, radius, &bg);
    ctx.set_fill_style_str(&fg);
    ctx.set_font(&format!("700 {font_px:.1}px monospace"));
    ctx.set_text_align("center");
    ctx.set_text_baseline("middle");
    let _ = ctx.fill_text("GIF", bx + badge_w * 0.5, by + badge_h * 0.54);
    ctx.restore();
}
