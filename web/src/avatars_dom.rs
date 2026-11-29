//! DOM layer for browser picture avatars (`#avatars`).
//!
//! Draws one `<canvas>` per active [`AvatarPlacement`] sized to the tile's device pixels
//! capped at the source pixel slice (downscaled once from the 96 px source with high
//! smoothing; above source size the browser scales), positions it strictly via CSS custom
//! properties (`--mr-av-x/y/w/h` multiplied by `--mr-cell-w/h` in `style.css` — CSSOM
//! only, no inline `style="..."` attributes and no `blob:`/`data:` URLs), reuses canvases
//! across frames (such as scrolling), frees backing buffers immediately on
//! removal/eviction, reports failed canvas creations back to the engine so the initial
//! tile stays visible during retry cooldown, and performs zero DOM work on frames where
//! neither placements nor backing scale changed.

use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, AvatarPlacement};
use wasm_bindgen::{Clamped, JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, Element, HtmlCanvasElement, ImageData};

use crate::avatars::{self, BackingScale, CanvasKey, SlotGeometry};
use crate::dom;

struct CanvasSlot {
    canvas: HtmlCanvasElement,
    geom: SlotGeometry,
    backing: (u32, u32),
}

impl CanvasSlot {
    fn apply_geometry(&mut self, next: SlotGeometry) {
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
        if self.geom.kind != next.kind {
            let classes = self.canvas.class_list();
            let _ = classes.remove_1(avatars::kind_class(self.geom.kind));
            let _ = classes.add_1(avatars::kind_class(next.kind));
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

pub(crate) struct AvatarLayer {
    container: Element,
    /// Single reusable offscreen canvas staging the 96 px source slice before high-quality
    /// downscaling into tile-sized `<canvas>` backing stores; zeroed on [`Self::clear`].
    scratch: Option<HtmlCanvasElement>,
    last_placements: Vec<AvatarPlacement>,
    last_scale: Option<BackingScale>,
    slots: HashMap<CanvasKey, CanvasSlot>,
}

impl AvatarLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let container = dom::element("avatars").ok_or("no #avatars")?;
        Ok(Self {
            container,
            scratch: None,
            last_placements: Vec::new(),
            last_scale: None,
            slots: HashMap::new(),
        })
    }

    /// Mirrors `app.avatar_placements()` into `#avatars` at the current `(cell_size, dpr)`,
    /// skipping all DOM work when neither placements nor backing scale changed. Returns
    /// any avatar ids whose `<canvas>` creation or backing-store paint failed so the
    /// engine drops them from active placements and retries after a cooldown while showing
    /// their initial tiles.
    pub(crate) fn sync(&mut self, app: &App, cell_size: (f32, f32), dpr: f64) -> Vec<u64> {
        let placements = app.avatar_placements();
        let scale = BackingScale::new(cell_size.0, cell_size.1, dpr);
        let scale_changed = self.last_scale != Some(scale);
        let placements_same = self.last_placements == placements;
        if placements_same && !scale_changed {
            return Vec::new();
        }

        let mut failed: Vec<u64> = Vec::new();
        let mut record_failed = |id: u64| {
            if !failed.contains(&id) {
                failed.push(id);
            }
        };

        if placements_same {
            // Only cell metrics or DPR changed: re-render any slot whose target backing
            // pixel size actually changed, keeping existing DOM nodes in place.
            let keys: Vec<CanvasKey> = self.slots.keys().copied().collect();
            for key in keys {
                let Some(slot) = self.slots.get(&key) else {
                    continue;
                };
                if !needs_repaint(app, key, slot.geom, slot.backing, scale) {
                    continue;
                }
                let geom = slot.geom;
                let canvas = slot.canvas.clone();
                match paint_canvas(&canvas, &mut self.scratch, app, key, geom, scale) {
                    Some(backing) => {
                        if let Some(slot) = self.slots.get_mut(&key) {
                            slot.backing = backing;
                        }
                    }
                    None => {
                        if let Some(slot) = self.slots.remove(&key) {
                            slot.destroy();
                        }
                        record_failed(key.avatar_id);
                    }
                }
            }
            self.last_scale = Some(scale);
            if !failed.is_empty() {
                self.last_placements = avatars::placed_without_failed(placements, &failed);
            }
            return failed;
        }

        let active: HashSet<CanvasKey> = self.slots.keys().copied().collect();
        let Some(diff) = avatars::diff_placements(&self.last_placements, &active, placements)
        else {
            self.last_scale = Some(scale);
            return Vec::new();
        };

        for key in diff.remove {
            if let Some(slot) = self.slots.remove(&key) {
                slot.destroy();
            }
        }
        for (key, geom) in diff.update {
            let needs_size_check = self.slots.get(&key).is_some_and(|slot| {
                scale_changed || slot.geom.w != geom.w || slot.geom.h != geom.h
            });
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.apply_geometry(geom);
            }
            if needs_size_check
                && let Some(slot) = self.slots.get(&key)
                && needs_repaint(app, key, geom, slot.backing, scale)
            {
                let canvas = slot.canvas.clone();
                match paint_canvas(&canvas, &mut self.scratch, app, key, geom, scale) {
                    Some(backing) => {
                        if let Some(slot) = self.slots.get_mut(&key) {
                            slot.backing = backing;
                        }
                    }
                    None => {
                        if let Some(slot) = self.slots.remove(&key) {
                            slot.destroy();
                        }
                        record_failed(key.avatar_id);
                    }
                }
            }
        }
        for (key, geom) in diff.create {
            if let Some(slot) = self.create_slot(app, key, geom, scale) {
                self.slots.insert(key, slot);
            } else {
                record_failed(key.avatar_id);
            }
        }

        self.last_scale = Some(scale);
        self.last_placements = avatars::placed_without_failed(placements, &failed);
        failed
    }

    /// Removes every avatar `<canvas>` and releases all backing buffers (on shell stop).
    pub(crate) fn clear(&mut self) {
        for (_, slot) in self.slots.drain() {
            slot.destroy();
        }
        if let Some(scratch) = self.scratch.take() {
            scratch.set_width(0);
            scratch.set_height(0);
        }
        self.last_placements.clear();
        self.last_scale = None;
    }

    fn create_slot(
        &mut self,
        app: &App,
        key: CanvasKey,
        geom: SlotGeometry,
        scale: BackingScale,
    ) -> Option<CanvasSlot> {
        let document = dom::document()?;
        let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        let Some(backing) = paint_canvas(&canvas, &mut self.scratch, app, key, geom, scale) else {
            canvas.set_width(0);
            canvas.set_height(0);
            return None;
        };

        let classes = canvas.class_list();
        let _ = classes.add_2("mr-avatar", avatars::kind_class(geom.kind));
        if let Some(clip) = avatars::clip_edge(key.skip, key.area_rows, key.total_rows).class_name()
        {
            let _ = classes.add_1(clip);
        }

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
}

fn needs_repaint(
    app: &App,
    key: CanvasKey,
    geom: SlotGeometry,
    current: (u32, u32),
    scale: BackingScale,
) -> bool {
    let Some((img_w, img_h, _)) = app.avatar_rgba(key.avatar_id) else {
        return false;
    };
    let Some((_src_y, slice_h, _, _)) =
        avatars::pixel_slice(img_w, img_h, key.skip, key.area_rows, key.total_rows)
    else {
        return false;
    };
    avatars::backing_size(img_w, slice_h, geom.w, geom.h, scale)
        .is_some_and(|desired| desired != current)
}

fn paint_canvas(
    canvas: &HtmlCanvasElement,
    scratch: &mut Option<HtmlCanvasElement>,
    app: &App,
    key: CanvasKey,
    geom: SlotGeometry,
    scale: BackingScale,
) -> Option<(u32, u32)> {
    let (img_w, img_h, rgba) = app.avatar_rgba(key.avatar_id)?;
    let (_src_y, slice_h, start, end) =
        avatars::pixel_slice(img_w, img_h, key.skip, key.area_rows, key.total_rows)?;
    let slice = rgba.get(start..end)?;
    let (dst_w, dst_h) = avatars::backing_size(img_w, slice_h, geom.w, geom.h, scale)?;
    let image_data =
        ImageData::new_with_u8_clamped_array_and_sh(Clamped(slice), img_w, slice_h).ok()?;

    canvas.set_width(dst_w);
    canvas.set_height(dst_h);
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;

    if dst_w == img_w && dst_h == slice_h {
        // At or above source pixel size: keep source pixels and let the browser scale.
        ctx.put_image_data(&image_data, 0.0, 0.0).ok()?;
    } else {
        // Below source pixel size: stage on the single reusable scratch canvas and
        // downscale once with high-quality smoothing to the tile's device pixels.
        let src_canvas = match scratch.as_ref() {
            Some(el) => el,
            None => {
                let doc = dom::document()?;
                let el: HtmlCanvasElement = doc.create_element("canvas").ok()?.dyn_into().ok()?;
                scratch.insert(el)
            }
        };
        if src_canvas.width() != img_w {
            src_canvas.set_width(img_w);
        }
        if src_canvas.height() != slice_h {
            src_canvas.set_height(slice_h);
        }
        let src_ctx: CanvasRenderingContext2d =
            src_canvas.get_context("2d").ok()??.dyn_into().ok()?;
        src_ctx.put_image_data(&image_data, 0.0, 0.0).ok()?;

        let (sx, sy, sw, sh) = avatars::cover_crop(img_w, slice_h, dst_w, dst_h);
        ctx.clear_rect(0.0, 0.0, f64::from(dst_w), f64::from(dst_h));
        ctx.set_image_smoothing_enabled(true);
        let _ = js_sys::Reflect::set(
            ctx.as_ref(),
            &JsValue::from_str("imageSmoothingQuality"),
            &JsValue::from_str("high"),
        );
        ctx.draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
            src_canvas,
            sx,
            sy,
            sw,
            sh,
            0.0,
            0.0,
            f64::from(dst_w),
            f64::from(dst_h),
        )
        .ok()?;
    }
    Some((dst_w, dst_h))
}
