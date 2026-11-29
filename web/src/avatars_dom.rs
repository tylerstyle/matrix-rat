//! DOM layer for browser picture avatars (`#avatars`).
//!
//! Draws one `<canvas>` per active [`AvatarPlacement`] using `putImageData` once when an
//! avatar appears, positions it strictly via CSS custom properties (`--mr-av-x/y/w/h`
//! multiplied by `--mr-cell-w/h` in `style.css` — CSSOM only, no inline `style="..."`
//! attributes and no `blob:`/`data:` URLs), reuses canvases across frames (such as
//! scrolling), frees backing buffers immediately on removal/eviction, and performs zero
//! DOM work on frames where placements did not change.

use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, AvatarPlacement};
use wasm_bindgen::{Clamped, JsCast};
use web_sys::{CanvasRenderingContext2d, Element, HtmlCanvasElement, ImageData};

use crate::avatars::{self, CanvasKey, SlotGeometry};
use crate::dom;

struct CanvasSlot {
    canvas: HtmlCanvasElement,
    geom: SlotGeometry,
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
    last_placements: Vec<AvatarPlacement>,
    slots: HashMap<CanvasKey, CanvasSlot>,
}

impl AvatarLayer {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let container = dom::element("avatars").ok_or("no #avatars")?;
        Ok(Self {
            container,
            last_placements: Vec::new(),
            slots: HashMap::new(),
        })
    }

    /// Mirrors `app.avatar_placements()` into `#avatars`, skipping all DOM work when the
    /// current frame's placements match the previous frame's.
    pub(crate) fn sync(&mut self, app: &App) {
        let placements = app.avatar_placements();
        if self.last_placements == placements {
            return;
        }
        let active: HashSet<CanvasKey> = self.slots.keys().copied().collect();
        let Some(diff) = avatars::diff_placements(&self.last_placements, &active, placements)
        else {
            return;
        };

        for key in diff.remove {
            if let Some(slot) = self.slots.remove(&key) {
                slot.destroy();
            }
        }
        for (key, geom) in diff.update {
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.apply_geometry(geom);
            }
        }
        for (key, geom) in diff.create {
            if let Some(slot) = self.create_slot(app, key, geom) {
                self.slots.insert(key, slot);
            }
        }

        self.last_placements.clear();
        self.last_placements.extend_from_slice(placements);
    }

    /// Removes every avatar `<canvas>` and releases its backing buffer (on shell stop).
    pub(crate) fn clear(&mut self) {
        for (_, slot) in self.slots.drain() {
            slot.destroy();
        }
        self.last_placements.clear();
    }

    fn create_slot(&self, app: &App, key: CanvasKey, geom: SlotGeometry) -> Option<CanvasSlot> {
        let (img_w, img_h, rgba) = app.avatar_rgba(key.avatar_id)?;
        let (_src_y, slice_h, start, end) =
            avatars::pixel_slice(img_w, img_h, key.skip, key.area_rows, key.total_rows)?;
        let slice = rgba.get(start..end)?;
        let document = dom::document()?;
        let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        canvas.set_width(img_w);
        canvas.set_height(slice_h);

        let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
        let image_data =
            ImageData::new_with_u8_clamped_array_and_sh(Clamped(slice), img_w, slice_h).ok()?;
        ctx.put_image_data(&image_data, 0.0, 0.0).ok()?;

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

        self.container.append_child(&canvas).ok()?;
        Some(CanvasSlot { canvas, geom })
    }
}
