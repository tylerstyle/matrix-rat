//! The decoded pictures of messages, each under the number that the engine gave it, and the files
//! of moving ones. A picture that is taken out or replaced is closed at once, as the browser would
//! keep its pixels until it cleans up by itself. Where a picture is drawn as half-blocks in the
//! grid, its colours are read here, from a small canvas.

use std::collections::HashMap;

use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Blob, CanvasRenderingContext2d, HtmlCanvasElement, ImageBitmap};

use super::rescale_size;
use crate::dom;

#[derive(Default)]
pub(crate) struct BitmapStore {
    bitmaps: HashMap<u64, ImageBitmap>,
    anim_blobs: super::AnimBlobCache<Blob>,
    scratch: Option<HtmlCanvasElement>,
}

impl BitmapStore {
    pub(crate) fn get(&self, id: u64) -> Option<&ImageBitmap> {
        self.bitmaps.get(&id)
    }

    pub(crate) fn anim_blob(&self, anim_id: u64) -> Option<&Blob> {
        self.anim_blobs.get(anim_id)
    }

    pub(crate) fn has_anim_blob(&self, anim_id: u64) -> bool {
        self.anim_blobs.contains(anim_id)
    }

    pub(crate) fn anim_rev(&self) -> u64 {
        self.anim_blobs.rev()
    }

    pub(crate) fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
        self.anim_blobs.set_pinned(anim_ids);
    }

    pub(crate) fn remove_anim_blob(&mut self, anim_id: u64) {
        self.anim_blobs.remove(&[anim_id]);
    }

    pub(crate) fn set_anim_limits(&mut self, coarse: bool) -> Vec<u64> {
        let (max_blobs, max_bytes) = super::anim_cache_limits(coarse);
        self.anim_blobs.set_limits(max_blobs, max_bytes)
    }

    pub(crate) fn insert_anim_blob(
        &mut self,
        anim_id: u64,
        blob: Blob,
        byte_len: usize,
    ) -> super::AnimInsertOutcome {
        self.anim_blobs.insert(anim_id, blob, byte_len)
    }

    pub(crate) fn insert(&mut self, id: u64, bitmap: ImageBitmap) {
        if let Some(old) = self.bitmaps.insert(id, bitmap) {
            old.close();
        }
    }

    pub(crate) fn sample_rgba(&mut self, id: u64, max: (u32, u32)) -> Option<(u32, u32, Vec<u8>)> {
        let bitmap = self.bitmaps.get(&id)?;
        let (bw, bh) = (bitmap.width(), bitmap.height());
        if bw == 0 || bh == 0 {
            return None;
        }
        let (sw, sh) = rescale_size((bw, bh), max);
        let canvas = match self.scratch.as_ref() {
            Some(el) => el,
            None => {
                let doc = dom::document()?;
                let el: HtmlCanvasElement = doc.create_element("canvas").ok()?.dyn_into().ok()?;
                self.scratch.insert(el)
            }
        };
        canvas.set_width(sw);
        canvas.set_height(sh);
        let sampled = (|| -> Option<(u32, u32, Vec<u8>)> {
            let ctx_opts = js_sys::Object::new();
            let _ = js_sys::Reflect::set(
                &ctx_opts,
                &JsValue::from_str("willReadFrequently"),
                &JsValue::TRUE,
            );
            let ctx: CanvasRenderingContext2d = canvas
                .get_context_with_context_options("2d", &ctx_opts)
                .ok()??
                .dyn_into()
                .ok()?;
            ctx.clear_rect(0.0, 0.0, f64::from(sw), f64::from(sh));
            ctx.set_image_smoothing_enabled(true);
            let _ = js_sys::Reflect::set(
                ctx.as_ref(),
                &JsValue::from_str("imageSmoothingQuality"),
                &JsValue::from_str("high"),
            );
            ctx.draw_image_with_image_bitmap_and_dw_and_dh(
                bitmap,
                0.0,
                0.0,
                f64::from(sw),
                f64::from(sh),
            )
            .ok()?;
            let img = ctx
                .get_image_data(0.0, 0.0, f64::from(sw), f64::from(sh))
                .ok()?;
            Some((sw, sh, img.data().0))
        })();
        // Immediately drop the temporary 2D canvas backing buffer.
        canvas.set_width(0);
        canvas.set_height(0);
        sampled
    }

    pub(crate) fn release(&mut self, ids: &[u64]) {
        for id in ids {
            if let Some(bitmap) = self.bitmaps.remove(id) {
                bitmap.close();
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.anim_blobs.clear();
        for (_, bitmap) in self.bitmaps.drain() {
            bitmap.close();
        }
        if let Some(scratch) = self.scratch.take() {
            scratch.set_width(0);
            scratch.set_height(0);
        }
    }
}
