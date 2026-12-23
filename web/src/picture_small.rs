//! A large picture's small version, made by the browser before the picture is sent
//! (wasm32: `picture_small_dom`). In the browser no picture is decoded in wasm memory to
//! send it (`upload::prepare_bytes`): a phone's 48 MP photo would take some 150 MB there
//! to decode, and as much again to turn upright, in a memory that never shrinks. The
//! browser decodes it outside that memory (`createImageBitmap` of the picked `File`, as
//! a received picture is shown), draws it at the small size and encodes that; only the
//! encoding comes into wasm memory.
//!
//! Fail-open: whenever the browser cannot make one, the picture goes without a small
//! version, with its size from its header. The engine checks what is made again.

use std::time::Duration;

use matrix_rat_engine::engine::{
    BlurHash, BrowserThumbnail, MAX_VIDEO_THUMBNAIL_BYTES, SmallVersionBox,
};

/// How long the browser may take for one picture's small version: past it, the picture
/// goes without one.
pub const SMALL_TIMEOUT: Duration = Duration::from_secs(5);

/// JPEG quality of a small version, as the engine makes them natively (80) and as a
/// video's poster.
pub const JPEG_QUALITY: f64 = 0.80;

/// The type a small version is encoded as: PNG keeps an alpha channel, else JPEG.
pub fn small_mime(wanted: SmallVersionBox) -> &'static str {
    if wanted.alpha {
        "image/png"
    } else {
        "image/jpeg"
    }
}

/// The longest side, in pixels, of the picture its blurred preview is made of: the
/// preview says no more than a few broad waves of colour.
pub const BLUR_SIDE: u32 = 32;

/// The small version as handed to the engine, from what the canvas encoded
/// (`width`×`height`, `bytes` as `mime`), with its blurred preview: `None` when it is not
/// [within the engine's bounds](BrowserThumbnail::within_bounds) (empty, outside the box,
/// larger than [`MAX_VIDEO_THUMBNAIL_BYTES`], or not what its type says, as when a
/// browser encodes another type than the one asked for), or no smaller than the picture
/// itself (`original_len` bytes): then it is not worth sending along.
pub fn build_small(
    (width, height): (u32, u32),
    mime: &'static str,
    bytes: Vec<u8>,
    blurhash: Option<BlurHash>,
    original_len: usize,
) -> Option<BrowserThumbnail> {
    if bytes.len() > MAX_VIDEO_THUMBNAIL_BYTES || bytes.len() >= original_len {
        return None;
    }
    let small = BrowserThumbnail {
        width,
        height,
        mime,
        bytes: bytes.into(),
        blurhash,
    };
    small.within_bounds().then_some(small)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_version_keeps_alpha_as_png_else_jpeg() {
        let wanted = |alpha| SmallVersionBox {
            width: 800,
            height: 600,
            original: (1600, 1200),
            alpha,
        };
        assert_eq!(small_mime(wanted(true)), "image/png");
        assert_eq!(small_mime(wanted(false)), "image/jpeg");
    }

    #[test]
    fn only_a_small_version_worth_sending_goes_along() {
        let jpeg = |len: usize| {
            let mut bytes = vec![0xff, 0xd8, 0xff];
            bytes.resize(len.max(3), 0);
            bytes
        };
        // One without a blurred preview goes along as well.
        let build_small =
            |size, mime, bytes, original_len| build_small(size, mime, bytes, None, original_len);
        let small = build_small((800, 600), "image/jpeg", jpeg(5_000), 1_000_000).unwrap();
        assert!(small.blurhash.is_none());
        assert_eq!(
            (small.width, small.height, small.mime, small.bytes.len()),
            (800, 600, "image/jpeg", 5_000)
        );
        // Outside the box, empty, too large, or no smaller than the picture.
        assert!(build_small((801, 600), "image/jpeg", jpeg(5_000), 1_000_000).is_none());
        assert!(build_small((800, 0), "image/jpeg", jpeg(5_000), 1_000_000).is_none());
        assert!(build_small((800, 600), "image/jpeg", Vec::new(), 1_000_000).is_none());
        assert!(
            build_small(
                (800, 600),
                "image/jpeg",
                jpeg(MAX_VIDEO_THUMBNAIL_BYTES + 1),
                usize::MAX
            )
            .is_none()
        );
        assert!(build_small((800, 600), "image/jpeg", jpeg(5_000), 5_000).is_none());
        // Not what its type says (a canvas may encode a PNG where a JPEG was asked for),
        // or of a type not sent along.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.resize(5_000, 0);
        assert!(build_small((800, 600), "image/jpeg", png.clone(), 1_000_000).is_none());
        assert!(build_small((800, 600), "image/png", jpeg(5_000), 1_000_000).is_none());
        assert!(build_small((800, 600), "image/webp", jpeg(5_000), 1_000_000).is_none());
        let small = build_small((800, 600), "image/png", png, 1_000_000).unwrap();
        assert_eq!(small.mime, "image/png");
    }

    #[test]
    fn a_small_version_brings_its_blurred_preview() {
        let mut jpeg = vec![0xff, 0xd8, 0xff];
        jpeg.resize(5_000, 0);
        // As the canvas gives them: four bytes a pixel.
        let blurhash = BlurHash::of_rgba(BLUR_SIDE, 24, vec![90; 32 * 24 * 4]);
        assert!(blurhash.is_some());
        let small =
            build_small((800, 600), "image/jpeg", jpeg, blurhash.clone(), 1_000_000).unwrap();
        assert_eq!(small.blurhash, blurhash);
        // What the picture looks like is not printed.
        assert!(format!("{small:?}").contains("blurhash: true"));
    }
}
