//! Emoji that this browser has no picture for, found out by drawing them on a canvas that nobody
//! sees: the window leaves them out instead of showing empty boxes. How the drawing is judged is in
//! `crate::emoji`.

use std::collections::{HashMap, HashSet};

use js_sys::{Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

use super::EmojiOverlay;
use crate::dom;
use crate::emoji::{self, GlyphProbe};

/// Offscreen strip canvas cell size for batched tofu / unsupported glyph filtering.
/// Wide enough to measure uncomposed multi-glyph ZWJ fallback sequences from rendered ink
/// bounds while issuing only one `getImageData` readback per [`PROBE_CHUNK`] glyphs.
const PROBE_CELL_W: u32 = 48;

const PROBE_CELL_H: u32 = 24;

const PROBE_CHUNK: usize = 64;

const PROBE_FONT: &str = "16px \"Apple Color Emoji\", \"Segoe UI Emoji\", \"Noto Color Emoji\", \"Twemoji Mozilla\", sans-serif";

pub(super) struct TofuProbe {
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    /// Whether anything drawn on the canvas can be read back.
    draws: bool,
    baseline: Option<GlyphProbe>,
    double_baseline: Option<GlyphProbe>,
    single_em_w: f64,
    /// How far the pen moves for one emoji; 0 where the browser does not say.
    single_advance: f64,
    cache: HashMap<String, bool>,
}

impl TofuProbe {
    pub(super) fn new() -> Option<Self> {
        let document = dom::document()?;
        let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        canvas.set_width(PROBE_CELL_W * PROBE_CHUNK as u32);
        canvas.set_height(PROBE_CELL_H);
        let opts = Object::new();
        let _ = Reflect::set(
            &opts,
            &JsValue::from_str("willReadFrequently"),
            &JsValue::TRUE,
        );
        let ctx_obj = canvas
            .get_context_with_context_options("2d", &opts)
            .ok()
            .flatten()
            .or_else(|| canvas.get_context("2d").ok().flatten())?;
        let ctx: CanvasRenderingContext2d = ctx_obj.dyn_into::<CanvasRenderingContext2d>().ok()?;
        ctx.set_font(PROBE_FONT);
        ctx.set_text_align("center");
        ctx.set_text_baseline("middle");
        let init = render_probe_strip(&ctx, &["😀", "\u{10FFFD}", "\u{10FFFD}\u{10FFFD}"]);
        let draws = init
            .as_ref()
            .is_some_and(|probes| probes.iter().any(|probe| probe.ink_pixels > 0));
        let single_em_w = init
            .as_ref()
            .and_then(|v| v.first().copied())
            .filter(|p| p.ink_pixels > 0)
            .map_or(16.0, |p| f64::from(p.max_x.saturating_sub(p.min_x) + 1));
        let baseline = init.as_ref().and_then(|v| v.get(1).copied());
        let double_baseline = init.and_then(|v| v.get(2).copied());
        let single_advance = advance(&ctx, "😀");
        Some(Self {
            canvas,
            ctx,
            draws,
            baseline,
            double_baseline,
            single_em_w,
            single_advance,
            cache: HashMap::new(),
        })
    }

    fn probe_batch(&mut self, glyphs: &[&str]) {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut missing: Vec<&str> = Vec::new();
        for &glyph in glyphs {
            if emoji::is_regional_indicator_flag(glyph)
                || self.cache.contains_key(glyph)
                || !seen.insert(glyph)
            {
                continue;
            }
            missing.push(glyph);
        }
        for chunk in missing.chunks(PROBE_CHUNK) {
            let Some(probes) = render_probe_strip(&self.ctx, chunk) else {
                for &glyph in chunk {
                    self.cache.insert(glyph.to_owned(), false);
                }
                continue;
            };
            for (&glyph, sample) in chunk.iter().zip(probes) {
                let rendered_w = if sample.ink_pixels > 0 {
                    f64::from(sample.max_x.saturating_sub(sample.min_x) + 1)
                } else {
                    0.0
                };
                let hide = emoji::should_hide_glyph(
                    glyph,
                    self.draws,
                    self.baseline.as_ref(),
                    self.double_baseline.as_ref(),
                    Some(&sample),
                    self.single_em_w,
                    rendered_w,
                ) || (self.single_advance > 0.0
                    && emoji::is_one_with_a_tone(glyph)
                    && emoji::tone_stands_beside(
                        glyph,
                        self.single_advance,
                        advance(&self.ctx, glyph),
                    ));
                self.cache.insert(glyph.to_owned(), hide);
            }
        }
    }

    fn is_hidden(&self, glyph: &str) -> bool {
        if emoji::is_regional_indicator_flag(glyph) {
            return false;
        }
        self.cache.get(glyph).copied().unwrap_or(false)
    }

    fn keep_alive(&self) {
        let _ = &self.canvas;
    }
}

/// How far the pen moves for `glyph`, in pixels; 0 where the browser does not say.
fn advance(ctx: &CanvasRenderingContext2d, glyph: &str) -> f64 {
    ctx.measure_text(glyph)
        .map_or(0.0, |metrics| metrics.width())
}

fn render_probe_strip(ctx: &CanvasRenderingContext2d, glyphs: &[&str]) -> Option<Vec<GlyphProbe>> {
    if glyphs.is_empty() {
        return Some(Vec::new());
    }
    let strip_w = (glyphs.len() as u32).saturating_mul(PROBE_CELL_W);
    let cell_w = f64::from(PROBE_CELL_W);
    let cell_h = f64::from(PROBE_CELL_H);
    ctx.clear_rect(0.0, 0.0, f64::from(strip_w), cell_h);
    for (idx, glyph) in glyphs.iter().enumerate() {
        let x0 = f64::from((idx as u32).saturating_mul(PROBE_CELL_W));
        ctx.save();
        ctx.begin_path();
        ctx.rect(x0, 0.0, cell_w, cell_h);
        ctx.clip();
        let _ = ctx.fill_text(glyph, x0 + cell_w * 0.5, cell_h * 0.5);
        ctx.restore();
    }
    let data = ctx
        .get_image_data(0.0, 0.0, f64::from(strip_w), cell_h)
        .ok()?;
    let bytes = data.data();
    let mut out = Vec::with_capacity(glyphs.len());
    for idx in 0..glyphs.len() {
        let x0 = (idx as u32).saturating_mul(PROBE_CELL_W);
        out.push(emoji::probe_from_rgba_rect(
            &bytes,
            strip_w,
            x0,
            0,
            PROBE_CELL_W,
            PROBE_CELL_H,
        ));
    }
    Some(out)
}

impl EmojiOverlay {
    pub(super) fn ensure_tofu_batch(&self, glyphs: &[&str]) {
        let mut slot = self.tofu.borrow_mut();
        if slot.is_none() {
            *slot = Some(TofuProbe::new());
        }
        if let Some(probe) = slot.as_mut().and_then(Option::as_mut) {
            probe.keep_alive();
            probe.probe_batch(glyphs);
        }
    }

    pub(super) fn is_tofu_hidden(&self, glyph: &str) -> bool {
        if emoji::is_regional_indicator_flag(glyph) {
            return false;
        }
        self.tofu
            .borrow()
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|probe| probe.is_hidden(glyph))
    }
}
