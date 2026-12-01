//! DOM layer for browser real message and viewer `<canvas>` pictures (`#avatars`).
//!
//! Draws one `<canvas class="mr-picture ...">` per active [`PicturePlacement`] directly
//! from `BitmapStore::get(id)` via `drawImage(bitmap, sx, sy, sw, sh, dx, dy, dw, dh)`
//! (zero `ImageData`, zero RGBA copy into wasm), positions it via `--mr-av-x/y/w/h` CSSOM
//! properties (no inline `style="..."` attributes and no `blob:`/`data:` URLs), zeroes
//! backing buffers on removal/eviction/clear, paints video play badges directly in the
//! canvas, and reports failures/successes back to `App`.

use matrix_rat_engine::engine::App;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, Element, HtmlCanvasElement, HtmlElement};

use crate::avatars::BackingScale;
use crate::bitmaps::BitmapStore;
use crate::dom;
use crate::pictures::{
    self, PictureBandRects, PictureCanvasKey, PictureGeometry, PictureHost, PictureSlotOps,
    PictureSlots, ViewerTransform,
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
        let style = self.canvas.style();
        if self.geom.x != next.x {
            let _ = style.set_property("--mr-av-x", &next.x.to_string());
        }
        if self.geom.y != next.y {
            let _ = style.set_property("--mr-av-y", &next.y.to_string());
        }
        if self.geom.w != next.w {
            let _ = style.set_property("--mr-av-w", &next.w.to_string());
        }
        if self.geom.h != next.h {
            let _ = style.set_property("--mr-av-h", &next.h.to_string());
        }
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

struct DomOps<'a> {
    container: &'a Element,
    bitmaps: Option<&'a BitmapStore>,
}

impl PictureSlotOps<CanvasSlot> for DomOps<'_> {
    fn geometry(slot: &CanvasSlot) -> PictureGeometry {
        slot.geom
    }

    fn backing(slot: &CanvasSlot) -> (u32, u32) {
        slot.backing
    }

    fn apply_geometry(&mut self, slot: &mut CanvasSlot, geom: PictureGeometry) {
        slot.apply_geometry(geom);
    }

    fn create<H: PictureHost>(
        &mut self,
        _host: &H,
        key: PictureCanvasKey,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> Option<CanvasSlot> {
        let bitmaps = self.bitmaps?;
        let document = dom::document()?;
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
        Some(CanvasSlot {
            canvas,
            geom,
            backing,
        })
    }

    fn repaint<H: PictureHost>(
        &mut self,
        slot: &mut CanvasSlot,
        _host: &H,
        key: PictureCanvasKey,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> bool {
        let Some(bitmaps) = self.bitmaps else {
            return false;
        };
        match paint_canvas(&slot.canvas, bitmaps, key, geom, scale, viewer_transform) {
            Some(backing) => {
                slot.backing = backing;
                true
            }
            None => false,
        }
    }

    fn destroy(&mut self, slot: CanvasSlot) {
        slot.destroy();
    }
}

pub(crate) struct PictureLayer {
    container: Element,
    state: PictureSlots<CanvasSlot>,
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
    /// skipping all DOM work when neither placements nor backing scale nor viewer transform changed.
    pub(crate) fn sync(
        &mut self,
        app: &mut App,
        bitmaps: &BitmapStore,
        cell_size: (f32, f32),
        dpr: f64,
        theme_rev: u64,
        viewer_transform: ViewerTransform,
    ) {
        let mut ops = DomOps {
            container: &self.container,
            bitmaps: Some(bitmaps),
        };
        let _ =
            self.state
                .sync_with_host(app, cell_size, dpr, theme_rev, viewer_transform, &mut ops);
    }

    /// Whether `dpr` differs from the backing scale last synced while picture canvases are
    /// visible.
    pub(crate) fn dpr_changed(&self, dpr: f64) -> bool {
        self.state.dpr_changed(dpr)
    }

    /// Removes every picture `<canvas>` and releases all 2D backing buffers immediately.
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

    canvas.set_width(rects.canvas_w);
    canvas.set_height(rects.canvas_h);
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

fn paint_play_mark(
    ctx: &CanvasRenderingContext2d,
    geom: PictureGeometry,
    scale: BackingScale,
    rects: PictureBandRects,
) {
    let cw = f64::from(scale.cell_w()).max(1.0);
    let ch = f64::from(scale.cell_h()).max(1.0);
    let dpr = scale.dpr();
    let vis_w = f64::from(geom.w) * cw * dpr;
    let vis_h = f64::from(geom.h) * ch * dpr;
    let sx = f64::from(rects.canvas_w) / vis_w;
    let sy = f64::from(rects.canvas_h) / vis_h;

    let badge_w = (cw * 3.0 * dpr * sx).clamp(14.0, f64::from(rects.canvas_w) * 0.6);
    let badge_h = (ch * 1.0 * dpr * sy).clamp(10.0, f64::from(rects.canvas_h) * 0.5);
    let margin_x = (cw * 0.75 * dpr * sx).min(f64::from(rects.canvas_w) - badge_w);
    let margin_y = (ch * 0.25 * dpr * sy).min(f64::from(rects.canvas_h) - badge_h);
    let bx = (rects.dx + margin_x).clamp(0.0, (f64::from(rects.canvas_w) - badge_w).max(0.0));
    let by = (f64::from(rects.canvas_h) - badge_h - margin_y).max(0.0);
    let radius = (badge_h * 0.3).min(badge_w * 0.25);

    let bg = theme_prop("--mr-primary", "#7e9cd8");
    let fg = theme_prop("--mr-on-primary", "#16161d");

    ctx.save();
    // Rounded pill background.
    ctx.begin_path();
    ctx.move_to(bx + radius, by);
    let _ = ctx.arc_to(bx + badge_w, by, bx + badge_w, by + badge_h, radius);
    let _ = ctx.arc_to(bx + badge_w, by + badge_h, bx, by + badge_h, radius);
    let _ = ctx.arc_to(bx, by + badge_h, bx, by, radius);
    let _ = ctx.arc_to(bx, by, bx + badge_w, by, radius);
    ctx.close_path();
    ctx.set_fill_style_str(&bg);
    ctx.fill();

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
