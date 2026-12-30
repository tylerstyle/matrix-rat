//! How large a picture may be: to be fetched, to be decoded, and what it is made smaller to. The browser
//! has less memory, so its limits are lower. What a file says of its own size is read in `header`.

use matrix_sdk::ruma::events::room::MediaSource;

use crate::model::{ImageInfo, ImageSource};
use crate::platform::Platform;

/// Pictures between messages are kept no larger than this, in pixels.
pub const THUMBNAIL_PIXELS: (u32, u32) = (640, 480);

/// Smaller thumbnail ceiling in the browser: half-block thumbnails draw at most
/// `MAX_COLS` × `(2 * MAX_ROWS)` = 40×24 pixels, so 160×120 keeps plenty of headroom
/// while cutting single-threaded wasm decode work by ~16× vs `THUMBNAIL_PIXELS`.
pub const BROWSER_THUMBNAIL_PIXELS: (u32, u32) = (160, 120);

/// The viewer never needs more than a large screen's worth.
pub const FULL_PIXELS: (u32, u32) = (3840, 2160);

/// Viewer ceiling in the browser: half-block cells on even a wide desktop grid use at
/// most ~200×120 pixels, so 480×360 stays crisp without stalling the page's thread.
pub const BROWSER_FULL_PIXELS: (u32, u32) = (480, 360);

/// Files above this are not downloaded.
pub const MAX_DOWNLOAD: u64 = 20 * 1024 * 1024;

/// Decoding refuses pictures wider or taller than this (decompression bombs).
pub const MAX_DECODE_SIDE: u32 = 16_384;

pub const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// Browser-only decode ceilings calibrated from 4× CPU-throttled Chromium measurements:
/// 1.2 MP keeps worst-case single-task JPEG decode at <= ~230 ms at 4× (under the 250 ms
/// budget) and peak RGBA allocation <= 4.8 MiB, while allowing Element-size 800×600
/// (0.48 MP) and HD 1280×720 (0.92 MP) sender thumbnails. Above these ceilings, wasm
/// decoding refuses at the header with "too large to show here" while Save still
/// downloads the original file.
pub const BROWSER_MAX_DECODE_SIDE: u32 = 2048;

pub const BROWSER_MAX_DECODE_PIXELS: u64 = 1_200_000;

pub const BROWSER_MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Browser `createImageBitmap` header ceiling for message pictures: decoded outside wasm
/// linear memory, allowing up to 50 MP (e.g. 48 MP phone camera photos) and
/// [`MAX_DECODE_SIDE`] (16 384 px) per axis.
pub const BROWSER_BITMAP_MAX_PIXELS: u64 = 50_000_000;

/// Resource limits checked before decoding a picture's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    pub max_side: u32,
    pub max_pixels: u64,
    pub max_alloc: u64,
    pub too_large_reason: &'static str,
}

impl DecodeLimits {
    /// Native terminal limits (unchanged: decoded on a blocking thread with full memory).
    #[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
    pub const NATIVE: Self = Self {
        max_side: MAX_DECODE_SIDE,
        max_pixels: u64::MAX,
        max_alloc: MAX_DECODE_ALLOC,
        too_large_reason: "too large to show",
    };

    /// Browser limits for wasm-decoded pixels (avatars, custom emoji, half-block RGBA).
    pub const BROWSER: Self = Self {
        max_side: BROWSER_MAX_DECODE_SIDE,
        max_pixels: BROWSER_MAX_DECODE_PIXELS,
        max_alloc: BROWSER_MAX_DECODE_ALLOC,
        too_large_reason: "too large to show here",
    };

    /// Browser limits for message pictures decoded via `createImageBitmap` outside wasm
    /// linear memory.
    pub const BROWSER_BITMAP: Self = Self {
        max_side: MAX_DECODE_SIDE,
        max_pixels: BROWSER_BITMAP_MAX_PIXELS,
        max_alloc: u64::MAX,
        too_large_reason: "too large to show here",
    };

    /// Browser header limits for avatars (`images H1`): prevents multi-hundred-megabyte
    /// decompression bombs (e.g. a 7000×7000 PNG) when a server omits thumbnails while
    /// still accepting un-thumbnailed phone/desktop profile photos up to 4096 px / 4 MP.
    #[cfg(any(target_family = "wasm", test, feature = "fuzzing"))]
    pub const BROWSER_AVATAR: Self = Self {
        max_side: 4096,
        max_pixels: 4_194_304,
        max_alloc: u64::MAX,
        too_large_reason: "too large to show here",
    };

    #[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
    pub const fn for_target() -> Self {
        if cfg!(target_family = "wasm") {
            Self::BROWSER
        } else {
            Self::NATIVE
        }
    }

    /// Whether an image of `(width, height)` pixels exceeds these dimension, pixel-count,
    /// or RGBA-buffer ceilings.
    pub fn exceeds_dimensions(self, width: u32, height: u32) -> bool {
        let total_pixels = u64::from(width) * u64::from(height);
        let as_rgba = total_pixels.saturating_mul(4);
        width > self.max_side
            || height > self.max_side
            || total_pixels > self.max_pixels
            || as_rgba > self.max_alloc
    }
}

/// Target ceiling for browser `createImageBitmap` decoding of message pictures.
pub const fn browser_bitmap_target(full: bool) -> (u32, u32) {
    if full {
        BROWSER_FULL_PIXELS
    } else {
        BROWSER_THUMBNAIL_PIXELS
    }
}

/// Returns the user-facing refusal reason (`"too large to show here"`) when `platform`
/// is [`Platform::Browser`], `info` has no usable thumbnail, and its event-declared
/// dimensions already exceed [`DecodeLimits::BROWSER_BITMAP`] (`16 384` side / `50 MP`).
///
/// In that case the app skips downloading the image altogether (both inline and in the
/// viewer) while keeping Save (`s`) working for the original file. The post-download
/// header check in [`check_browser_bitmap_header`](super::check_browser_bitmap_header) still runs because event-declared
/// dimensions are optional and untrusted.
pub fn browser_skip_download_reason(platform: Platform, info: &ImageInfo) -> Option<&'static str> {
    if !platform.is_browser() {
        return None;
    }
    let ImageSource::Matrix(media) = &info.source else {
        return None;
    };
    let (width, height) = info.dimensions?;
    // A usable thumbnail exists when:
    // - the file is unencrypted (`MediaSource::Plain`): the homeserver scales thumbnails
    //   for both inline (`BROWSER_THUMBNAIL_PIXELS`) and the viewer (`BROWSER_FULL_PIXELS`);
    // - or the sender attached a thumbnail (`media.thumbnail.is_some()`): both inline and
    //   the browser viewer download the sender's thumbnail first.
    let has_usable_thumbnail =
        matches!(media.full, MediaSource::Plain(_)) || media.thumbnail.is_some();
    if has_usable_thumbnail {
        return None;
    }
    DecodeLimits::BROWSER_BITMAP
        .exceeds_dimensions(width, height)
        .then_some(DecodeLimits::BROWSER_BITMAP.too_large_reason)
}

/// Pre-download check against wasm half-block [`DecodeLimits::BROWSER`] (`2048` side /
/// `1.2 MP`, allowing 1/8 JPEG DCT scaling) for wasm-decoded pixel buffers.
#[cfg(test)]
pub fn browser_wasm_skip_download_reason(
    platform: Platform,
    info: &ImageInfo,
) -> Option<&'static str> {
    if !platform.is_browser() {
        return None;
    }
    let ImageSource::Matrix(media) = &info.source else {
        return None;
    };
    let (width, height) = info.dimensions?;
    let has_usable_thumbnail =
        matches!(media.full, MediaSource::Plain(_)) || media.thumbnail.is_some();
    if has_usable_thumbnail {
        return None;
    }
    let too_large = if info.may_dct_scale() {
        width > MAX_DECODE_SIDE
            || height > MAX_DECODE_SIDE
            || DecodeLimits::BROWSER.exceeds_dimensions(width.div_ceil(8), height.div_ceil(8))
    } else {
        DecodeLimits::BROWSER.exceeds_dimensions(width, height)
    };
    too_large.then_some(DecodeLimits::BROWSER.too_large_reason)
}

/// Room pictures are kept as squares of this size; they are shown in two cells (four
/// by two in the room list with room previews), which is some 20 to 80 pixels each way.
pub const AVATAR_PIXELS: (u32, u32) = (96, 96);

/// Custom emoji are fetched as thumbnails no larger than this: enough for one drawn big
/// (three rows, see `ui::jumbo`) on a screen with small pixels.
pub const EMOTE_PIXELS: (u32, u32) = (128, 128);

/// Custom emoji pictures on their way at once. A screen full of new ones is fetched a
/// few at a time, the rest in later frames.
pub const EMOTE_IN_FLIGHT: usize = 6;

/// Target dimensions fitting `original` inside `max` while keeping aspect ratio.
pub fn fit_within(original: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (original.0.max(1), original.1.max(1));
    let (mw, mh) = (max.0.max(1), max.1.max(1));
    if w <= mw && h <= mh {
        return (w, h);
    }
    if u64::from(w) * u64::from(mh) >= u64::from(h) * u64::from(mw) {
        let scaled_h = ((u64::from(h) * u64::from(mw)) / u64::from(w)).max(1) as u32;
        (mw, scaled_h)
    } else {
        let scaled_w = ((u64::from(w) * u64::from(mh)) / u64::from(h)).max(1) as u32;
        (scaled_w, mh)
    }
}

#[cfg(test)]
mod tests;
