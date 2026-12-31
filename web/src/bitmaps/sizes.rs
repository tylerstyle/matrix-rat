//! How large a picture is decoded. The browser is told one side only, and keeps the shape by
//! itself: a photo that lies on its side in its file has its two sides swapped. Whether it did as
//! it was told is looked at afterwards ([`options_resize_was_ignored`]), as some old browsers say
//! nothing and decode the whole picture. What comes out too large is drawn smaller
//! ([`needs_rescale`]). A browser that is known to decode whole pictures gets only those that are
//! not too large for that ([`can_decode_unresized_fallback`]).

use matrix_rat_engine::engine::fit_within;

/// Maximum unresized source pixels allowed when falling back to bare
/// `createImageBitmap(blob)` without resize options (12 MP ≈ 48 MiB RGBA). Photos larger
/// than this on Safari < 17 are refused cleanly rather than risking a WebKit OOM reload.
pub const UNRESIZED_FALLBACK_MAX_PIXELS: u64 = 12_000_000;

/// Valid 4×4 RGB PNG used to probe `createImageBitmap(Blob, { resizeWidth: 2 })` against
/// the real `Blob` source path (rather than a canvas source) once per page (`L2`).
pub const PROBE_PNG_4X4: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x08, 0x02, 0x00, 0x00, 0x00, 0x26, 0x93, 0x09,
    0x29, 0x00, 0x00, 0x00, 0x0E, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x68, 0x40, 0x02, 0x0C,
    0xC4, 0x71, 0x00, 0x70, 0x52, 0x18, 0x01, 0x9E, 0xAE, 0xBE, 0x6F, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Whether a picture with header-parsed dimensions `original` is small enough to decode
/// safely through the unresized `createImageBitmap(blob)` fallback path.
pub fn can_decode_unresized_fallback(original: (u32, u32)) -> bool {
    original.0 > 0
        && original.1 > 0
        && u64::from(original.0).saturating_mul(u64::from(original.1))
            <= UNRESIZED_FALLBACK_MAX_PIXELS
}

/// Decides how `decode_blob_bitmap` updates the cached `resize_supported` flag after an
/// `ImageBitmapOptions` decode:
/// - a decode error on one corrupt or unsupported file (e.g. HEIC on Chrome) returns
///   `Err` and never flips `resize_supported` to `false`;
/// - a succeeded decode whose output ignored resize options flips `resize_supported` to
///   `false` for future decodes while returning the bitmap to be canvas-rescaled.
pub fn handle_options_decode_outcome<T, E>(
    result: Result<((u32, u32), T), E>,
    original: (u32, u32),
    target: (u32, u32),
    resize_supported: &mut bool,
) -> Result<T, E> {
    let (actual, bitmap) = result?;
    if options_resize_was_ignored(actual, original, target) {
        *resize_supported = false;
    }
    Ok(bitmap)
}

/// Detects whether a browser silently ignored `ImageBitmapOptions` resize on a `Blob` (`L2`).
///
/// Accounts for EXIF 90° orientation swaps (where `actual` may swap width and height
/// relative to `original`), while catching both standard unresized outputs
/// (`actual == original` with the constrained axis above requested) and any output where
/// both axes still exceed the requested single-axis ceiling.
pub fn options_resize_was_ignored(
    actual: (u32, u32),
    original: (u32, u32),
    target: (u32, u32),
) -> bool {
    let axis = single_axis_resize(target);
    let limit = match axis {
        ResizeAxis::Width(w) | ResizeAxis::Height(w) => w.saturating_add(2),
    };
    if actual.0 > limit && actual.1 > limit {
        return true;
    }
    let matches_original = actual == original && original.0 > 0 && original.1 > 0;
    if matches_original {
        return match axis {
            ResizeAxis::Width(_) => actual.0 > limit,
            ResizeAxis::Height(_) => actual.1 > limit,
        };
    }
    false
}

/// Single-axis resize instruction passed to `ImageBitmapOptions` so `createImageBitmap`
/// preserves aspect ratio even if EXIF orientation swaps width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeAxis {
    Width(u32),
    Height(u32),
}

/// Chooses the single dominant resize axis for `createImageBitmap(..., opts)`.
pub fn single_axis_resize(target: (u32, u32)) -> ResizeAxis {
    let (w, h) = (target.0.max(1), target.1.max(1));
    if w >= h {
        ResizeAxis::Width(w)
    } else {
        ResizeAxis::Height(h)
    }
}

/// Whether a decoded bitmap `(bw, bh)` exceeds `target` on either axis (e.g. Safari < 17
/// ignoring `ImageBitmapOptions`, or an EXIF-rotated image whose axes swapped).
pub fn needs_rescale(actual: (u32, u32), target: (u32, u32)) -> bool {
    actual.0 > target.0.max(1) || actual.1 > target.1.max(1)
}

/// Computes the exact aspect-preserving dimensions fitting `actual` inside `target`.
pub fn rescale_size(actual: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    fit_within(actual, target)
}

/// Scales `(src_w, src_h)` to fit within `max_side × max_side` while preserving aspect
/// ratio and never upscaling smaller images.
pub fn fit_dimensions(src_w: u32, src_h: u32, max_side: u32) -> (u32, u32) {
    let cap = max_side.max(1);
    if src_w == 0 || src_h == 0 {
        return (1, 1);
    }
    if src_w <= cap && src_h <= cap {
        return (src_w, src_h);
    }
    fit_within((src_w, src_h), (cap, cap))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_axis_resize_picks_dominant_dimension() {
        assert_eq!(single_axis_resize((160, 120)), ResizeAxis::Width(160));
        assert_eq!(single_axis_resize((90, 120)), ResizeAxis::Height(120));
        assert_eq!(single_axis_resize((120, 120)), ResizeAxis::Width(120));
        assert_eq!(single_axis_resize((0, 0)), ResizeAxis::Width(1));
    }

    #[test]
    fn rescale_check_catches_safari_fallback_and_exif_swapped_axes() {
        // Exact match or smaller needs no rescale.
        assert!(!needs_rescale((160, 120), (160, 120)));
        assert!(!needs_rescale((80, 60), (160, 120)));

        // Safari < 17 returned unresized 4032x3024 -> needs rescale to 160x120.
        assert!(needs_rescale((4032, 3024), (160, 120)));
        assert_eq!(rescale_size((4032, 3024), (160, 120)), (160, 120));

        // EXIF-rotated WebP/HEIC produced 480x960 for target (480, 240) -> rescales to (120, 240).
        assert!(needs_rescale((480, 960), (480, 240)));
        assert_eq!(rescale_size((480, 960), (480, 240)), (120, 240));
    }

    #[test]
    fn fit_dimensions_preserves_aspect_ratio_without_upscaling() {
        assert_eq!(fit_dimensions(200, 100, 128), (128, 64));
        assert_eq!(fit_dimensions(100, 200, 128), (64, 128));
        assert_eq!(fit_dimensions(64, 32, 128), (64, 32));
        assert_eq!(fit_dimensions(128, 128, 128), (128, 128));
        assert_eq!(fit_dimensions(0, 100, 128), (1, 1));
    }

    /// Discriminates `images M1` (unit test): a decode error on a corrupt/unsupported file
    /// leaves `resize_supported == true`, whereas a silently ignored resize flips it to `false`.
    #[test]
    fn options_decode_error_never_flips_fallback_mode() {
        let mut resize_supported = true;
        // Bad-IDAT PNG / unsupported HEIC error -> returns Err, keeps resize_supported == true.
        let err = handle_options_decode_outcome::<&str, &str>(
            Err("could not be loaded"),
            (4200, 3000),
            (480, 360),
            &mut resize_supported,
        );
        assert_eq!(err, Err("could not be loaded"));
        assert!(
            resize_supported,
            "M1: single decode error must NOT flip resize_supported to false"
        );

        // Normal honoured resize -> returns Ok, keeps resize_supported == true.
        let ok = handle_options_decode_outcome::<&str, &str>(
            Ok(((480, 360), "bmp")),
            (4200, 3000),
            (480, 360),
            &mut resize_supported,
        );
        assert_eq!(ok, Ok("bmp"));
        assert!(resize_supported);

        // Silently ignored resize (full 4200×3000 returned) -> returns Ok and flips to false (L2).
        let ignored = handle_options_decode_outcome::<&str, &str>(
            Ok(((4200, 3000), "unresized")),
            (4200, 3000),
            (480, 360),
            &mut resize_supported,
        );
        assert_eq!(ignored, Ok("unresized"));
        assert!(!resize_supported);
    }

    #[test]
    fn probe_png_is_valid_4x4_and_silent_resize_ignore_is_detected() {
        let hdr = matrix_rat_engine::engine::check_browser_bitmap_header(PROBE_PNG_4X4)
            .expect("embedded 4x4 probe PNG must pass header validation");
        assert_eq!(hdr.dimensions, (4, 4));
        assert_eq!(hdr.mime, "image/png");

        // Normal honoured resize -> false.
        assert!(!options_resize_was_ignored(
            (480, 360),
            (4032, 3024),
            (480, 360)
        ));
        // EXIF 90° rotated resize (480x640 or 360x480) -> false (not falsely treated as ignored).
        assert!(!options_resize_was_ignored(
            (480, 640),
            (4032, 3024),
            (480, 360)
        ));
        assert!(!options_resize_was_ignored(
            (360, 480),
            (4032, 3024),
            (480, 360)
        ));
        // Small image already under target -> false.
        assert!(!options_resize_was_ignored((96, 96), (96, 96), (192, 192)));

        // Silently ignored full-size output (normal, EXIF-swapped, or narrow banner) -> true.
        assert!(options_resize_was_ignored(
            (4032, 3024),
            (4032, 3024),
            (480, 360)
        ));
        assert!(options_resize_was_ignored(
            (3024, 4032),
            (4032, 3024),
            (480, 360)
        ));
        assert!(options_resize_was_ignored(
            (2000, 50),
            (2000, 50),
            (480, 360)
        ));
    }
}
