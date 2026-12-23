//! DOM layer for browser real message and viewer `<canvas>` pictures and animated
//! `<div class="mr-picture mr-picture-anim"><img>` overlays (`#avatars`).
//!
//! Still frames draw directly from `BitmapStore::get(id)` via `drawImage` (zero RGBA
//! copy into wasm). Animated pictures mount a `blob:` URL backed by a JS `Blob` from
//! `BitmapStore::anim_blob(anim_id)` (keyed by stable per-key `anim_id`, independent of
//! the still bitmap `id`) while keeping a backing still `<canvas>` visible underneath
//! until `load` fires. Every destroy, replace, eviction, `error`, `release_anim_ids`,
//! `release_all_anims`, `clear`, `pagehide`, and `Shell::stop` removes listeners, clears
//! `src`, revokes the `blob:` URL, and zeros/removes any backing `<canvas>` synchronously.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use matrix_rat_engine::engine::App;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    CanvasRenderingContext2d, Element, Event, HtmlCanvasElement, HtmlElement, HtmlImageElement, Url,
};

use crate::bitmaps::BitmapStore;
use crate::dom;
use crate::pictures::{
    self, AnimContext, BackingScale, PictureBandRects, PictureCanvasKey, PictureGeometry,
    PictureHost, PictureSlotOps, PictureSlots, ViewerTransform,
};

struct CanvasSlot {
    canvas: HtmlCanvasElement,
    still_id: u64,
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
        destroy_canvas(self.canvas);
    }
}

fn destroy_canvas(canvas: HtmlCanvasElement) {
    // Zero dimensions before detaching so the browser releases the 2D backing store
    // immediately rather than waiting for garbage collection.
    canvas.set_width(0);
    canvas.set_height(0);
    canvas.remove();
}

struct AnimSlot {
    root: HtmlElement,
    img: HtmlImageElement,
    blob_url: Rc<RefCell<Option<String>>>,
    backing: Rc<RefCell<Option<HtmlCanvasElement>>>,
    backing_still_id: Cell<u64>,
    on_load: Option<Closure<dyn FnMut(Event)>>,
    on_error: Option<Closure<dyn FnMut(Event)>>,
    geom: PictureGeometry,
}

impl AnimSlot {
    fn apply_geometry(&mut self, next: PictureGeometry) {
        if self.geom == next {
            return;
        }
        let style = self.root.style();
        apply_geom_props(&style, self.geom, next);
        if self.geom.skip != next.skip {
            let _ = style.set_property("--mr-av-skip", &next.skip.to_string());
        }
        if self.geom.total_rows != next.total_rows {
            let _ = style.set_property("--mr-av-total-h", &next.total_rows.to_string());
        }
        if let Some(canvas) = self.backing.borrow().as_ref() {
            apply_geom_props(&canvas.style(), self.geom, next);
        }
        self.geom = next;
    }

    fn release_backing_if_in(&mut self, ids: &[u64]) {
        if ids.contains(&self.backing_still_id.get()) {
            if let Some(canvas) = self.backing.borrow_mut().take() {
                destroy_canvas(canvas);
            }
            self.backing_still_id.set(0);
        }
    }

    fn teardown(&mut self) {
        if let Some(cb) = self.on_load.take() {
            let _ = self
                .img
                .remove_event_listener_with_callback("load", cb.as_ref().unchecked_ref());
        }
        if let Some(cb) = self.on_error.take() {
            let _ = self
                .img
                .remove_event_listener_with_callback("error", cb.as_ref().unchecked_ref());
        }
        if let Some(url) = self.blob_url.borrow_mut().take() {
            let _ = self.img.remove_attribute("src");
            let _ = Url::revoke_object_url(&url);
        }
        if let Some(canvas) = self.backing.borrow_mut().take() {
            destroy_canvas(canvas);
        }
        self.backing_still_id.set(0);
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
    on_anim_error: Option<&'a Rc<dyn Fn(u64)>>,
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

    fn still_id(slot: &PictureSlot) -> u64 {
        match slot {
            PictureSlot::Still(s) => s.still_id,
            PictureSlot::Anim(a) => a.backing_still_id.get(),
        }
    }

    fn apply_geometry(&mut self, slot: &mut PictureSlot, geom: PictureGeometry) {
        match slot {
            PictureSlot::Still(s) => s.apply_geometry(geom),
            PictureSlot::Anim(a) => a.apply_geometry(geom),
        }
    }

    fn release_backing_ids(&mut self, slot: &mut PictureSlot, ids: &[u64]) {
        if let PictureSlot::Anim(a) = slot {
            a.release_backing_if_in(ids);
        }
    }

    fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
        if let Some(bitmaps) = self.bitmaps.as_deref_mut() {
            bitmaps.set_pinned_anims(anim_ids);
        }
    }

    fn create<H: PictureHost>(
        &mut self,
        _host: &H,
        key: PictureCanvasKey,
        still_id: u64,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> Option<PictureSlot> {
        let bitmaps = self.bitmaps.as_deref()?;
        let document = dom::document()?;
        if key.playing {
            // Never fall through to a still <canvas> under a `playing: true` key (N3).
            return create_anim_slot(
                self.container,
                &document,
                bitmaps,
                key,
                still_id,
                geom,
                scale,
                viewer_transform,
                self.on_anim_error,
            )
            .map(PictureSlot::Anim);
        }

        let (canvas, backing) = create_still_canvas(
            &document,
            bitmaps,
            still_id,
            key.is_viewer,
            key.play_mark,
            key.gif_badge,
            geom,
            scale,
            viewer_transform,
        )?;
        if self.container.append_child(&canvas).is_err() {
            destroy_canvas(canvas);
            return None;
        }
        Some(PictureSlot::Still(CanvasSlot {
            canvas,
            still_id,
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
            canvas_slot.still_id,
            key.is_viewer,
            key.play_mark,
            key.gif_badge,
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

#[expect(clippy::too_many_arguments, reason = "canvas creation inputs")]
fn create_still_canvas(
    document: &web_sys::Document,
    bitmaps: &BitmapStore,
    still_id: u64,
    is_viewer: bool,
    play_mark: bool,
    gif_badge: bool,
    geom: PictureGeometry,
    scale: BackingScale,
    viewer_transform: ViewerTransform,
) -> Option<(HtmlCanvasElement, (u32, u32))> {
    let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    let Some(backing) = paint_canvas(
        &canvas,
        bitmaps,
        still_id,
        is_viewer,
        play_mark,
        gif_badge,
        geom,
        scale,
        viewer_transform,
    ) else {
        canvas.set_width(0);
        canvas.set_height(0);
        return None;
    };
    let kind_class = if is_viewer {
        "mr-picture-viewer"
    } else {
        "mr-picture-inline"
    };
    let _ = canvas.class_list().add_2("mr-picture", kind_class);
    let style = canvas.style();
    let _ = style.set_property("--mr-av-x", &geom.x.to_string());
    let _ = style.set_property("--mr-av-y", &geom.y.to_string());
    let _ = style.set_property("--mr-av-w", &geom.w.to_string());
    let _ = style.set_property("--mr-av-h", &geom.h.to_string());
    Some((canvas, backing))
}

#[expect(clippy::too_many_arguments, reason = "animated slot creation inputs")]
fn create_anim_slot(
    container: &Element,
    document: &web_sys::Document,
    bitmaps: &BitmapStore,
    key: PictureCanvasKey,
    still_id: u64,
    geom: PictureGeometry,
    scale: BackingScale,
    viewer_transform: ViewerTransform,
    on_anim_error: Option<&Rc<dyn Fn(u64)>>,
) -> Option<AnimSlot> {
    let anim_id = key.anim_id?;
    let blob = bitmaps.anim_blob(anim_id)?;
    // Create DOM elements BEFORE allocating the `blob:` URL so early `?` cannot leak it (N2).
    let root: HtmlElement = document.create_element("div").ok()?.dyn_into().ok()?;
    let img: HtmlImageElement = document.create_element("img").ok()?.dyn_into().ok()?;
    let backing_canvas = (still_id != 0)
        .then(|| {
            create_still_canvas(
                document,
                bitmaps,
                still_id,
                key.is_viewer,
                key.play_mark,
                false,
                geom,
                scale,
                viewer_transform,
            )
            .map(|(canvas, _)| canvas)
        })
        .flatten();
    let url = match Url::create_object_url_with_blob(blob) {
        Ok(url) => url,
        Err(_) => {
            if let Some(canvas) = backing_canvas {
                destroy_canvas(canvas);
            }
            return None;
        }
    };
    let blob_url = Rc::new(RefCell::new(Some(url.clone())));
    let backing = Rc::new(RefCell::new(backing_canvas));
    let backing_still_id = Cell::new(if backing.borrow().is_some() {
        still_id
    } else {
        0
    });

    let kind_class = if key.is_viewer {
        "mr-picture-viewer"
    } else {
        "mr-picture-inline"
    };
    let _ = root.class_list().add_4(
        "mr-picture",
        "mr-picture-anim",
        "mr-picture-anim-loading",
        kind_class,
    );
    let _ = img.class_list().add_1("mr-picture-anim-img");
    let _ = img.set_attribute("alt", "");
    let _ = img.set_attribute("draggable", "false");

    let style = root.style();
    let _ = style.set_property("--mr-av-x", &geom.x.to_string());
    let _ = style.set_property("--mr-av-y", &geom.y.to_string());
    let _ = style.set_property("--mr-av-w", &geom.w.to_string());
    let _ = style.set_property("--mr-av-h", &geom.h.to_string());
    let _ = style.set_property("--mr-av-skip", &geom.skip.to_string());
    let _ = style.set_property("--mr-av-total-h", &geom.total_rows.to_string());

    // Attach `load` and `error` listeners BEFORE setting `img.src` (L3).
    let on_load = {
        let root = root.clone();
        let backing = Rc::clone(&backing);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
            let _ = root.class_list().remove_1("mr-picture-anim-loading");
            if let Some(canvas) = backing.borrow_mut().take() {
                destroy_canvas(canvas);
            }
        });
        img.add_event_listener_with_callback("load", cb.as_ref().unchecked_ref())
            .ok()
            .map(|()| cb)
    };
    let on_error = {
        let root = root.clone();
        let img_el = img.clone();
        let blob_url = Rc::clone(&blob_url);
        let handler = on_anim_error.cloned();
        let cb = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
            let _ = img_el.remove_attribute("src");
            if let Some(old_url) = blob_url.borrow_mut().take() {
                let _ = Url::revoke_object_url(&old_url);
            }
            root.remove();
            if let Some(handler) = &handler {
                handler(anim_id);
            }
        });
        img.add_event_listener_with_callback("error", cb.as_ref().unchecked_ref())
            .ok()
            .map(|()| cb)
    };

    if root.append_child(&img).is_err() {
        if let Some(cb) = on_load {
            let _ = img.remove_event_listener_with_callback("load", cb.as_ref().unchecked_ref());
        }
        if let Some(cb) = on_error {
            let _ = img.remove_event_listener_with_callback("error", cb.as_ref().unchecked_ref());
        }
        if let Some(old_url) = blob_url.borrow_mut().take() {
            let _ = Url::revoke_object_url(&old_url);
        }
        if let Some(canvas) = backing.borrow_mut().take() {
            destroy_canvas(canvas);
        }
        return None;
    }
    if let Some(canvas) = backing.borrow().as_ref()
        && container.append_child(canvas).is_err()
        && let Some(canvas) = backing.borrow_mut().take()
    {
        destroy_canvas(canvas);
        backing_still_id.set(0);
    }
    if container.append_child(&root).is_err() {
        if let Some(cb) = on_load {
            let _ = img.remove_event_listener_with_callback("load", cb.as_ref().unchecked_ref());
        }
        if let Some(cb) = on_error {
            let _ = img.remove_event_listener_with_callback("error", cb.as_ref().unchecked_ref());
        }
        if let Some(old_url) = blob_url.borrow_mut().take() {
            let _ = Url::revoke_object_url(&old_url);
        }
        if let Some(canvas) = backing.borrow_mut().take() {
            destroy_canvas(canvas);
        }
        return None;
    }

    img.set_src(&url);
    if img.complete() && img.natural_width() > 0 {
        let _ = root.class_list().remove_1("mr-picture-anim-loading");
        if let Some(canvas) = backing.borrow_mut().take() {
            destroy_canvas(canvas);
        }
        backing_still_id.set(0);
    }

    Some(AnimSlot {
        root,
        img,
        blob_url,
        backing,
        backing_still_id,
        on_load,
        on_error,
        geom,
    })
}

pub(crate) struct PictureLayer {
    container: Element,
    state: PictureSlots<PictureSlot>,
    on_anim_error: Option<Rc<dyn Fn(u64)>>,
}

impl PictureLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let container = dom::element("avatars").ok_or("no #avatars")?;
        Ok(Self {
            container,
            state: PictureSlots::default(),
            on_anim_error: None,
        })
    }

    pub(crate) fn set_on_anim_error(&mut self, handler: Rc<dyn Fn(u64)>) {
        self.on_anim_error = Some(handler);
    }

    /// Mirrors `app.picture_placements()` into `#avatars` at the current `(cell_size, dpr)`,
    /// updating `bitmaps`'s pinned animation set only when active playing slots change.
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
        let has_anim = |anim_id: u64| bitmaps.has_anim_blob(anim_id);
        // Check `has_anim` through a shared snapshot before taking `&mut` in `DomOps`.
        let playing_anim_ids: Vec<u64> = app
            .picture_placements()
            .iter()
            .filter_map(|p| p.anim_id.filter(|&aid| has_anim(aid)))
            .collect();
        let has_anim_cached = |anim_id: u64| playing_anim_ids.contains(&anim_id);
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: Some(bitmaps),
            on_anim_error: self.on_anim_error.as_ref(),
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

    /// Destroys still picture `<canvas>` slots whose bitmap `id` is in `ids` and drops
    /// matching still backing canvases inside still-loading animated slots.
    pub(crate) fn release_ids(&mut self, ids: &[u64]) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: None,
            on_anim_error: None,
        };
        self.state.release_ids(ids, &mut ops);
    }

    /// Destroys only animated `<img>` overlays for `anim_ids` (after `AnimBlobCache`
    /// eviction or `error`).
    pub(crate) fn release_anim_ids(&mut self, anim_ids: &[u64], bitmaps: &mut BitmapStore) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: Some(bitmaps),
            on_anim_error: None,
        };
        self.state.release_anim_ids(anim_ids, &mut ops);
    }

    /// Destroys all active animated `<img>` overlays immediately (e.g. on `pagehide`).
    pub(crate) fn release_all_anims(&mut self, bitmaps: Option<&mut BitmapStore>) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps,
            on_anim_error: None,
        };
        self.state.release_all_anims(&mut ops);
    }

    /// Removes every picture `<canvas>` / animated `<img>` and releases all buffers and URLs.
    pub(crate) fn clear(&mut self) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: None,
            on_anim_error: None,
        };
        self.state.clear(&mut ops);
    }
}

#[expect(clippy::too_many_arguments, reason = "canvas painting inputs")]
fn paint_canvas(
    canvas: &HtmlCanvasElement,
    bitmaps: &BitmapStore,
    still_id: u64,
    is_viewer: bool,
    play_mark: bool,
    gif_badge: bool,
    geom: PictureGeometry,
    scale: BackingScale,
    viewer_transform: ViewerTransform,
) -> Option<(u32, u32)> {
    let bitmap = bitmaps.get(still_id)?;
    let (bw, bh) = (bitmap.width(), bitmap.height());
    let rects = if is_viewer {
        let zoom_str = format!("{:.2}", viewer_transform.scale.clamp(1.0, 5.0));
        if canvas.get_attribute("data-zoom").as_deref() != Some(&zoom_str) {
            let _ = canvas.set_attribute("data-zoom", &zoom_str);
        }
        pictures::viewer_zoomed_rects(bw, bh, geom.w, geom.h, scale, viewer_transform)?
    } else {
        pictures::picture_band_rects(bw, bh, geom.w, geom.h, geom.skip, geom.total_rows, scale)?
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

    if play_mark && pictures::play_mark_visible(geom.skip, geom.w, geom.h, geom.total_rows) {
        paint_play_mark(&ctx, geom, scale, rects);
    }
    if gif_badge && pictures::gif_badge_visible(geom.skip, geom.w, geom.h, geom.total_rows) {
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
