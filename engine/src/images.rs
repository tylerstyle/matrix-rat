//! Pictures: what the terminal can draw, how large a picture is on screen, decoding,
//! and the cache of decoded and encoded pictures. The UI thread owns the cache; the
//! Matrix worker only fetches and decodes.
//!
//! With the kitty protocol a picture is sent to the terminal once and then shown through
//! ordinary cells (Unicode placeholders), so scrolling, cropping and popups on top work
//! like for text. Everywhere else pictures are drawn with coloured half blocks.
//!
//! The types, the sizes and decoding are here. Asking the terminal what it can draw is in
//! [`detect`]; the cache, with what the terminal is sent (ratatui-image's encodings,
//! made on a thread of their own for the viewer), is in [`store`]; the blurred preview of
//! a picture that is not there yet is in [`blurhash`]; the frames of one that moves are
//! made in [`animation`].

// The bytes come from a file of someone else's: they are read with `get` and the like,
// and an index or slice that cannot fail says why.
#![cfg_attr(not(test), warn(clippy::indexing_slicing))]

pub mod animation;
#[cfg(feature = "bench-pictures")]
pub mod bench;
mod blurhash;
pub(crate) mod demo;
#[cfg(not(target_family = "wasm"))]
mod detect;
pub(crate) mod halfblocks;
pub(crate) mod kitty_cells;
#[cfg(test)]
pub(crate) mod kitty_model;
mod store;

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use std::io::Cursor;
use std::sync::Arc;
// The clock of a decoder's deadline. The worker of the terminal gives it as std's; the browser
// has no such clock, and decodes here only to measure pictures.
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;

#[cfg(any(not(target_family = "wasm"), test))]
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, Rgba, RgbaImage};
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use image::{GrayImage, ImageReader, Limits, Luma, RgbImage};
use matrix_sdk::ruma::events::room::MediaSource;

use crate::model::{ImageInfo, ImageSource, MediaRef};
use crate::platform::Platform;
#[cfg(all(target_family = "wasm", any(test, feature = "bench-pictures")))]
use crate::time::Instant;

#[cfg(not(target_family = "wasm"))]
pub use animation::prepare as prepare_animation;
pub use animation::{Animation, BrowserAnim, BrowserAnimError, Job, Refused};
pub use blurhash::BlurHash;
pub use demo::demo_animation_pixels;
#[cfg(not(target_family = "wasm"))]
pub(crate) use detect::{in_multiplexer, placeholders_broken};
#[cfg(target_family = "wasm")]
pub use store::SlicedProtocol;
#[cfg(not(target_family = "wasm"))]
pub use store::{ANIMATIONS_AT_ONCE, ANIMATIONS_MOST, EncodeDone, NATIVE_ENCODE_PER_FRAME};
pub use store::{
    AvatarKind, AvatarPlacement, AvatarScaleError, BROWSER_ENCODE_PER_FRAME, Encoded, ImageStore,
    MotionBadge, PictureKind, PicturePlacement, ViewerContent,
};
pub(crate) use store::{BrowserAvatarGuard, SavedAvatarCell};

/// The largest picture drawn between messages, in cells.
pub const MAX_COLS: u16 = 40;
pub const MAX_ROWS: u16 = 12;
/// A sticker is a small picture: it gets less room than a photo.
const STICKER_MAX_CELLS: (u16, u16) = (18, 7);
/// Space kept for a picture whose size is not known yet.
const UNKNOWN_CELLS: (u16, u16) = (24, 8);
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

/// Verified header metadata for a browser message picture before handing compressed bytes
/// to `createImageBitmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserImageHeader {
    pub dimensions: (u32, u32),
    pub mime: &'static str,
    pub oriented_dimensions: (u32, u32),
}

/// Reads only the image header (zero pixel allocation) and validates format and
/// dimensions against [`DecodeLimits::BROWSER_BITMAP`] before handing compressed bytes to
/// the browser's `createImageBitmap`.
pub fn check_browser_bitmap_header(bytes: &[u8]) -> Result<BrowserImageHeader, String> {
    check_browser_header_with_limits(bytes, DecodeLimits::BROWSER_BITMAP, true)
}

/// Reads only the image header (zero pixel allocation) and validates format and
/// dimensions against [`DecodeLimits::BROWSER_AVATAR`] (`<= 4096 px`, `<= 4 MP`) before
/// handing compressed avatar bytes to browser `<img>` or `DownscaleAvatar` (`images H1`).
/// Refuses HEIF avatars because Chrome/Firefox cannot decode HEIC in `<img>`, and refuses
/// AVIF/HEIF image sequences (`avis` / `msf1` / `moov`; `images N3`).
#[cfg(any(target_family = "wasm", test, feature = "fuzzing"))]
pub fn check_browser_avatar_header(bytes: &[u8]) -> Result<BrowserImageHeader, String> {
    check_browser_header_with_limits(bytes, DecodeLimits::BROWSER_AVATAR, false)
}

/// Returns `true` if an ISO-BMFF (HEIF/AVIF) container advertises an image-sequence brand
/// (`avis` or `msf1`) in its `ftyp` box or carries a top-level `moov` box whose video
/// track dimensions bypass `meta/iprp/ipco/ispe` size checks (`images N3`, `R3-6`).
fn is_heif_sequence(bytes: &[u8]) -> bool {
    // Strictly advances `pos` by at least 8 bytes each iteration, so the walk is naturally
    // bounded by `bytes.len() / 8` with no fail-open box cap that padding boxes can bypass.
    let mut pos = 0usize;
    while let Some(hdr) = bytes.get(pos..pos.saturating_add(8)) {
        let Some((size_bytes, kind_slice)) = hdr.split_first_chunk::<4>() else {
            break;
        };
        let size32 = u32::from_be_bytes(*size_bytes);
        let (header_len, box_end) = if size32 == 0 {
            (8usize, bytes.len())
        } else if size32 == 1 {
            let Some(ext) = bytes.get(pos.saturating_add(8)..pos.saturating_add(16)) else {
                break;
            };
            let Ok(ext_arr) = <[u8; 8]>::try_from(ext) else {
                break;
            };
            let Ok(size_usize) = usize::try_from(u64::from_be_bytes(ext_arr)) else {
                break;
            };
            if size_usize < 16 {
                break;
            }
            let Some(end) = pos.checked_add(size_usize) else {
                break;
            };
            (16usize, end)
        } else {
            let size_usize = size32 as usize;
            if size_usize < 8 {
                break;
            }
            let Some(end) = pos.checked_add(size_usize) else {
                break;
            };
            (8usize, end)
        };

        if kind_slice == b"moov" {
            return true;
        }
        if kind_slice == b"ftyp" {
            let payload_start = pos.saturating_add(header_len);
            let payload_end = box_end.min(bytes.len());
            if let Some(payload) = bytes.get(payload_start..payload_end) {
                if let Some(major) = payload.get(..4)
                    && matches!(major, b"avis" | b"msf1")
                {
                    return true;
                }
                if let Some(compat) = payload.get(8..) {
                    for brand in compat.as_chunks::<4>().0 {
                        if matches!(brand, b"avis" | b"msf1") {
                            return true;
                        }
                    }
                }
            }
        }
        if box_end >= bytes.len() || box_end <= pos {
            break;
        }
        pos = box_end;
    }
    false
}

/// Returns `true` if `bytes` is a PNG containing an `acTL` (APNG animation control) chunk
/// before `IDAT`. Used to freeze animated PNG avatars to frame 0 (`images L5`).
pub fn is_animated_png(bytes: &[u8]) -> bool {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.get(..8) != Some(PNG_SIG.as_slice()) {
        return false;
    }
    let mut pos = 8usize;
    while let Some(header) = bytes.get(pos..pos.saturating_add(8)) {
        let Some((len_bytes, kind)) = header.split_first_chunk::<4>() else {
            return false;
        };
        let len = u32::from_be_bytes(*len_bytes) as usize;
        if kind == b"acTL" {
            return true;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        let Some(next) = pos
            .checked_add(12)
            .and_then(|after_hdr| after_hdr.checked_add(len))
        else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        pos = next;
    }
    false
}

fn check_browser_header_with_limits(
    bytes: &[u8],
    limits: DecodeLimits,
    allow_heif: bool,
) -> Result<BrowserImageHeader, String> {
    let kind = imagesize::image_type(bytes).map_err(|err| match err {
        imagesize::ImageError::NotSupported => "not a picture this app can read".to_owned(),
        imagesize::ImageError::CorruptedImage | imagesize::ImageError::IoError(_) => {
            "the file is damaged".to_owned()
        }
    })?;

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign #[non_exhaustive] imagesize::ImageType"
    )]
    let mime = match kind {
        imagesize::ImageType::Png => "image/png",
        imagesize::ImageType::Jpeg => "image/jpeg",
        imagesize::ImageType::Gif => "image/gif",
        imagesize::ImageType::Webp => "image/webp",
        imagesize::ImageType::Bmp => "image/bmp",
        imagesize::ImageType::Heif(imagesize::Compression::Av1) => {
            if is_heif_sequence(bytes) {
                return Err("not a picture this app can read".to_owned());
            }
            "image/avif"
        }
        imagesize::ImageType::Heif(imagesize::Compression::Hevc | imagesize::Compression::Jpeg)
            if allow_heif =>
        {
            if is_heif_sequence(bytes) {
                return Err("not a picture this app can read".to_owned());
            }
            "image/heif"
        }
        _ => return Err("not a picture this app can read".to_owned()),
    };

    let swaps_axes = if matches!(kind, imagesize::ImageType::Jpeg) {
        jpeg_header_exif_swaps(bytes)?
    } else {
        false
    };

    let size = imagesize::blob_size(bytes).map_err(|err| match err {
        imagesize::ImageError::NotSupported => "not a picture this app can read".to_owned(),
        imagesize::ImageError::CorruptedImage | imagesize::ImageError::IoError(_) => {
            "the file is damaged".to_owned()
        }
    })?;

    let (Ok(w), Ok(h)) = (u32::try_from(size.width), u32::try_from(size.height)) else {
        return Err(limits.too_large_reason.to_owned());
    };
    if w == 0 || h == 0 {
        return Err("the file is damaged".to_owned());
    }
    let (w, h) = if matches!(kind, imagesize::ImageType::Gif) {
        let (frame_w, frame_h) = gif_first_frame_extent(bytes)?;
        (w.max(frame_w), h.max(frame_h))
    } else {
        (w, h)
    };
    if limits.exceeds_dimensions(w, h) {
        return Err(limits.too_large_reason.to_owned());
    }
    let oriented_dimensions = if swaps_axes { (h, w) } else { (w, h) };
    Ok(BrowserImageHeader {
        dimensions: (w, h),
        mime,
        oriented_dimensions,
    })
}

/// How far a GIF's first frame reaches, its offset included, read from the frame's
/// descriptor without decoding a pixel. The header names only the logical screen, but
/// browsers grow a GIF whose first frame reaches past that screen to the frame: a 1×1 screen
/// carrying a 16 000 × 16 000 frame would pass the size check and decode at full size.
fn gif_first_frame_extent(bytes: &[u8]) -> Result<(u32, u32), String> {
    let damaged = |_: gif::DecodingError| "the file is damaged".to_owned();
    let mut options = gif::DecodeOptions::new();
    // Only the frame's descriptor is wanted: no LZW decoder is set up for its pixels.
    options.skip_frame_decoding(true);
    let mut decoder = options.read_info(bytes).map_err(damaged)?;
    let frame = decoder
        .next_frame_info()
        .map_err(damaged)?
        .ok_or_else(|| "the file is damaged".to_owned())?;
    Ok((
        u32::from(frame.left) + u32::from(frame.width),
        u32::from(frame.top) + u32::from(frame.height),
    ))
}

/// Validates JPEG segment framing up to `SOFn`/`SOS` (preventing malformed zero-length
/// marker loops) and extracts whether an EXIF Orientation tag (`0x0112`) swaps width and
/// height (values `5..=8`), without decoding any pixels.
fn jpeg_header_exif_swaps(bytes: &[u8]) -> Result<bool, String> {
    jpeg_header(bytes).map(|header| header.swaps)
}

/// What a JPEG's header says, read in place: nothing is copied (an image crate decoder
/// takes the whole file in first) and no pixel decoded.
pub(crate) struct JpegHeader {
    /// Whether an EXIF Orientation tag (`0x0112`) swaps width and height (`5..=8`).
    pub(crate) swaps: bool,
    /// The (width, height) of the first frame (`SOFn`) before the scan, as stored; `None`
    /// without one.
    pub(crate) stored: Option<(u32, u32)>,
}

/// [`JpegHeader`] of `bytes`, its segment framing checked up to `SOS` (see
/// [`jpeg_header_exif_swaps`]).
pub(crate) fn jpeg_header(bytes: &[u8]) -> Result<JpegHeader, String> {
    let damaged = || "the file is damaged".to_owned();
    if bytes.len() < 4 || !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err(damaged());
    }
    let mut pos = 2usize;
    let mut swaps = false;
    let mut stored = None;
    while pos < bytes.len() {
        while bytes.get(pos).is_some_and(|&byte| byte != 0xFF) {
            pos += 1;
        }
        while bytes.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let Some(&marker) = bytes.get(pos) else {
            break;
        };
        pos += 1;
        // Stuffed zero byte, TEM, or RST0..RST7 carry no length field.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        // Start of Scan or End of Image: header metadata is complete.
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // A segment: its length (two bytes, counting themselves), then its data.
        let Some(&[high, low]) = bytes.get(pos..pos.saturating_add(2)) else {
            return Err(damaged());
        };
        let seg_len = usize::from(u16::from_be_bytes([high, low]));
        let Some(segment) = pos
            .checked_add(seg_len)
            .and_then(|end| bytes.get(pos..end))
            .filter(|_| seg_len >= 2)
        else {
            return Err(damaged());
        };
        if marker == 0xE1
            && seg_len > 8
            && let Some(orientation) = segment.get(2..).and_then(parse_exif_orientation)
        {
            swaps = matches!(orientation, 5..=8);
        }
        // A frame header (`SOF0`..`SOF15`; `C4`, `C8` and `CC` are other segments):
        // length, precision, then height and width.
        if (0xC0..=0xCF).contains(&marker)
            && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
            && stored.is_none()
            && let Some(&[h_high, h_low, w_high, w_low]) = segment.get(3..7)
        {
            let height = u16::from_be_bytes([h_high, h_low]);
            let width = u16::from_be_bytes([w_high, w_low]);
            stored = Some((u32::from(width), u32::from(height)));
        }
        pos += seg_len;
    }
    Ok(JpegHeader { swaps, stored })
}

/// Parses EXIF `APP1` payload (`Exif\0\0` + TIFF header + IFD0) for tag `0x0112`
/// (Orientation) with zero allocations.
fn parse_exif_orientation(payload: &[u8]) -> Option<u16> {
    tiff_orientation(payload.strip_prefix(b"Exif\0\0")?)
}

/// [`parse_exif_orientation`] from the TIFF header on, as PNG and WebP hold an Exif block.
pub(crate) fn tiff_orientation(tiff: &[u8]) -> Option<u16> {
    let le = match tiff.get(0..4)? {
        b"II\x2a\x00" => true,
        b"MM\x00\x2a" => false,
        _ => return None,
    };
    let ifd0 = usize::try_from(exif_u32(tiff, le, 4)?).ok()?;
    let count = usize::from(exif_u16(tiff, le, ifd0)?).min(256);
    for i in 0..count {
        let entry = ifd0.checked_add(2 + i * 12)?;
        let tag = exif_u16(tiff, le, entry)?;
        if tag == 0x0112 {
            let kind = exif_u16(tiff, le, entry.checked_add(2)?)?;
            let val_count = exif_u32(tiff, le, entry.checked_add(4)?)?;
            if kind == 3 && val_count == 1 {
                return exif_u16(tiff, le, entry.checked_add(8)?);
            }
            return None;
        }
    }
    None
}

/// The `N` bytes of `tiff` at `offset`, if they are all there. The end is added with a
/// check: offsets come from the file as `u32`, and on wasm32 that is as wide as `usize`,
/// so `offset + N` could overflow.
fn exif_bytes<const N: usize>(tiff: &[u8], offset: usize) -> Option<[u8; N]> {
    tiff.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn exif_u16(tiff: &[u8], le: bool, offset: usize) -> Option<u16> {
    let bytes = exif_bytes(tiff, offset)?;
    Some(if le {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

fn exif_u32(tiff: &[u8], le: bool, offset: usize) -> Option<u32> {
    let bytes = exif_bytes(tiff, offset)?;
    Some(if le {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

/// Returns the user-facing refusal reason (`"too large to show here"`) when `platform`
/// is [`Platform::Browser`], `info` has no usable thumbnail, and its event-declared
/// dimensions already exceed [`DecodeLimits::BROWSER_BITMAP`] (`16 384` side / `50 MP`).
///
/// In that case the app skips downloading the image altogether (both inline and in the
/// viewer) while keeping Save (`s`) working for the original file. The post-download
/// header check in [`check_browser_bitmap_header`] still runs because event-declared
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
/// Columns and rows a custom emoji's picture takes in a line of text or on a reaction:
/// the width of an ordinary emoji, so lines keep their layout.
pub const EMOTE_CELLS: (u16, u16) = (2, 1);
/// Custom emoji pictures on their way at once. A screen full of new ones is fetched a
/// few at a time, the rest in later frames.
pub const EMOTE_IN_FLIGHT: usize = 6;

pub type Pixels = Arc<DynamicImage>;

/// A decoded picture, scaled down to what is useful on a screen.
#[derive(Clone)]
pub struct Decoded {
    pub pixels: Pixels,
    /// Pixel size of the file before scaling down.
    pub original: (u32, u32),
    /// The file is of a kind that can have more than one frame (see [`animation`]).
    pub moves: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Kitty {
        /// The terminal accepts compressed transmissions.
        compress: bool,
        /// Pictures can have frames, and play by themselves.
        animate: bool,
    },
    Halfblocks,
}

/// How pictures get onto this terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Graphics {
    /// `None`: pictures are off.
    pub protocol: Option<Protocol>,
    /// Size of one cell in pixels. A guess with the right proportions for half blocks.
    pub font: (u16, u16),
}

const NOMINAL_FONT: (u16, u16) = (10, 20);

impl Graphics {
    pub fn off() -> Self {
        Self {
            protocol: None,
            font: NOMINAL_FONT,
        }
    }

    pub fn halfblocks() -> Self {
        Self {
            protocol: Some(Protocol::Halfblocks),
            font: NOMINAL_FONT,
        }
    }

    /// Whether animated pictures can play here.
    pub fn animates(&self) -> bool {
        matches!(self.protocol, Some(Protocol::Kitty { animate: true, .. }))
    }
}

/// The cells a picture of `pixels` takes when it must fit into `max` cells: scaled down
/// to fit, proportions kept, never scaled up.
pub fn fit_cells(pixels: (u32, u32), font: (u16, u16), max: (u16, u16)) -> (u16, u16) {
    let (max_cols, max_rows) = (max.0.max(1), max.1.max(1));
    let (width, height) = (f64::from(pixels.0.max(1)), f64::from(pixels.1.max(1)));
    let (font_width, font_height) = (f64::from(font.0.max(1)), f64::from(font.1.max(1)));
    let scale = (f64::from(max_cols) * font_width / width)
        .min(f64::from(max_rows) * font_height / height)
        .min(1.0);
    // A hair is taken off so that an exact fit does not round up to one more cell.
    let cells = |pixels: f64, cell: f64, max: u16| {
        ((pixels * scale / cell) - 1e-6)
            .ceil()
            .clamp(1.0, f64::from(max)) as u16
    };
    (
        cells(width, font_width, max_cols),
        cells(height, font_height, max_rows),
    )
}

/// How many of the rows of `size` cells a picture of `pixels` covers completely: it is
/// scaled to fit into them, from their top left corner on. The last row is often covered
/// in part only.
pub fn rows_covered(pixels: (u32, u32), font: (u16, u16), size: (u16, u16)) -> u16 {
    let (width, height) = (f64::from(pixels.0.max(1)), f64::from(pixels.1.max(1)));
    let (row, rows) = (f64::from(font.1.max(1)), f64::from(size.1));
    let scale = (f64::from(size.0) * f64::from(font.0) / width).min(rows * row / height);
    ((height * scale).round() / row).floor().min(rows) as u16
}

/// The most cells a picture may take between messages in a pane this wide.
pub fn inline_limit(width: usize) -> (u16, u16) {
    let cols = MAX_COLS
        .min(u16::try_from(width).unwrap_or(u16::MAX))
        .max(1);
    // A narrow pane also gets less height, or one picture would fill the screen.
    (cols, MAX_ROWS.min((cols / 3).max(3)))
}

/// Decodes a downloaded file and scales it down to fit `max` pixels. Runs on a blocking
/// thread natively (the browser decodes message pictures and avatars via browser-native
/// `createImageBitmap` / `<img>`, never Rust decoders). The error is a short reason for
/// the user.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
pub fn decode(bytes: &[u8], max: (u32, u32)) -> Result<Decoded, String> {
    decode_within(bytes, max, None)
}

/// [`decode`], stopping early once `deadline` has passed.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
pub fn decode_within(
    bytes: &[u8],
    max: (u32, u32),
    deadline: Option<Instant>,
) -> Result<Decoded, String> {
    decode_with_limits_within(bytes, max, DecodeLimits::for_target(), deadline)
}

/// One component of a JPEG's frame: its id, and how many blocks of 8 by 8 values each MCU
/// (the smallest piece of a picture that has all components) has of it, across and down.
struct JpegComponent {
    id: u8,
    across: u32,
    down: u32,
}

/// What a JPEG says before its first scan's data, as far as it decides what decoding takes.
struct JpegFrame<'a> {
    /// The marker of the frame header, `0xC0` to `0xC3`.
    process: u8,
    /// (width, height), as stored.
    size: (u32, u32),
    /// One to four of them.
    components: Vec<JpegComponent>,
    /// How many components the first scan has.
    first_scan: usize,
    /// The file from the first scan's marker on.
    scans: &'a [u8],
}

impl<'a> JpegFrame<'a> {
    /// Of `bytes`, whose decoder says that they are `width` by `height`. `None` unless
    /// every segment up to the first scan follows right on the one before, is of a kind an
    /// ordinary JPEG has there, and there is one frame header, a valid one of that size.
    /// Decoders pass over anything else each in their own way, and could end up at another
    /// frame than this; the size can also come from a segment of its own (`DNL`).
    fn read(bytes: &'a [u8], width: u32, height: u32) -> Option<Self> {
        let mut rest = bytes.strip_prefix(&[0xFF, 0xD8])?;
        let mut frame: Option<Self> = None;
        loop {
            let from = rest;
            rest = rest.strip_prefix(&[0xFF])?;
            // Any number of fill bytes may stand before a marker.
            while let Some(after) = rest.strip_prefix(&[0xFF]) {
                rest = after;
            }
            let (&marker, after) = rest.split_first()?;
            let length = usize::from(u16::from_be_bytes(*after.first_chunk()?));
            let (segment, next) = after.split_at_checked(length)?;
            let segment = segment.get(2..)?;
            match marker {
                0xC0..=0xC3 if frame.is_none() => frame = Some(Self::header(marker, segment)?),
                0xDA => {
                    let mut frame = frame.filter(|frame| frame.size == (width, height))?;
                    frame.first_scan = usize::from(*segment.first()?);
                    frame.scans = from;
                    return Some(frame);
                }
                // Tables, the restart interval, `APPn` and comments.
                0xC4 | 0xDB | 0xDD | 0xE0..=0xEF | 0xFE => {}
                _ => return None,
            }
            rest = next;
        }
    }

    /// A frame header's `segment`, after its length.
    fn header(process: u8, segment: &[u8]) -> Option<Self> {
        let (&[_, h_high, h_low, w_high, w_low, count], components) =
            segment.split_first_chunk()?;
        let (components, []) = components.as_chunks::<3>() else {
            return None;
        };
        let several = components.len() > 1;
        let components = components
            .iter()
            .map(|&[id, factors, _]| {
                let (across, down) = (u32::from(factors >> 4), u32::from(factors & 0x0F));
                let valid = (1..=4).contains(&across) && (1..=4).contains(&down);
                // A single one is a block at a time, whatever its factors say.
                let (across, down) = if several { (across, down) } else { (1, 1) };
                valid.then_some(JpegComponent { id, across, down })
            })
            .collect::<Option<Vec<_>>>()?;
        (components.len() == usize::from(count) && (1..=4).contains(&count)).then(|| Self {
            process,
            size: (
                u32::from(u16::from_be_bytes([w_high, w_low])),
                u32::from(u16::from_be_bytes([h_high, h_low])),
            ),
            components,
            first_scan: 0,
            scans: &[],
        })
    }

    /// How many blocks the whole picture has of each component, in whole MCUs.
    fn blocks(&self) -> Vec<u64> {
        let most = |of: fn(&JpegComponent) -> u32| self.components.iter().map(of).max();
        let across = most(|component| component.across).unwrap_or(1);
        let down = most(|component| component.down).unwrap_or(1);
        let mcus = jpeg_mcus(self.size, across, down);
        self.components
            .iter()
            .map(|component| mcus.saturating_mul(u64::from(component.across * component.down)))
            .collect()
    }
}

/// How many MCUs of `across` by `down` blocks cover a picture.
fn jpeg_mcus((width, height): (u32, u32), across: u32, down: u32) -> u64 {
    u64::from(width.div_ceil(8 * across)).saturating_mul(u64::from(height.div_ceil(8 * down)))
}

/// The most blocks a JPEG of this size can have: four components with all the blocks an MCU
/// can have of one. What is assumed where [`JpegFrame::read`] finds no ordinary header, so
/// that one its decoder reads otherwise is never taken for less than it is.
fn jpeg_most_blocks(size: (u32, u32)) -> u64 {
    jpeg_mcus(size, 4, 4).saturating_mul(4 * 4 * 4)
}

/// How many bytes `zune-jpeg` keeps while it decodes a JPEG of `width` by `height`, apart
/// from the file, the finished pixels and some rows of them: the coefficients of the whole
/// picture, where it cannot finish one row of blocks after the other. That is so for a
/// progressive one, and for a baseline one whose first scan does not have all components
/// (also if no other scan comes).
fn jpeg_kept_bytes(bytes: &[u8], width: u32, height: u32) -> u64 {
    // An `i32` for each of a block's 64 values.
    const BASELINE: u64 = 64 * 4;
    // An `i16` for each, and a `u64` that says which are not zero.
    const PROGRESSIVE: u64 = 64 * 2 + 8;
    let Some(frame) = JpegFrame::read(bytes, width, height) else {
        return jpeg_most_blocks((width, height)).saturating_mul(BASELINE);
    };
    let of_a_block = match frame.process {
        0xC0 | 0xC1 if frame.first_scan != frame.components.len() => BASELINE,
        0xC2 => PROGRESSIVE,
        // Finished row by row, and so is a lossless one (`0xC3`).
        _ => 0,
    };
    let blocks = frame.blocks().into_iter().fold(0, u64::saturating_add);
    blocks.saturating_mul(of_a_block)
}

/// The most blocks that all scans of a JPEG together may go over. A decoder goes over all
/// blocks of a scan even if the file has hardly any data for them: a hundred scans of a
/// picture of 67 megapixels took it up to a minute, with no look at the time in between.
/// The usual ten scans of a progressive photo go over less than ten million blocks at the
/// largest size that is decoded.
const MAX_JPEG_BLOCKS: u64 = 32 * 1024 * 1024;

/// The ids of the components of every scan that a decoder could find in `bytes`: all that
/// has the marker and the length of a scan's header, wherever it stands. The two decoders
/// go from one segment to the next in different ways, and a file made for it can have one
/// of them find scans where the other, or a walk of our own, passes over them.
fn jpeg_scans(bytes: &[u8]) -> impl Iterator<Item = impl Iterator<Item = u8>> {
    let markers = bytes.windows(2).enumerate();
    let markers = markers.filter(|(_, marker)| *marker == [0xFF, 0xDA]);
    markers.filter_map(|(at, _)| {
        // The length, the number of components, then an id and a byte for each.
        let (&[high, low, count], components) = bytes.get(at + 2..)?.split_first_chunk()?;
        let length = u16::from_be_bytes([high, low]);
        let valid = (1..=4).contains(&count) && length == 6 + 2 * u16::from(count);
        let components = components.as_chunks::<2>().0.iter();
        valid.then(|| components.take(usize::from(count)).map(|&[id, _]| id))
    })
}

/// Refuses a JPEG whose scans are too much work: more than [`MAX_JPEG_BLOCKS`] in all, or a
/// baseline one that has more scans than components before each component had one, where
/// one is enough. (Files with a scan or two after that exist.)
fn check_jpeg_scans(bytes: &[u8], width: u32, height: u32) -> image::ImageResult<()> {
    let Some(frame) = JpegFrame::read(bytes, width, height) else {
        let scans = jpeg_scans(bytes).count() as u64;
        let work = jpeg_most_blocks((width, height)).saturating_mul(scans);
        return if work > MAX_JPEG_BLOCKS {
            Err(too_much_for_memory())
        } else {
            Ok(())
        };
    };
    // The id and the blocks of each component, and whether it had a scan.
    let ids = frame.components.iter().map(|component| component.id);
    let mut components: Vec<_> = ids
        .zip(frame.blocks())
        .map(|(id, blocks)| (id, blocks, false))
        .collect();
    let mut work = 0u64;
    for (before, scan) in jpeg_scans(frame.scans).enumerate() {
        let whole = components.iter().all(|&(.., seen)| seen);
        if frame.process != 0xC2 && !whole && before >= components.len() {
            return Err(damaged_jpeg("scans that repeat"));
        }
        for id in scan {
            // Of two components with one id the decoders take the first.
            if let Some((_, blocks, seen)) = components.iter_mut().find(|(one, ..)| *one == id) {
                work = work.saturating_add(*blocks);
                *seen = true;
            }
        }
        if work > MAX_JPEG_BLOCKS {
            return Err(too_much_for_memory());
        }
    }
    Ok(())
}

/// Decodes the pixels of a picture whose header `decoder` has read from `bytes`: the one
/// place where the `image` crate decodes a whole picture (`clippy.toml` refuses others). The
/// crate passes a JPEG's decoder no limit for what it keeps besides the pixels, so that is
/// held to `max_alloc` here, whatever was found out about the file before.
pub(crate) fn decode_pixels(
    decoder: impl ImageDecoder,
    bytes: &[u8],
    format: Option<ImageFormat>,
    max_alloc: u64,
) -> image::ImageResult<DynamicImage> {
    if format == Some(ImageFormat::Jpeg) {
        let (width, height) = decoder.dimensions();
        // Its height comes only after the first scan, if at all: what it takes cannot be told.
        if width == 0 || height == 0 {
            return Err(damaged_jpeg("no size"));
        }
        if jpeg_kept_bytes(bytes, width, height) > max_alloc {
            return Err(too_much_for_memory());
        }
        check_jpeg_scans(bytes, width, height)?;
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "the one place: what its decoder takes is checked above"
    )]
    DynamicImage::from_decoder(decoder)
}

/// The `image` crate's own error for a JPEG that no decoder needs to see.
fn damaged_jpeg(why: &'static str) -> image::ImageError {
    image::ImageError::Decoding(image::error::DecodingError::new(
        ImageFormat::Jpeg.into(),
        why,
    ))
}

/// The `image` crate's own error for a picture that is over a limit.
fn too_much_for_memory() -> image::ImageError {
    image::ImageError::Limits(image::error::LimitError::from_kind(
        image::error::LimitErrorKind::InsufficientMemory,
    ))
}

/// Maximum Start of Scan (`0xFF 0xDA`) segments accepted in one JPEG, matching
/// `zune-jpeg`.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
const MAX_JPEG_SCANS: usize = 100;

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
const TIMED_OUT_REASON: &str = "took too long to load";

/// Walks JPEG marker segments and skips entropy-coded scan bytes (stuffed `0xFF 0x00`
/// and restart markers `RST0..=RST7`), stopping as soon as more than `max_scans` SOS
/// markers are seen. Returns `Ok(None)` above the limit, how many bytes the scans have
/// within it, or `Err(())` for a missing SOI or truncated/invalid segment length.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
fn jpeg_scan_bytes(bytes: &[u8], max_scans: usize) -> Result<Option<usize>, ()> {
    if bytes.get(..2) != Some(&[0xFF, 0xD8][..]) {
        return Err(());
    }
    let mut pos = 2usize;
    let mut scans = 0usize;
    let mut coded = 0usize;
    // Where the scan begins that `pos` is in.
    let mut scan: Option<usize> = None;
    while pos < bytes.len() {
        let Some(rest) = bytes.get(pos..) else {
            break;
        };
        let Some(offset) = rest.iter().position(|&b| b == 0xFF) else {
            break;
        };
        pos = pos.saturating_add(offset);
        let before = pos;
        while bytes.get(pos) == Some(&0xFF) {
            pos = pos.saturating_add(1);
        }
        let Some(&marker) = bytes.get(pos) else {
            break;
        };
        pos = pos.saturating_add(1);
        if let Some(start) = scan {
            if marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
                continue;
            }
            coded = coded.saturating_add(before.saturating_sub(start));
            scan = None;
            if marker == 0x01 {
                continue;
            }
        } else if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 {
            break;
        }
        if marker == 0xD8 {
            continue;
        }
        let Some(&[high, low]) = bytes.get(pos..pos.saturating_add(2)) else {
            return Err(());
        };
        let seg_len = usize::from(u16::from_be_bytes([high, low]));
        if seg_len < 2 {
            return Err(());
        }
        let Some(next) = pos.checked_add(seg_len) else {
            return Err(());
        };
        if next > bytes.len() {
            return Err(());
        }
        pos = next;
        if marker == 0xDA {
            scans = scans.saturating_add(1);
            if scans > max_scans {
                return Ok(None);
            }
            scan = Some(pos);
        }
    }
    // A file that was cut off ends within one.
    let cut = scan.map_or(0, |start| bytes.len().saturating_sub(start));
    Ok(Some(coded.saturating_add(cut)))
}

/// Whether scans of so many bytes can hold a whole picture of this size: each block of
/// 8 by 8 pixels takes a bit at least. `jpeg-decoder` makes up the blocks that are not
/// there, at more than ten times the cost of a photo's, and most often fails at the end;
/// the other decoder leaves them out.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
fn jpeg_may_be_whole(scan_bytes: usize, width: u32, height: u32) -> bool {
    let blocks = u64::from(width.div_ceil(8)) * u64::from(height.div_ceil(8));
    scan_bytes as u64 >= blocks.div_ceil(8)
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
fn deadline_expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|limit| Instant::now() >= limit)
}

/// Number of read bytes/calls between clock checks in [`DeadlineCursor`].
/// `jpeg-decoder` reads one byte at a time (`read_u8`), so amortizing the clock query
/// over 4,096 reads avoids doubling decode time while still stopping promptly once the
/// deadline passes.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
const DEADLINE_CHECK_STRIDE: usize = 4096;

/// Byte-slice reader that fails with [`std::io::ErrorKind::TimedOut`] once `deadline`
/// has passed. Checks the clock on the first read and then every
/// [`DEADLINE_CHECK_STRIDE`] bytes/reads.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
struct DeadlineCursor<'a> {
    inner: Cursor<&'a [u8]>,
    deadline: Option<Instant>,
    /// Remaining read/seek budget before the next clock check (`0` checks immediately).
    until_check: usize,
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
impl<'a> DeadlineCursor<'a> {
    fn new(bytes: &'a [u8], deadline: Option<Instant>) -> Self {
        Self {
            inner: Cursor::new(bytes),
            deadline,
            until_check: 0,
        }
    }

    fn check(&mut self, work: usize) -> std::io::Result<()> {
        if self.deadline.is_none() {
            return Ok(());
        }
        if self.until_check == 0 {
            if deadline_expired(self.deadline) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    TIMED_OUT_REASON,
                ));
            }
            self.until_check = DEADLINE_CHECK_STRIDE;
        }
        self.until_check = self.until_check.saturating_sub(work.max(1));
        Ok(())
    }
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
impl std::io::Read for DeadlineCursor<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.check(buf.len())?;
        self.inner.read(buf)
    }
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
impl std::io::BufRead for DeadlineCursor<'_> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.check(1)?;
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.until_check = self.until_check.saturating_sub(amt);
        self.inner.consume(amt);
    }
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
impl std::io::Seek for DeadlineCursor<'_> {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.check(1)?;
        self.inner.seek(pos)
    }
}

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

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
const fn orientation_swaps_axes(orientation: image::metadata::Orientation) -> bool {
    matches!(
        orientation,
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    )
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
enum JpegScaledError {
    TooLarge,
    Damaged,
    TimedOut,
    Fallback,
}

/// Decodes a large JPEG with IDCT downscaling (`1/2`, `1/4`, or `1/8` via
/// [`jpeg_decoder::Decoder::scale`]) so a 12 MP phone camera photo decodes at ~0.19 MP
/// (~570 KiB) instead of allocating a 48 MiB full-resolution buffer, while preserving
/// EXIF orientation and true original dimensions. Callers enforce
/// [`jpeg_scan_bytes`]' limit before invoking this helper.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
fn decode_jpeg_scaled(
    bytes: &[u8],
    max: (u32, u32),
    decode_limits: DecodeLimits,
    deadline: Option<Instant>,
) -> Result<Decoded, JpegScaledError> {
    let map_err = |err: jpeg_decoder::Error| {
        if matches!(&err, jpeg_decoder::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut)
            || deadline_expired(deadline)
        {
            JpegScaledError::TimedOut
        } else {
            JpegScaledError::Fallback
        }
    };
    if deadline_expired(deadline) {
        return Err(JpegScaledError::TimedOut);
    }
    let mut decoder = jpeg_decoder::Decoder::new(DeadlineCursor::new(bytes, deadline));
    decoder.read_info().map_err(map_err)?;
    let info = decoder.info().ok_or(JpegScaledError::Damaged)?;
    let (orig_w, orig_h) = (u32::from(info.width), u32::from(info.height));
    if orig_w == 0 || orig_h == 0 {
        return Err(JpegScaledError::Damaged);
    }
    if info.coding_process == jpeg_decoder::CodingProcess::Lossless {
        return Err(JpegScaledError::Fallback);
    }
    if orig_w > MAX_DECODE_SIDE || orig_h > MAX_DECODE_SIDE {
        return Err(JpegScaledError::TooLarge);
    }
    let orientation = image::codecs::jpeg::JpegDecoder::new(DeadlineCursor::new(bytes, deadline))
        .ok()
        .and_then(|mut d| d.orientation().ok())
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    if deadline_expired(deadline) {
        return Err(JpegScaledError::TimedOut);
    }
    let req = if orientation_swaps_axes(orientation) {
        (max.1, max.0)
    } else {
        max
    };
    let (fit_w, fit_h) = fit_within((orig_w, orig_h), req);
    let (scaled_w, scaled_h) = decoder
        .scale(
            fit_w.min(u32::from(u16::MAX)) as u16,
            fit_h.min(u32::from(u16::MAX)) as u16,
        )
        .map_err(map_err)?;
    let (sw, sh) = (u32::from(scaled_w), u32::from(scaled_h));
    if sw == 0 || sh == 0 {
        return Err(JpegScaledError::Damaged);
    }
    if decode_limits.exceeds_dimensions(sw, sh) {
        return Err(JpegScaledError::TooLarge);
    }
    if info.coding_process == jpeg_decoder::CodingProcess::DctProgressive {
        // Progressive JPEGs accumulate full-resolution DCT coefficients across scans before
        // running scaled IDCT; bound the worst-case i16 coefficient buffer against `max_alloc`.
        let bytes_per_pixel = u64::try_from(info.pixel_format.pixel_bytes())
            .unwrap_or(4)
            .saturating_mul(2);
        let approx_coeff_bytes = u64::from(orig_w)
            .saturating_mul(u64::from(orig_h))
            .saturating_mul(bytes_per_pixel);
        if approx_coeff_bytes > decode_limits.max_alloc {
            return Err(JpegScaledError::TooLarge);
        }
    }
    decoder.set_max_decoding_buffer_size(
        usize::try_from(decode_limits.max_alloc).unwrap_or(usize::MAX),
    );
    let pixels = decoder.decode().map_err(map_err)?;
    let pixel_format = decoder.info().map_or(info.pixel_format, |i| i.pixel_format);
    let mut image = match pixel_format {
        jpeg_decoder::PixelFormat::L8 => {
            GrayImage::from_raw(sw, sh, pixels).map(DynamicImage::ImageLuma8)
        }
        jpeg_decoder::PixelFormat::L16 => {
            let samples: Vec<u16> = pixels
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            image::ImageBuffer::<Luma<u16>, Vec<u16>>::from_raw(sw, sh, samples)
                .map(DynamicImage::ImageLuma16)
        }
        jpeg_decoder::PixelFormat::RGB24 => {
            RgbImage::from_raw(sw, sh, pixels).map(DynamicImage::ImageRgb8)
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            let mut rgb = Vec::with_capacity((sw as usize).saturating_mul(sh as usize) * 3);
            for inks in pixels.as_chunks::<4>().0 {
                // 255 is all of an ink here, and none of it in the file, as Adobe writes
                // them (`zune-jpeg` and libjpeg-turbo take every file for one of those).
                let [c, m, y, k] = inks.map(|ink| u32::from(255 - ink));
                rgb.extend([c, m, y].map(|light| ((light * k + 127) / 255) as u8));
            }
            RgbImage::from_raw(sw, sh, rgb).map(DynamicImage::ImageRgb8)
        }
    }
    .ok_or(JpegScaledError::Damaged)?;
    image.apply_orientation(orientation);
    let image = if image.width() > max.0 || image.height() > max.1 {
        image.thumbnail(max.0, max.1)
    } else {
        image
    };
    let original = if orientation_swaps_axes(orientation) {
        (orig_h, orig_w)
    } else {
        (orig_w, orig_h)
    };
    let pixels = Arc::new(DynamicImage::ImageRgba8(image.into_rgba8()));
    Ok(Decoded {
        pixels,
        original,
        moves: false,
    })
}

/// [`decode`] with explicit [`DecodeLimits`], so browser and native limits are both
/// unit-tested natively.
#[cfg(any(test, feature = "bench-pictures", feature = "fuzzing"))]
pub fn decode_with_limits(
    bytes: &[u8],
    max: (u32, u32),
    decode_limits: DecodeLimits,
) -> Result<Decoded, String> {
    decode_with_limits_within(bytes, max, decode_limits, None)
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
fn decode_with_limits_within(
    bytes: &[u8],
    max: (u32, u32),
    decode_limits: DecodeLimits,
    deadline: Option<Instant>,
) -> Result<Decoded, String> {
    if deadline_expired(deadline) {
        return Err(TIMED_OUT_REASON.to_owned());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(decode_limits.max_side);
    limits.max_image_height = Some(decode_limits.max_side);
    limits.max_alloc = Some(decode_limits.max_alloc);
    let mut reader = ImageReader::new(DeadlineCursor::new(bytes, deadline))
        .with_guessed_format()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::TimedOut || deadline_expired(deadline) {
                TIMED_OUT_REASON.to_owned()
            } else {
                "not a picture this app can read".to_owned()
            }
        })?;
    let too_large = decode_limits.too_large_reason;
    let reason = |err: image::ImageError| {
        #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageError")]
        match err {
            image::ImageError::Limits(_) => too_large.to_owned(),
            image::ImageError::Unsupported(_) => "not a picture this app can read".to_owned(),
            image::ImageError::IoError(io) if io.kind() == std::io::ErrorKind::TimedOut => {
                TIMED_OUT_REASON.to_owned()
            }
            _ if deadline_expired(deadline) => TIMED_OUT_REASON.to_owned(),
            _ => "the file is damaged".to_owned(),
        }
    };
    if reader.format() == Some(ImageFormat::Jpeg) {
        let scan_bytes = match jpeg_scan_bytes(bytes, MAX_JPEG_SCANS) {
            Ok(Some(scan_bytes)) => Some(scan_bytes),
            Ok(None) => return Err("the file is damaged".to_owned()),
            // A malformed or truncated marker segment skips `jpeg-decoder` and lets
            // `ImageReader` (whose decoder enforces its own 100-scan limit) decide.
            Err(()) => None,
        };
        if let Some(scan_bytes) = scan_bytes {
            let mut probe = jpeg_decoder::Decoder::new(DeadlineCursor::new(bytes, deadline));
            if let Err(err) = probe.read_info() {
                if matches!(err, jpeg_decoder::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut)
                    || deadline_expired(deadline)
                {
                    return Err(TIMED_OUT_REASON.to_owned());
                }
            } else if let Some(info) = probe.info() {
                let (w, h) = (u32::from(info.width), u32::from(info.height));
                check_jpeg_scans(bytes, w, h).map_err(reason)?;
                // Also one that the other decoder would keep too much of: this one needs less
                // where the components come one after the other.
                let large = w > max.0.saturating_mul(2)
                    || h > max.1.saturating_mul(2)
                    || decode_limits.exceeds_dimensions(w, h)
                    || jpeg_kept_bytes(bytes, w, h) > decode_limits.max_alloc;
                if large && jpeg_may_be_whole(scan_bytes, w, h) {
                    match decode_jpeg_scaled(bytes, max, decode_limits, deadline) {
                        Ok(decoded) => return Ok(decoded),
                        Err(JpegScaledError::TooLarge) => return Err(too_large.to_owned()),
                        Err(JpegScaledError::Damaged) => {
                            return Err("the file is damaged".to_owned());
                        }
                        Err(JpegScaledError::TimedOut) => return Err(TIMED_OUT_REASON.to_owned()),
                        Err(JpegScaledError::Fallback) => {
                            if decode_limits.exceeds_dimensions(w, h) {
                                return Err(too_large.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    reader.limits(limits);
    let format = reader.format();
    // The decoder is taken apart from the reader to get at the orientation a camera
    // noted; the reader's own check of the memory needed has to be repeated then.
    let mut decoder = reader.into_decoder().map_err(reason)?;
    // Whatever the file's own format, the pixels may end up as four bytes each
    // (turning the picture, scaling it), so that is what has to fit.
    let (width, height) = decoder.dimensions();
    if decode_limits.exceeds_dimensions(width, height)
        || decoder.total_bytes() > decode_limits.max_alloc
    {
        return Err(too_large.to_owned());
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image =
        decode_pixels(decoder, bytes, format, decode_limits.max_alloc).map_err(reason)?;
    image.apply_orientation(orientation);
    let original = (image.width(), image.height());
    if original.0 == 0 || original.1 == 0 {
        return Err("the file is damaged".to_owned());
    }
    let image = if original.0 > max.0 || original.1 > max.1 {
        // `thumbnail` is the fast way down; quality matters little at this size.
        image.thumbnail(max.0, max.1)
    } else {
        image
    };
    // One pixel format from here on.
    let pixels = Arc::new(DynamicImage::ImageRgba8(image.into_rgba8()));
    Ok(Decoded {
        pixels,
        original,
        moves: animation::may_move(bytes),
    })
}

/// The picture of the demo data: a palette, warm to cool, light at the top.
pub fn demo_picture(width: u32, height: u32) -> DynamicImage {
    let (width, height) = (width.max(1), height.max(1));
    let image = RgbaImage::from_fn(width, height, |x, y| {
        let across = x as f32 / width as f32;
        let down = y as f32 / height as f32;
        // Eight hard-edged swatches, shaded smoothly from top to bottom.
        let swatch = (across * 8.0).floor() / 8.0;
        let hue = 20.0 + swatch * 230.0;
        let lightness = 0.78 - down * 0.5;
        let [r, g, b] = hsl(hue, 0.62, lightness);
        Rgba([r, g, b, 255])
    });
    DynamicImage::ImageRgba8(image)
}

fn hsl(hue: f32, saturation: f32, lightness: f32) -> [u8; 3] {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = (hue.rem_euclid(360.0)) / 60.0;
    let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let lift = lightness - chroma / 2.0;
    [r, g, b].map(|value| ((value + lift).clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Decodes a room picture and makes it a small square, cut from the middle.
#[cfg(any(test, feature = "fuzzing"))]
pub fn decode_avatar(bytes: &[u8]) -> Result<Decoded, String> {
    decode_avatar_within(bytes, None)
}

/// [`decode_avatar`], stopping early once `deadline` has passed.
#[cfg(any(not(target_family = "wasm"), test))]
pub fn decode_avatar_within(bytes: &[u8], deadline: Option<Instant>) -> Result<Decoded, String> {
    // Larger than it is kept at, to leave enough of a non-square one for cutting.
    let decoded = decode_within(bytes, (AVATAR_PIXELS.0 * 4, AVATAR_PIXELS.1 * 4), deadline)?;
    let (width, height) = (decoded.pixels.width(), decoded.pixels.height());
    let side = width.min(height);
    let square = decoded
        .pixels
        .crop_imm((width - side) / 2, (height - side) / 2, side, side);
    let square = if side > AVATAR_PIXELS.0 {
        square.resize_exact(AVATAR_PIXELS.0, AVATAR_PIXELS.1, FilterType::Triangle)
    } else {
        square
    };
    Ok(Decoded {
        pixels: Arc::new(square),
        original: decoded.original,
        // Room pictures stay still.
        moves: false,
    })
}

/// A picture the worker should fetch.
pub struct Request {
    pub key: String,
    pub media: Box<MediaRef>,
    /// File size as stated by the sender.
    pub size: Option<u64>,
    /// The whole file for the viewer, not a small version.
    pub full: bool,
    /// Dynamic device-pixel target for browser server-thumbnail requests and
    /// `createImageBitmap` resizing (`None` outside the browser).
    pub max_pixels: Option<(u32, u32)>,
}

/// How a picture message is laid out in the timeline.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub enum Slot {
    /// Pictures are off: the message shows its text instead.
    Off,
    /// One line saying why there is no picture.
    Failed(String),
    /// Columns and rows kept free for the picture.
    Cells(u16, u16),
}

/// Outside tests: why a picture failed can be an error's own words.
#[cfg(not(test))]
impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::Failed(_) => f.write_str("Failed"),
            Self::Cells(columns, rows) => write!(f, "Cells({columns}, {rows})"),
        }
    }
}

/// "1.2 MB", for titles.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "kB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    let Some(name) = UNITS.get(unit).filter(|_| unit > 0) else {
        return format!("{bytes} B");
    };
    if value < 10.0 {
        format!("{value:.1} {name}")
    } else {
        format!("{value:.0} {name}")
    }
}

/// [`human_size`] of a size that is refused for being over a limit: rounded up to the
/// last digit shown, so that it never reads the same as the limit
/// ([`human_size_down`]) or less. 104,857,601 bytes read "105 MB".
pub fn human_size_up(bytes: u64) -> String {
    human_size(round_shown(bytes, true))
}

/// [`human_size`] of a limit, in a refusal: rounded down to the last digit shown, so
/// that it never reads as more than is taken. 104,857,600 bytes read "104 MB".
pub fn human_size_down(bytes: u64) -> String {
    human_size(round_shown(bytes, false))
}

/// `bytes` rounded, up or down, to the last digit [`human_size`] shows of them: a tenth
/// of the unit below ten of it, a whole one from there. Worked out in whole bytes, so
/// that what is rounded to is shown exactly (1,100 bytes are 1.1 kB, not 1.2).
fn round_shown(bytes: u64, up: bool) -> u64 {
    // The unit `human_size` picks: the largest one that is at most a thousandth of the
    // size, up to GB.
    let mut unit: u64 = 1;
    for _ in 0..3 {
        if bytes / unit < 1000 {
            break;
        }
        unit *= 1000;
    }
    if unit == 1 {
        return bytes;
    }
    let step = if bytes / unit < 10 { unit / 10 } else { unit };
    if up {
        bytes.div_ceil(step).saturating_mul(step)
    } else {
        bytes / step * step
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use crate::model::{ImageInfo, ImageSource, MediaRef};
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::MediaSource;

    /// A small JPEG that says it is large: a frame header of `process` with components of
    /// these sampling `factors`, then a scan of `data` zero bytes for each entry of `scans`
    /// (the ids of its components, from 1). Each block takes a zero bit in a progressive
    /// one's scans, two in a baseline one's.
    pub fn made_up_jpeg(
        process: u8,
        (width, height): (u16, u16),
        factors: &[u8],
        scans: &[&[u8]],
        data: usize,
    ) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
        out.extend([1; 64]);
        for table in [0x00, 0x10] {
            out.extend([0xFF, 0xC4, 0, 20, table, 1]);
            out.extend([0; 16]);
        }
        let count = u8::try_from(factors.len()).unwrap();
        out.extend([0xFF, process, 0, 8 + 3 * count, 8]);
        out.extend(height.to_be_bytes());
        out.extend(width.to_be_bytes());
        out.push(count);
        for (id, &factors) in (1u8..).zip(factors) {
            out.extend([id, factors, 0]);
        }
        for scan in scans {
            let count = u8::try_from(scan.len()).unwrap();
            out.extend([0xFF, 0xDA, 0, 6 + 2 * count, count]);
            out.extend(scan.iter().flat_map(|&id| [id, 0]));
            // A progressive one's scans have the first value of each block (`DC`).
            out.extend([0, if process == 0xC2 { 0 } else { 63 }, 0]);
            out.extend(std::iter::repeat_n(0, data));
        }
        out.extend([0xFF, 0xD9]);
        out
    }

    /// A picture message's info pointing at a made-up Matrix file.
    pub fn remote_image(key: &str, dimensions: Option<(u32, u32)>) -> ImageInfo {
        ImageInfo {
            key: key.to_owned(),
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: MediaSource::Plain(OwnedMxcUri::from(key)),
                thumbnail: None,
            })),
            name: "cat.png".to_owned(),
            caption: None,
            dimensions,
            size: Some(2048),
            mime: Some("image/png".to_owned()),
            sticker: false,
            blurhash: None,
            animated: None,
        }
    }

    pub fn decoded(width: u32, height: u32) -> Decoded {
        Decoded {
            pixels: Arc::new(demo_picture(width, height)),
            original: (width, height),
            moves: false,
        }
    }

    pub fn kitty() -> Graphics {
        Graphics {
            protocol: Some(Protocol::Kitty {
                compress: false,
                animate: false,
            }),
            font: (10, 20),
        }
    }

    /// A terminal that also plays the pictures that move.
    pub fn kitty_that_plays() -> Graphics {
        Graphics {
            protocol: Some(Protocol::Kitty {
                compress: false,
                animate: true,
            }),
            ..kitty()
        }
    }

    /// A GIF of a `screen` whose one frame is `frame` (width, height) at `at` (left, top);
    /// its image data is empty, which the header check never reads.
    pub fn gif_with_frame(screen: (u16, u16), at: (u16, u16), frame: (u16, u16)) -> Vec<u8> {
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&screen.0.to_le_bytes());
        gif.extend_from_slice(&screen.1.to_le_bytes());
        // A global colour table of two entries, background 0, no aspect ratio.
        gif.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        gif.push(0x2c);
        for value in [at.0, at.1, frame.0, frame.1] {
            gif.extend_from_slice(&value.to_le_bytes());
        }
        // No local colour table; LZW minimum code size 2; no data; the trailer.
        gif.extend_from_slice(&[0, 2, 0, 0x3b]);
        gif
    }
}

#[cfg(test)]
mod tests;
