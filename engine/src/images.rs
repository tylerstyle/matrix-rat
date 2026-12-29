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
mod tests {
    use super::*;
    use testing::{gif_with_frame, made_up_jpeg};

    /// An offset at the very end of the address space was read with `offset + 2`, an
    /// overflow (a panic in debug builds) on wasm32, where a `u32` from the file reaches
    /// `usize::MAX`. Natively the same is pinned with `usize::MAX` itself.
    #[test]
    fn exif_offsets_at_the_end_of_the_address_space_read_nothing() {
        let tiff = b"II\x2a\x00\x08\x00\x00\x00";
        assert_eq!(exif_u16(tiff, true, usize::MAX), None);
        assert_eq!(exif_u16(tiff, true, usize::MAX - 1), None);
        assert_eq!(exif_u32(tiff, true, usize::MAX - 3), None);
        assert_eq!(exif_u32(tiff, true, 4), Some(8));
        assert_eq!(exif_u16(tiff, false, 0), Some(0x4949));
        // IFD0 placed as far away as a `u32` goes: no orientation, no panic.
        let far = b"Exif\0\0II\x2a\x00\xff\xff\xff\xff";
        assert_eq!(parse_exif_orientation(far), None);
    }

    #[test]
    fn pictures_fit_their_box_and_keep_their_shape() {
        let font = (10, 20);
        // Smaller than the box: natural size, never scaled up.
        assert_eq!(fit_cells((320, 200), font, (40, 12)), (32, 10));
        assert_eq!(fit_cells((16, 16), font, (40, 12)), (2, 1));
        // Landscape: limited by the width or by the height, whichever comes first.
        assert_eq!(fit_cells((4000, 1000), font, (40, 12)), (40, 5));
        assert_eq!(fit_cells((800, 600), font, (40, 12)), (32, 12));
        // Portrait: limited by the height.
        assert_eq!(fit_cells((600, 2400), font, (40, 12)), (6, 12));
        // Extreme shapes still get at least one cell each way.
        assert_eq!(fit_cells((10_000, 10), font, (40, 12)), (40, 1));
        assert_eq!(fit_cells((1, 100_000), font, (40, 12)), (1, 12));
        // Nonsense input does not panic or return nothing.
        assert_eq!(fit_cells((0, 0), (0, 0), (0, 0)), (1, 1));
        // A different font changes the cell count, not the shape on screen.
        assert_eq!(fit_cells((320, 200), (8, 16), (40, 12)), (39, 12));
        assert_eq!(fit_cells((320, 320), (8, 16), (40, 12)), (24, 12));
    }

    #[test]
    fn narrow_panes_get_smaller_pictures() {
        assert_eq!(inline_limit(100), (40, 12));
        assert_eq!(inline_limit(40), (40, 12));
        assert_eq!(inline_limit(30), (30, 10));
        assert_eq!(inline_limit(12), (12, 4));
        assert_eq!(inline_limit(0), (1, 3));
    }

    #[test]
    fn decoding_scales_down_and_refuses_bombs_and_junk() {
        let mut png = Vec::new();
        demo_picture(1000, 500)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let decoded = decode(&png, THUMBNAIL_PIXELS).unwrap();
        assert_eq!(decoded.original, (1000, 500));
        assert_eq!(
            (decoded.pixels.width(), decoded.pixels.height()),
            (640, 320)
        );
        // Small enough: left as it is.
        let decoded = decode(&png, FULL_PIXELS).unwrap();
        assert_eq!(
            (decoded.pixels.width(), decoded.pixels.height()),
            (1000, 500)
        );

        assert!(decode(b"not a picture at all", THUMBNAIL_PIXELS).is_err());
        assert!(decode(&png[..png.len() / 2], THUMBNAIL_PIXELS).is_err());
        assert!(decode(&[], THUMBNAIL_PIXELS).is_err());

        // A photo taken with the camera on its side is turned upright: the file is
        // 40x20 with a note saying "rotate by 90 degrees".
        let mut jpeg = Vec::new();
        demo_picture(40, 20)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let mut exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
        exif.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
        let mut turned = jpeg[..2].to_vec();
        turned.extend(&exif);
        turned.extend(&jpeg[2..]);
        assert_eq!(decode(&jpeg, FULL_PIXELS).unwrap().original, (40, 20));
        assert_eq!(decode(&turned, FULL_PIXELS).unwrap().original, (20, 40));

        // A grey picture needs one byte per pixel in the file's own format but four
        // once it is turned or scaled: 16384x4100 passes as 67 MB of grey and must
        // still be refused. (Only the header is real; nothing is read beyond it.)
        let mut grey = Vec::new();
        DynamicImage::new_luma8(4, 4)
            .write_to(&mut Cursor::new(&mut grey), image::ImageFormat::Png)
            .unwrap();
        grey[16..20].copy_from_slice(&16_384u32.to_be_bytes());
        grey[20..24].copy_from_slice(&4_100u32.to_be_bytes());
        let crc = crc32(&grey[12..29]);
        grey[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            decode(&grey, THUMBNAIL_PIXELS).err().as_deref(),
            Some("too large to show")
        );
        // The same header with a size that is allowed gets past that check (and then
        // fails on the missing pixels), so it is the size that was refused above.
        grey[16..20].copy_from_slice(&1_000u32.to_be_bytes());
        let crc = crc32(&grey[12..29]);
        grey[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            decode(&grey, THUMBNAIL_PIXELS).err().as_deref(),
            Some("the file is damaged")
        );

        // A small file that unpacks into something enormous is refused.
        let mut bomb = Vec::new();
        DynamicImage::new_luma8(MAX_DECODE_SIDE + 1, 1)
            .write_to(&mut Cursor::new(&mut bomb), image::ImageFormat::Png)
            .unwrap();
        assert!(bomb.len() < 1000);
        assert_eq!(
            decode(&bomb, THUMBNAIL_PIXELS).err().as_deref(),
            Some("too large to show")
        );
    }

    /// One chunk of a PNG file: its length, its type and data, and their checksum.
    pub(super) fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend(kind);
        chunk.extend(data);
        let crc = crc32(&chunk[4..]);
        chunk.extend(crc.to_be_bytes());
        chunk
    }

    /// The chunks of a PNG file as (type, data).
    pub(super) fn png_chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut chunks = Vec::new();
        let mut at = 8;
        while at + 8 <= file.len() {
            let length = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = file[at + 4..at + 8].try_into().unwrap();
            chunks.push((kind, file[at + 8..at + 8 + length].to_vec()));
            at += 12 + length;
        }
        chunks
    }

    pub(super) const FIRST: Rgba<u8> = Rgba([220, 30, 30, 255]);
    pub(super) const SECOND: Rgba<u8> = Rgba([30, 30, 220, 255]);
    pub(super) const ANIMATED: (u32, u32) = (8, 6);

    /// Whether `pixel` is `colour`, give or take a shade: a GIF keeps its colours in a
    /// table, and an animated WebP rounds them when a frame is laid on its canvas.
    pub(super) fn same_colour(pixel: [u8; 4], colour: Rgba<u8>) -> bool {
        pixel
            .iter()
            .zip(colour.0)
            .all(|(got, want)| got.abs_diff(want) <= 12)
    }

    /// A GIF of two frames: the first all `FIRST`, the second all `SECOND`.
    pub(super) fn animated_gif() -> Vec<u8> {
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder
                .encode_frames([FIRST, SECOND].map(|colour| {
                    image::Frame::new(RgbaImage::from_pixel(ANIMATED.0, ANIMATED.1, colour))
                }))
                .unwrap();
        }
        gif
    }

    /// The same as an animated PNG: the picture of a plain PNG is the first frame, the
    /// second one follows in the chunks that only an animation has.
    pub(super) fn animated_png() -> Vec<u8> {
        let still = |colour| {
            let mut png = Vec::new();
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(ANIMATED.0, ANIMATED.1, colour))
                .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            png
        };
        let (first, second) = (still(FIRST), still(SECOND));
        let frame_control = |sequence: u32| {
            let mut data = sequence.to_be_bytes().to_vec();
            data.extend(ANIMATED.0.to_be_bytes());
            data.extend(ANIMATED.1.to_be_bytes());
            // At the top left corner, a tenth of a second, drawn over what was there.
            data.extend([0u8; 8]);
            data.extend(1u16.to_be_bytes());
            data.extend(10u16.to_be_bytes());
            data.extend([0u8, 0]);
            png_chunk(b"fcTL", &data)
        };
        let mut apng = first[..8].to_vec();
        for (kind, data) in png_chunks(&first) {
            match &kind {
                b"IHDR" => {
                    apng.extend(png_chunk(&kind, &data));
                    // Two frames, played for ever.
                    apng.extend(png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
                    apng.extend(frame_control(0));
                }
                b"IEND" => {}
                _ => apng.extend(png_chunk(&kind, &data)),
            }
        }
        apng.extend(frame_control(1));
        let mut sequence = 2u32;
        for (kind, data) in png_chunks(&second) {
            if &kind == b"IDAT" {
                let mut frame = sequence.to_be_bytes().to_vec();
                frame.extend(data);
                apng.extend(png_chunk(b"fdAT", &frame));
                sequence += 1;
            }
        }
        apng.extend(png_chunk(b"IEND", &[]));
        apng
    }

    /// One chunk of a WebP file: its type, its length and its data, padded to an even
    /// length.
    fn riff_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = kind.to_vec();
        chunk.extend((data.len() as u32).to_le_bytes());
        chunk.extend(data);
        if !data.len().is_multiple_of(2) {
            chunk.push(0);
        }
        chunk
    }

    /// The same as an animated WebP: two frames that each fill the canvas.
    pub(super) fn animated_webp() -> Vec<u8> {
        // The picture data of a still WebP of one colour, as the frames hold it.
        let still = |colour| {
            let mut webp = Vec::new();
            let pixels = RgbaImage::from_pixel(ANIMATED.0, ANIMATED.1, colour);
            image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
                .encode(
                    pixels.as_raw(),
                    ANIMATED.0,
                    ANIMATED.1,
                    image::ExtendedColorType::Rgba8,
                )
                .unwrap();
            assert_eq!(&webp[12..16], b"VP8L");
            let length = u32::from_le_bytes(webp[16..20].try_into().unwrap()) as usize;
            webp[20..20 + length].to_vec()
        };
        let three = |value: u32| value.to_le_bytes()[..3].to_vec();
        let frame = |colour| {
            // At the top left corner, as large as the canvas, a tenth of a second.
            let mut data = [three(0), three(0)].concat();
            data.extend(three(ANIMATED.0 - 1));
            data.extend(three(ANIMATED.1 - 1));
            data.extend(three(100));
            data.push(0);
            data.extend(riff_chunk(b"VP8L", &still(colour)));
            riff_chunk(b"ANMF", &data)
        };
        // Animated, with transparency; then the size of the canvas.
        let mut header = vec![0b0001_0010, 0, 0, 0];
        header.extend(three(ANIMATED.0 - 1));
        header.extend(three(ANIMATED.1 - 1));
        let mut body = b"WEBP".to_vec();
        body.extend(riff_chunk(b"VP8X", &header));
        // No background colour, played for ever.
        body.extend(riff_chunk(b"ANIM", &[0; 6]));
        body.extend(frame(FIRST));
        body.extend(frame(SECOND));
        let mut webp = b"RIFF".to_vec();
        webp.extend((body.len() as u32).to_le_bytes());
        webp.extend(body);
        webp
    }

    /// An animated sticker (GIF, animated PNG, animated WebP) is shown as a still
    /// picture: its first frame. (That the later frames are not read is shown for the
    /// GIF only, by cutting it off inside its second frame.)
    #[test]
    fn an_animated_picture_is_shown_as_its_first_frame() {
        use image::AnimationDecoder;

        // What is tested are animations: each file holds two frames.
        let gif = animated_gif();
        let frames = image::codecs::gif::GifDecoder::new(Cursor::new(&gif))
            .unwrap()
            .into_frames()
            .count();
        assert_eq!(frames, 2);
        let png = animated_png();
        let frames = image::codecs::png::PngDecoder::new(Cursor::new(&png))
            .unwrap()
            .apng()
            .unwrap()
            .into_frames()
            .map(|frame| frame.unwrap().into_buffer().get_pixel(0, 0).0)
            .collect::<Vec<_>>();
        assert_eq!(frames, [FIRST.0, SECOND.0]);
        let webp = animated_webp();
        let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(&webp)).unwrap();
        assert!(decoder.has_animation());
        let frames = decoder
            .into_frames()
            .map(|frame| frame.unwrap().into_buffer().get_pixel(0, 0).0)
            .collect::<Vec<_>>();
        // Laying a frame on the canvas rounds its colours: a shade off is the same.
        assert_eq!(frames.len(), 2);
        assert!(same_colour(frames[0], FIRST) && same_colour(frames[1], SECOND));

        for (kind, file) in [("gif", &gif), ("png", &png), ("webp", &webp)] {
            let decoded =
                decode(file, THUMBNAIL_PIXELS).unwrap_or_else(|why| panic!("{kind}: {why}"));
            assert_eq!(decoded.original, ANIMATED, "{kind}");
            let shown = decoded.pixels.to_rgba8();
            for (x, y) in [(0, 0), (ANIMATED.0 - 1, ANIMATED.1 - 1)] {
                let pixel = shown.get_pixel(x, y).0;
                let close = same_colour(pixel, FIRST);
                assert!(close, "{kind} at {x},{y}: {pixel:?}");
            }
        }

        // A GIF cut off inside its second frame still shows its first: the rest of
        // the file is not looked at.
        let cut = &gif[..gif.len() - 12];
        assert_eq!(decode(cut, THUMBNAIL_PIXELS).unwrap().original, ANIMATED);
    }

    /// The canvas of an animation is what has to fit into memory, however small its
    /// frames and its file are.
    #[test]
    fn an_animation_with_an_enormous_canvas_is_refused() {
        // A GIF says its canvas size in bytes 6 to 9.
        let mut gif = animated_gif();
        gif[6..8].copy_from_slice(&16_000u16.to_le_bytes());
        gif[8..10].copy_from_slice(&16_000u16.to_le_bytes());
        assert_eq!(
            decode(&gif, THUMBNAIL_PIXELS).err().as_deref(),
            Some("too large to show")
        );
        // A WebP, in its header chunk: one less than the width and the height, in
        // three bytes each, after the RIFF header (12), the chunk's own (8) and the
        // flags (4).
        let mut webp = animated_webp();
        webp[24..27].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
        webp[27..30].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
        assert_eq!(
            decode(&webp, THUMBNAIL_PIXELS).err().as_deref(),
            Some("too large to show")
        );
        assert!(gif.len() < 1000 && webp.len() < 1000);
    }

    /// The checksum PNG uses for its chunks.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (!(crc & 1)).wrapping_add(1));
            }
        }
        !crc
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1500), "1.5 kB");
        assert_eq!(human_size(34_000_000), "34 MB");
        assert_eq!(human_size(1_200_000), "1.2 MB");
    }

    /// In a refusal the size over a limit is rounded up and the limit down, so the two
    /// never read the same, nor the size less: the browser's 100 MiB, a file just over
    /// it and one of 105,000,000 bytes.
    #[test]
    fn a_size_over_a_limit_never_reads_as_the_limit() {
        let limit = crate::files::BROWSER_SEND_LIMIT;
        assert_eq!(limit, 104_857_600);
        assert_eq!(human_size(limit), "105 MB");
        assert_eq!(human_size_down(limit), "104 MB");
        assert_eq!(human_size_up(limit + 1), "105 MB");
        assert_eq!(human_size_up(105_000_000), "105 MB");
        assert_eq!(human_size_down(105_000_000), "105 MB");
        assert_eq!(human_size_up(105_000_001), "106 MB");
        // A tenth of the unit below ten of it; exact values stay as they are.
        assert_eq!(human_size_down(1999), "1.9 kB");
        assert_eq!(human_size_up(2000), "2.0 kB");
        assert_eq!(human_size_up(2001), "2.1 kB");
        assert_eq!(human_size_up(1100), "1.1 kB");
        assert_eq!(human_size_down(1100), "1.1 kB");
        assert_eq!(human_size_down(20 * 1024 * 1024), "20 MB");
        // Rounding up into the next digit or unit reads as it.
        assert_eq!(human_size_up(9_950_001), "10 MB");
        assert_eq!(human_size_up(999_500_001), "1.0 GB");
        assert_eq!(human_size_down(999_999_999), "999 MB");
        // Bytes are shown as they are; so are the largest sizes, without overflow.
        assert_eq!(human_size_up(999), "999 B");
        assert_eq!(human_size_down(999), "999 B");
        assert_eq!(human_size_up(0), "0 B");
        assert!(human_size_up(u64::MAX).ends_with(" GB"));
        assert!(human_size_down(u64::MAX).ends_with(" GB"));
        // Over the limit, at every size around the step: never the same, never less.
        for limit in [
            999,
            1000,
            1999,
            9_999,
            10_001,
            104_857_600,
            999_999_999,
            20_971_520,
        ] {
            for size in limit + 1..limit + 3000 {
                let (shown, most) = (round_shown(size, true), round_shown(limit, false));
                assert!(shown > most, "{size} over {limit}");
                assert_ne!(
                    human_size_up(size),
                    human_size_down(limit),
                    "{size} over {limit}"
                );
            }
        }
    }

    #[test]
    fn demo_picture_has_colour() {
        let picture = demo_picture(80, 40).into_rgba8();
        let left = picture.get_pixel(2, 2);
        let right = picture.get_pixel(77, 2);
        let bottom = picture.get_pixel(2, 38);
        assert_ne!(left, right);
        assert_ne!(left, bottom);
        // Warm on the left, cool on the right.
        assert!(left[0] > left[2]);
        assert!(right[2] > right[0]);
    }

    #[test]
    fn browser_decode_limits_allow_sender_thumbnails_and_refuse_large_photos() {
        // Native limits are unchanged.
        assert_eq!(DecodeLimits::NATIVE.max_side, 16_384);
        assert_eq!(DecodeLimits::NATIVE.max_alloc, 256 * 1024 * 1024);
        assert_eq!(DecodeLimits::NATIVE.too_large_reason, "too large to show");
        assert_eq!(
            DecodeLimits::BROWSER.too_large_reason,
            "too large to show here"
        );
        assert_eq!(DecodeLimits::BROWSER.max_alloc, 64 * 1024 * 1024);

        // An Element-size 800x600 JPEG sender thumbnail decodes cleanly under browser limits.
        let mut thumb = Vec::new();
        demo_picture(800, 600)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut thumb), image::ImageFormat::Jpeg)
            .unwrap();
        let decoded =
            decode_with_limits(&thumb, BROWSER_THUMBNAIL_PIXELS, DecodeLimits::BROWSER).unwrap();
        assert_eq!(decoded.original, (800, 600));
        assert!(decoded.pixels.width() <= BROWSER_THUMBNAIL_PIXELS.0);
        assert!(decoded.pixels.height() <= BROWSER_THUMBNAIL_PIXELS.1);

        // Helper: valid PNG header with custom width/height (rejected before pixel decode).
        let header_png = |w: u32, h: u32| {
            let mut png = Vec::new();
            DynamicImage::new_luma8(4, 4)
                .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            png[16..20].copy_from_slice(&w.to_be_bytes());
            png[20..24].copy_from_slice(&h.to_be_bytes());
            let crc = crc32(&png[12..29]);
            png[29..33].copy_from_slice(&crc.to_be_bytes());
            png
        };

        // 1600x1200 (1.92 MP > 1.2 MP), 4032x3024 (12 MP), and 2049x100 (side > 2048)
        // are all refused at the header under browser limits with "too large to show here".
        for (w, h) in [(1600, 1200), (4032, 3024), (2049, 100)] {
            let png = header_png(w, h);
            assert_eq!(
                decode_with_limits(&png, BROWSER_THUMBNAIL_PIXELS, DecodeLimits::BROWSER)
                    .err()
                    .as_deref(),
                Some("too large to show here"),
                "{w}x{h} should be refused by browser limits"
            );
            // The same header passes native limits (failing later only on missing pixel data).
            assert_eq!(
                decode_with_limits(&png, THUMBNAIL_PIXELS, DecodeLimits::NATIVE)
                    .err()
                    .as_deref(),
                Some("the file is damaged"),
                "{w}x{h} should pass native limits"
            );
        }

        // Exactly at the 1.2 MP ceiling (1200x1000) passes the browser header check.
        let at_cap = header_png(1200, 1000);
        assert_eq!(
            decode_with_limits(&at_cap, BROWSER_THUMBNAIL_PIXELS, DecodeLimits::BROWSER)
                .err()
                .as_deref(),
            Some("the file is damaged")
        );

        // A 12 MP (4032x3024) camera JPEG decodes cleanly under browser limits via 1/8
        // DCT scaling for both inline thumbnails (160x120) and the viewer (480x360),
        // keeping the true original dimensions.
        let mut cam_jpg = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(4032, 3024, image::Rgb([60, 140, 210])))
            .write_to(&mut Cursor::new(&mut cam_jpg), ImageFormat::Jpeg)
            .unwrap();
        for ceiling in [BROWSER_THUMBNAIL_PIXELS, BROWSER_FULL_PIXELS] {
            let decoded = decode_with_limits(&cam_jpg, ceiling, DecodeLimits::BROWSER).unwrap();
            assert_eq!(decoded.original, (4032, 3024));
            assert!(decoded.pixels.width() <= ceiling.0);
            assert!(decoded.pixels.height() <= ceiling.1);
            assert_eq!(decoded.pixels.width(), ceiling.0);
            assert_eq!(decoded.pixels.height(), ceiling.1);
        }

        // Wide panorama JPEG (6000x600) also DCT-scales cleanly inside browser limits.
        let mut pano_jpg = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(6000, 600, image::Rgb([180, 90, 40])))
            .write_to(&mut Cursor::new(&mut pano_jpg), ImageFormat::Jpeg)
            .unwrap();
        let pano =
            decode_with_limits(&pano_jpg, BROWSER_FULL_PIXELS, DecodeLimits::BROWSER).unwrap();
        assert_eq!(pano.original, (6000, 600));
        assert!(pano.pixels.width() <= BROWSER_FULL_PIXELS.0);
        assert!(pano.pixels.height() <= BROWSER_FULL_PIXELS.1);

        // Portrait phone camera JPEG (4032x3024 raw pixels + EXIF Orientation 6 = Rotate90):
        // left half red, right half blue -> after Rotate90, top half is red, bottom half blue,
        // and `original` swaps to (3024, 4032).
        let mut raw_portrait = RgbImage::new(4032, 3024);
        for (x, _, pixel) in raw_portrait.enumerate_pixels_mut() {
            *pixel = if x < 2016 {
                image::Rgb([220, 30, 30])
            } else {
                image::Rgb([30, 60, 220])
            };
        }
        let mut portrait_jpg = Vec::new();
        DynamicImage::ImageRgb8(raw_portrait)
            .write_to(&mut Cursor::new(&mut portrait_jpg), ImageFormat::Jpeg)
            .unwrap();
        // Inject minimal big-endian TIFF EXIF APP1 segment with Orientation = 6 (Rotate90)
        // right after SOI (FF D8).
        let exif_app1: &[u8] = &[
            0xFF, 0xE1, 0x00, 0x22, // APP1 marker + length (34)
            b'E', b'x', b'i', b'f', 0x00, 0x00, // Exif\0\0
            b'M', b'M', 0x00, 0x2A, // big-endian TIFF
            0x00, 0x00, 0x00, 0x08, // IFD0 offset = 8
            0x00, 0x01, // 1 IFD entry
            0x01, 0x12, // Tag 0x0112 (Orientation)
            0x00, 0x03, // Type SHORT
            0x00, 0x00, 0x00, 0x01, // Count 1
            0x00, 0x06, 0x00, 0x00, // Value 6 (Rotate90)
            0x00, 0x00, 0x00, 0x00, // Next IFD offset = 0
        ];
        let mut oriented_jpg = Vec::with_capacity(portrait_jpg.len() + exif_app1.len());
        oriented_jpg.extend_from_slice(&portrait_jpg[..2]);
        oriented_jpg.extend_from_slice(exif_app1);
        oriented_jpg.extend_from_slice(&portrait_jpg[2..]);

        let portrait =
            decode_with_limits(&oriented_jpg, BROWSER_FULL_PIXELS, DecodeLimits::BROWSER).unwrap();
        assert_eq!(portrait.original, (3024, 4032));
        assert_eq!(portrait.pixels.width(), 270);
        assert_eq!(portrait.pixels.height(), 360);
        let rgba = portrait.pixels.to_rgba8();
        let top = rgba.get_pixel(135, 60);
        let bottom = rgba.get_pixel(135, 300);
        assert!(top[0] > 180 && top[2] < 80, "top should be red: {top:?}");
        assert!(
            bottom[2] > 180 && bottom[0] < 80,
            "bottom should be blue: {bottom:?}"
        );
    }

    #[test]
    fn browser_skip_download_policy_checks_thumbnail_and_declared_dimensions() {
        use std::io::Read;

        use matrix_sdk::ruma::MxcUri;
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypted_source = |url: &str| {
            let mut input = Cursor::new(b"x");
            let mut enc = AttachmentEncryptor::new(&mut input);
            let mut cipher = Vec::new();
            enc.read_to_end(&mut cipher).unwrap();
            let keys = enc.finish();
            MediaSource::Encrypted(Box::new(EncryptedFile::new(
                <&MxcUri>::from(url).to_owned(),
                keys.encryption_info,
                keys.hashes,
            )))
        };
        let plain_source = |url: &str| MediaSource::Plain(<&MxcUri>::from(url).to_owned());

        let make_info = |full: MediaSource,
                         thumbnail: Option<MediaSource>,
                         name: &str,
                         mime: Option<&str>,
                         dimensions: Option<(u32, u32)>| {
            ImageInfo {
                key: "mxc://example.org/photo".into(),
                source: ImageSource::Matrix(Box::new(MediaRef {
                    full,
                    thumbnail: thumbnail.map(|src| (src, Some(90_000))),
                })),
                name: name.into(),
                caption: None,
                dimensions,
                size: Some(2_200_000),
                mime: mime.map(str::to_owned),
                sticker: false,
                blurhash: None,
                animated: None,
            }
        };

        // 1. Plain source with huge declared dimensions -> server thumbnail works: never skip.
        let plain_huge = make_info(
            plain_source("mxc://example.org/plain"),
            None,
            "photo.png",
            Some("image/png"),
            Some((4032, 3024)),
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &plain_huge),
            None
        );

        // 2. Encrypted source WITH sender thumbnail and huge dimensions -> sender thumbnail
        //    is used for both inline and browser viewer: never skip.
        let enc_with_thumb = make_info(
            encrypted_source("mxc://example.org/enc-full"),
            Some(encrypted_source("mxc://example.org/enc-thumb")),
            "photo.png",
            Some("image/png"),
            Some((4032, 3024)),
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &enc_with_thumb),
            None
        );

        // 3. Encrypted non-JPEG WITHOUT sender thumbnail: under `BROWSER_BITMAP` (50 MP /
        //    16 384 px), 12 MP PNGs are allowed for `createImageBitmap`, while >50 MP or
        //    >16 384 px skips download immediately; `browser_wasm_skip_download_reason` still
        //    enforces the 1.2 MP / 2048 px wasm half-block ceiling.
        for dims in [(800, 600), (1200, 1000), (4032, 3024), (8064, 6048)] {
            let ok = make_info(
                encrypted_source("mxc://example.org/enc-ok"),
                None,
                "shot.png",
                Some("image/png"),
                Some(dims),
            );
            assert_eq!(
                browser_skip_download_reason(Platform::Browser, &ok),
                None,
                "{dims:?} PNG should be allowed by BROWSER_BITMAP (50 MP / 16384)"
            );
        }
        for dims in [(8000, 8000), (16_385, 100), (100, 16_385), (30_000, 30_000)] {
            let huge = make_info(
                encrypted_source("mxc://example.org/enc-huge"),
                None,
                "shot.png",
                Some("image/png"),
                Some(dims),
            );
            assert_eq!(
                browser_skip_download_reason(Platform::Browser, &huge),
                Some("too large to show here"),
                "{dims:?} PNG should skip download under BROWSER_BITMAP"
            );
            assert_eq!(
                browser_skip_download_reason(Platform::Terminal, &huge),
                None,
                "{dims:?} must never skip on Terminal"
            );
        }
        // Wasm pixel-buffer limits (1.2 MP / 2048 px) remain separately verifiable.
        let medium_png = make_info(
            encrypted_source("mxc://example.org/enc-med"),
            None,
            "shot.png",
            Some("image/png"),
            Some((1600, 1200)),
        );
        assert_eq!(
            browser_wasm_skip_download_reason(Platform::Browser, &medium_png),
            Some("too large to show here")
        );

        // 4. Encrypted camera JPEG WITHOUT sender thumbnail: under `BROWSER_BITMAP`
        //    (50 MP / 16 384 px), <= 50 MP is allowed while > 50 MP or > 16 384 px skips.
        for dims in [(4032, 3024), (6000, 4000), (8064, 6048), (6000, 600)] {
            let cam = make_info(
                encrypted_source("mxc://example.org/enc-cam"),
                None,
                "IMG_1234.JPG",
                Some("image/jpeg"),
                Some(dims),
            );
            assert_eq!(
                browser_skip_download_reason(Platform::Browser, &cam),
                None,
                "{dims:?} JPEG should be allowed under BROWSER_BITMAP"
            );
        }
        for dims in [(8000, 8000), (12000, 9000), (20000, 1000)] {
            let mega = make_info(
                encrypted_source("mxc://example.org/enc-mega"),
                None,
                "mega.jpg",
                Some("image/jpeg"),
                Some(dims),
            );
            assert_eq!(
                browser_skip_download_reason(Platform::Browser, &mega),
                Some("too large to show here"),
                "{dims:?} JPEG exceeds BROWSER_BITMAP limits"
            );
        }

        // 5. Encrypted source WITHOUT sender thumbnail and missing dimensions (`None`) ->
        //    does not skip (falls through to download + header check).
        let enc_unknown = make_info(
            encrypted_source("mxc://example.org/enc-none"),
            None,
            "unknown.png",
            Some("image/png"),
            None,
        );
        assert_eq!(
            browser_skip_download_reason(Platform::Browser, &enc_unknown),
            None
        );

        // 6. Demo image with large dimensions -> never skips.
        let demo = ImageInfo {
            key: crate::model::DEMO_IMAGE.into(),
            source: ImageSource::Demo,
            name: "palette.png".into(),
            caption: None,
            dimensions: Some((4032, 3024)),
            size: None,
            mime: Some("image/png".into()),
            sticker: false,
            blurhash: None,
            animated: None,
        };
        assert_eq!(browser_skip_download_reason(Platform::Browser, &demo), None);
    }

    fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = len.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn minimal_heif(brand: &[u8; 4], width: u32, height: u32) -> Vec<u8> {
        let mut ftyp_payload = Vec::new();
        ftyp_payload.extend_from_slice(brand);
        ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
        ftyp_payload.extend_from_slice(brand);
        let ftyp = iso_box(b"ftyp", &ftyp_payload);

        let mut ispe_payload = vec![0u8; 4];
        ispe_payload.extend_from_slice(&width.to_be_bytes());
        ispe_payload.extend_from_slice(&height.to_be_bytes());
        let ispe = iso_box(b"ispe", &ispe_payload);
        let ipco = iso_box(b"ipco", &ispe);
        let iprp = iso_box(b"iprp", &ipco);
        let mut meta_payload = vec![0u8; 4]; // version + flags
        meta_payload.extend_from_slice(&iprp);
        let meta = iso_box(b"meta", &meta_payload);

        [ftyp, meta].concat()
    }

    #[test]
    fn a_gif_whose_first_frame_outgrows_its_screen_is_measured_by_the_frame() {
        let too_large = DecodeLimits::BROWSER_BITMAP.too_large_reason.to_owned();
        // The review's case: a 1x1 screen carrying a 16000x16000 frame (1 GB once decoded).
        assert_eq!(
            check_browser_bitmap_header(&gif_with_frame((1, 1), (0, 0), (16_000, 16_000))),
            Err(too_large.clone())
        );
        // A frame pushed past the side limit by its offset.
        assert_eq!(
            check_browser_bitmap_header(&gif_with_frame((100, 100), (16_300, 0), (100, 100))),
            Err(too_large)
        );
        // A small frame larger than its screen: allowed, at the size the browser draws.
        assert_eq!(
            check_browser_bitmap_header(&gif_with_frame((1, 1), (0, 0), (64, 48))),
            Ok(BrowserImageHeader {
                dimensions: (64, 48),
                mime: "image/gif",
                oriented_dimensions: (64, 48),
            })
        );
        // A frame inside its screen changes nothing.
        assert_eq!(
            check_browser_bitmap_header(&gif_with_frame((320, 200), (10, 10), (64, 48)))
                .map(|header| header.dimensions),
            Ok((320, 200))
        );
        // A GIF without any frame is damaged.
        let mut no_frame = gif_with_frame((8, 8), (0, 0), (8, 8));
        no_frame.truncate(19);
        no_frame.push(0x3b);
        assert!(check_browser_bitmap_header(&no_frame).is_err());
    }

    #[test]
    fn an_icon_file_is_not_handed_to_the_browser() {
        // One 16x16 entry of 32 bits, its data at byte 22 (never read).
        let mut ico = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
        ico.extend_from_slice(&68u32.to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.resize(22 + 68, 0);
        assert_eq!(
            check_browser_bitmap_header(&ico),
            Err("not a picture this app can read".to_owned())
        );
    }

    #[test]
    fn browser_bitmap_header_validates_formats_exif_and_bombs_without_pixel_decode() {
        // 1. Valid PNG, WebP, GIF, BMP, JPEG.
        let mut png = Vec::new();
        demo_picture(32, 20)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        assert_eq!(
            check_browser_bitmap_header(&png).unwrap(),
            BrowserImageHeader {
                dimensions: (32, 20),
                mime: "image/png",
                oriented_dimensions: (32, 20),
            }
        );

        let mut webp = Vec::new();
        demo_picture(24, 18)
            .to_rgba8()
            .write_to(&mut Cursor::new(&mut webp), ImageFormat::WebP)
            .unwrap();
        assert_eq!(
            check_browser_bitmap_header(&webp).unwrap(),
            BrowserImageHeader {
                dimensions: (24, 18),
                mime: "image/webp",
                oriented_dimensions: (24, 18),
            }
        );

        let gif = animated_gif();
        assert_eq!(
            check_browser_bitmap_header(&gif).unwrap(),
            BrowserImageHeader {
                dimensions: ANIMATED,
                mime: "image/gif",
                oriented_dimensions: ANIMATED,
            }
        );

        let mut bmp = Vec::new();
        demo_picture(16, 12)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut bmp), ImageFormat::Bmp)
            .unwrap();
        assert_eq!(
            check_browser_bitmap_header(&bmp).unwrap(),
            BrowserImageHeader {
                dimensions: (16, 12),
                mime: "image/bmp",
                oriented_dimensions: (16, 12),
            }
        );

        let mut jpg = Vec::new();
        demo_picture(40, 20)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
            .unwrap();
        assert_eq!(
            check_browser_bitmap_header(&jpg).unwrap(),
            BrowserImageHeader {
                dimensions: (40, 20),
                mime: "image/jpeg",
                oriented_dimensions: (40, 20),
            }
        );

        // 2. JPEG with EXIF Rotate90 (little-endian II* and big-endian MM*) swaps oriented_dimensions.
        let mut exif_le = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
        exif_le.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
        let mut jpg_le = jpg[..2].to_vec();
        jpg_le.extend(&exif_le);
        jpg_le.extend(&jpg[2..]);
        assert_eq!(
            check_browser_bitmap_header(&jpg_le).unwrap(),
            BrowserImageHeader {
                dimensions: (40, 20),
                mime: "image/jpeg",
                oriented_dimensions: (20, 40),
            }
        );

        let exif_be: &[u8] = &[
            0xFF, 0xE1, 0x00, 0x22, b'E', b'x', b'i', b'f', 0x00, 0x00, b'M', b'M', 0x00, 0x2A,
            0x00, 0x00, 0x00, 0x08, 0x00, 0x01, 0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let mut jpg_be = jpg[..2].to_vec();
        jpg_be.extend_from_slice(exif_be);
        jpg_be.extend_from_slice(&jpg[2..]);
        assert_eq!(
            check_browser_bitmap_header(&jpg_be).unwrap(),
            BrowserImageHeader {
                dimensions: (40, 20),
                mime: "image/jpeg",
                oriented_dimensions: (20, 40),
            }
        );

        // 3. Valid minimal HEIC and AVIF (`ftyp` + `meta/iprp/ipco/ispe`).
        let heic = minimal_heif(b"heic", 4032, 3024);
        assert_eq!(
            check_browser_bitmap_header(&heic).unwrap(),
            BrowserImageHeader {
                dimensions: (4032, 3024),
                mime: "image/heif",
                oriented_dimensions: (4032, 3024),
            }
        );
        let avif = minimal_heif(b"avif", 1920, 1080);
        assert_eq!(
            check_browser_bitmap_header(&avif).unwrap(),
            BrowserImageHeader {
                dimensions: (1920, 1080),
                mime: "image/avif",
                oriented_dimensions: (1920, 1080),
            }
        );

        // Truncated HEIC whose `ispe` box is cut short fails cleanly.
        let cut_heic = &heic[..heic.len() - 6];
        assert!(check_browser_bitmap_header(cut_heic).is_err());

        // Non-image MP4 `ftypmp42` is refused.
        let mp4 = minimal_heif(b"mp42", 1920, 1080);
        assert_eq!(
            check_browser_bitmap_header(&mp4).err().as_deref(),
            Some("not a picture this app can read")
        );

        // 4. 30000x30000 PNG refused with "too large to show here" (header only).
        let mut bomb_png = png.clone();
        bomb_png[16..20].copy_from_slice(&30_000u32.to_be_bytes());
        bomb_png[20..24].copy_from_slice(&30_000u32.to_be_bytes());
        let crc = crc32(&bomb_png[12..29]);
        bomb_png[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            check_browser_bitmap_header(&bomb_png).err().as_deref(),
            Some("too large to show here")
        );

        // 5. 30000x30000 JPEG refused with "too large to show here" (header only: minimal SOF0).
        let bomb_jpg: Vec<u8> = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, // SOF0
            0x00, 0x0B, // length 11
            0x08, // 8-bit precision
            0x75, 0x30, // height = 30000
            0x75, 0x30, // width = 30000
            0x01, 0x01, 0x11, 0x00, // 1 component
            0xFF, 0xD9, // EOI
        ];
        assert_eq!(
            check_browser_bitmap_header(&bomb_jpg).err().as_deref(),
            Some("too large to show here")
        );

        // 6. >50 MP (8000x8000 = 64 MP) refused even though each side <= 16384.
        let mut mp64_png = png.clone();
        mp64_png[16..20].copy_from_slice(&8_000u32.to_be_bytes());
        mp64_png[20..24].copy_from_slice(&8_000u32.to_be_bytes());
        let crc = crc32(&mp64_png[12..29]);
        mp64_png[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            check_browser_bitmap_header(&mp64_png).err().as_deref(),
            Some("too large to show here")
        );

        // 7. Zero dimensions, malformed zero-length JPEG marker, and corrupt/random bytes.
        let mut zero_png = png;
        zero_png[16..20].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            check_browser_bitmap_header(&zero_png).err().as_deref(),
            Some("the file is damaged")
        );
        let bad_jpg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00, 0xFF, 0xD9];
        assert_eq!(
            check_browser_bitmap_header(&bad_jpg).err().as_deref(),
            Some("the file is damaged")
        );
        assert!(check_browser_bitmap_header(b"not a picture at all").is_err());
        assert!(check_browser_bitmap_header(&[]).is_err());
    }

    #[test]
    fn fit_within_preserves_aspect_ratio_without_upscaling() {
        assert_eq!(fit_within((80, 60), (160, 120)), (80, 60));
        assert_eq!(fit_within((400, 200), (160, 120)), (160, 80));
        assert_eq!(fit_within((200, 400), (160, 120)), (60, 120));
        assert_eq!(fit_within((3024, 4032), (160, 120)), (90, 120));
        assert_eq!(fit_within((10_000, 1), (160, 120)), (160, 1));
        assert_eq!(fit_within((1, 10_000), (160, 120)), (1, 120));
    }

    #[test]
    fn browser_avatar_header_rejects_decompression_bombs_and_heif_and_detects_apng() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.extend_from_slice(&[0; 4]);
        let ok = check_browser_avatar_header(&png).expect("1080p un-thumbnailed avatar accepted");
        assert_eq!(ok.dimensions, (1920, 1080));
        assert!(!is_animated_png(&png));

        // 7000×7000 PNG decompression bomb (49 MP -> ~200 MB RGBA) is refused at header.
        let mut bomb = png.clone();
        bomb[16..20].copy_from_slice(&7_000u32.to_be_bytes());
        bomb[20..24].copy_from_slice(&7_000u32.to_be_bytes());
        assert_eq!(
            check_browser_avatar_header(&bomb).err().as_deref(),
            Some("too large to show here")
        );

        // APNG (`acTL` chunk before `IDAT`) is detected so it can be frozen to frame 0.
        let mut apng = png.clone();
        apng.extend_from_slice(&8u32.to_be_bytes());
        apng.extend_from_slice(b"acTL");
        apng.extend_from_slice(&[0; 8]);
        apng.extend_from_slice(&[0; 4]);
        assert!(is_animated_png(&apng));

        // `acTL` after `IDAT` is ignored (invalid APNG); static PNG stays false.
        let mut static_png = png;
        static_png.extend_from_slice(&0u32.to_be_bytes());
        static_png.extend_from_slice(b"IDAT");
        static_png.extend_from_slice(&[0; 4]);
        assert!(!is_animated_png(&static_png));

        // Real HEIF (`ftyp heic` + `meta/iprp/ipco/ispe` 96×96): accepted as a message
        // picture (`check_browser_bitmap_header`) but REFUSED as an avatar (`images N5`).
        let heic = isobmff_image(b"heic", &[b"mif1", b"heic"], 96, 96, false);
        let heic_pic = check_browser_bitmap_header(&heic).expect("static HEIC message picture");
        assert_eq!(heic_pic.mime, "image/heif");
        assert_eq!(heic_pic.dimensions, (96, 96));
        assert_eq!(
            check_browser_avatar_header(&heic).err().as_deref(),
            Some("not a picture this app can read")
        );

        // Static AVIF (`ftyp avif`) passes both bitmap and avatar header checks, while
        // AVIF/HEIF sequences (`avis`, `msf1`, or a top-level `moov` box) are refused by
        // BOTH (`images N3`: prevents animated AVIF avatars and unchecked `moov` tracks).
        let static_avif = isobmff_image(b"avif", &[b"mif1", b"miaf"], 96, 96, false);
        let avif_avatar = check_browser_avatar_header(&static_avif).expect("static AVIF avatar");
        assert_eq!(avif_avatar.mime, "image/avif");
        assert_eq!(avif_avatar.dimensions, (96, 96));
        assert!(check_browser_bitmap_header(&static_avif).is_ok());

        // Crafted R3-6 bypass: `ftyp mif1` (compatible `avif`, `mif1`) + `meta` (64×64) +
        // 62 `free` padding boxes + trailing `moov` must STILL be refused.
        let mut padded_moov = isobmff_image(b"mif1", &[b"avif", b"mif1"], 64, 64, false);
        for _ in 0..62 {
            padded_moov.extend_from_slice(&isobmff_box(b"free", &[]));
        }
        padded_moov.extend_from_slice(&isobmff_box(b"moov", &[0; 4]));

        for bad_seq in [
            isobmff_image(b"avis", &[b"avif", b"msf1"], 64, 64, false),
            isobmff_image(b"avif", &[b"mif1", b"avis"], 64, 64, false),
            isobmff_image(b"avif", &[b"mif1", b"msf1"], 64, 64, false),
            isobmff_image(b"avif", &[b"mif1"], 64, 64, true),
            padded_moov,
        ] {
            assert_eq!(
                check_browser_avatar_header(&bad_seq).err().as_deref(),
                Some("not a picture this app can read")
            );
            assert_eq!(
                check_browser_bitmap_header(&bad_seq).err().as_deref(),
                Some("not a picture this app can read")
            );
        }
    }

    fn isobmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn isobmff_image(
        major: &[u8; 4],
        compat: &[&[u8; 4]],
        width: u32,
        height: u32,
        with_moov: bool,
    ) -> Vec<u8> {
        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(major);
        ftyp_body.extend_from_slice(&0u32.to_be_bytes());
        for brand in compat {
            ftyp_body.extend_from_slice(*brand);
        }
        let mut ispe_body = Vec::new();
        ispe_body.extend_from_slice(&[0u8; 4]); // version + flags
        ispe_body.extend_from_slice(&width.to_be_bytes());
        ispe_body.extend_from_slice(&height.to_be_bytes());
        let ispe = isobmff_box(b"ispe", &ispe_body);
        let ipco = isobmff_box(b"ipco", &ispe);
        let iprp = isobmff_box(b"iprp", &ipco);
        let mut meta_body = vec![0u8; 4]; // fullbox version + flags
        meta_body.extend_from_slice(&iprp);
        let meta = isobmff_box(b"meta", &meta_body);

        let mut file = isobmff_box(b"ftyp", &ftyp_body);
        file.extend_from_slice(&meta);
        if with_moov {
            file.extend_from_slice(&isobmff_box(b"moov", &[]));
        }
        file
    }

    /// Counted in the picture as it is sent: the rows without a transparent rest below it.
    #[test]
    fn the_rows_a_picture_covers_completely_are_those_it_fills() {
        let limit = (40, 12);
        for font in [(8, 16), (10, 20), (10, 22), (10, 24), (17, 34)] {
            for pixels in [
                (240, 160),
                (320, 240),
                (480, 270),
                (90, 400),
                (33, 21),
                (5, 3),
            ] {
                let size = fit_cells(pixels, font, limit);
                let picture = RgbaImage::from_pixel(pixels.0, pixels.1, Rgba([9, 9, 9, 255]));
                let cells = store::pixels_of_cells(size, font);
                let sent = store::fit_to_pixels(&picture.into(), cells).into_rgba8();
                let filled = (0..size.1).take_while(|row| {
                    let last = u32::from(row + 1) * u32::from(font.1) - 1;
                    sent.get_pixel(0, last).0[3] == 255
                });
                let filled = u16::try_from(filled.count()).unwrap();
                let case = format!("{pixels:?} in cells of {font:?}");
                assert_eq!(rows_covered(pixels, font, size), filled, "{case}");
            }
        }
        // As it was seen: 240 by 160 pixels end a quarter into their eighth row.
        assert_eq!(rows_covered((240, 160), (10, 22), (24, 8)), 7);
        assert_eq!(rows_covered((0, 0), (0, 0), (0, 0)), 0);
    }

    fn synthetic_progressive_gray_jpeg(width: u16, height: u16, total_scans: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[0xFF, 0xD8]); // SOI
        // DQT: table 0, 8-bit precision, all 1s.
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        out.extend(std::iter::repeat_n(1u8, 64));
        // SOF2 (progressive DCT): 1 component (grayscale).
        out.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x0B, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        // DHT DC table 0: symbol 0 -> single 0-bit code.
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01]);
        out.extend(std::iter::repeat_n(0u8, 16));
        // DHT AC table 0: symbol 0x00 (EOB) -> single 0-bit code.
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01]);
        out.extend(std::iter::repeat_n(0u8, 16));
        let blocks = usize::from(width.div_ceil(8)) * usize::from(height.div_ceil(8));
        let entropy_len = blocks.div_ceil(8).max(1);
        if total_scans > 0 {
            // Scan 0: DC full scan (Ss=0, Se=0, Ah=0, Al=0).
            out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]);
            out.extend(std::iter::repeat_n(0x00u8, entropy_len));
        }
        // Remaining scans: AC full scans (Ss=1, Se=63, Ah=0, Al=0) filled with EOB symbols.
        for _ in 1..total_scans {
            out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00]);
            out.extend(std::iter::repeat_n(0x00u8, entropy_len));
        }
        out.extend_from_slice(&[0xFF, 0xD9]); // EOI
        out
    }

    const FLAT: &[u8] = &[0x11; 3];
    const ONE_EACH: &[&[u8]] = &[&[1], &[2], &[3]];

    /// Why a picture is refused, at the size of the full viewer and at that of a small one.
    fn refused(bytes: &[u8]) -> String {
        let reason = |max| match decode_with_limits(bytes, max, DecodeLimits::NATIVE) {
            Ok(decoded) => format!("shown: {:?}", decoded.original),
            Err(reason) => reason,
        };
        let (full, small) = (reason(FULL_PIXELS), reason(EMOTE_PIXELS));
        assert_eq!(full, small);
        full
    }

    #[test]
    fn a_small_jpeg_that_would_take_a_gigabyte_to_decode_is_refused() {
        const LARGE: (u16, u16) = (8192, 8192);
        // The components one after the other: 768 and 1,024 MiB, with a few bytes of data.
        let three = made_up_jpeg(0xC0, LARGE, FLAT, ONE_EACH, 8);
        assert_eq!(refused(&three), "too large to show");
        let four = made_up_jpeg(0xC0, LARGE, &[0x11; 4], &[&[1], &[2], &[3], &[4]], 8);
        assert_eq!(refused(&four), "too large to show");
        // So does one with a single scan that does not have all of them.
        let first = made_up_jpeg(0xC0, LARGE, &[0x11; 4], &[&[1]], 8);
        assert_eq!(refused(&first), "too large to show");
        // Progressive ones keep half of that and a little.
        let progressive = made_up_jpeg(0xC2, LARGE, FLAT, &[&[1, 2, 3]], 8);
        assert_eq!(refused(&progressive), "too large to show");
        // One with all components in its scan keeps nothing.
        let one_scan = made_up_jpeg(0xC0, LARGE, FLAT, &[&[1, 2, 3]], 8);
        assert_eq!(jpeg_kept_bytes(&one_scan, 8192, 8192), 0);
    }

    #[test]
    fn the_memory_a_jpeg_takes_is_checked_whatever_comes_after_its_header() {
        // A last segment that is cut off: the count of the scans gives up there.
        let mut cut = made_up_jpeg(0xC0, (8192, 8192), FLAT, ONE_EACH, 8);
        cut.truncate(cut.len() - 2);
        cut.extend([0xFF, 0xE1, 0xFF, 0xFF, 0]);
        assert_eq!(jpeg_scan_bytes(&cut, MAX_JPEG_SCANS), Err(()));
        assert_eq!(refused(&cut), "too large to show");
    }

    #[test]
    fn the_height_of_a_jpeg_that_comes_in_a_segment_of_its_own_counts() {
        // No height in the frame header, and one of 8,192 (`DNL`) right before the scan.
        let mut late = made_up_jpeg(0xC2, (8192, 0), FLAT, &[&[1, 2, 3]], 8);
        let scan = late.len() - 2 - 8 - 14;
        assert_eq!(late[scan..scan + 2], [0xFF, 0xDA]);
        late.splice(scan..scan, [0xFF, 0xDC, 0, 4, 0x20, 0x00]);
        assert_eq!(refused(&late), "too large to show");
        // And no height before the scan at all.
        let none = made_up_jpeg(0xC2, (8192, 0), &[0x22, 0x11, 0x11], &[&[1, 2, 3]], 8);
        assert_eq!(refused(&none), "the file is damaged");
    }

    #[test]
    fn a_jpeg_that_takes_just_the_memory_it_may_is_decoded() {
        let max_alloc = 32 * 32 * 3 * 256;
        let limits = |max_alloc| DecodeLimits {
            max_alloc,
            ..DecodeLimits::NATIVE
        };
        let jpeg = made_up_jpeg(0xC0, (256, 256), FLAT, ONE_EACH, 8);
        assert_eq!(jpeg_kept_bytes(&jpeg, 256, 256), max_alloc);
        let decoded = decode_with_limits(&jpeg, FULL_PIXELS, limits(max_alloc)).unwrap();
        assert_eq!(decoded.original, (256, 256));
        let refused = decode_with_limits(&jpeg, FULL_PIXELS, limits(max_alloc - 1));
        assert_eq!(refused.err().as_deref(), Some("too large to show"));
        // With all its data it is a picture somebody has: `jpeg-decoder`, which keeps the
        // finished values only, shows it.
        let whole = made_up_jpeg(0xC0, (256, 256), FLAT, ONE_EACH, 32 * 32 * 2 / 8);
        let decoded = decode_with_limits(&whole, FULL_PIXELS, limits(max_alloc - 1)).unwrap();
        assert_eq!(decoded.original, (256, 256));
        assert_eq!(
            (decoded.pixels.width(), decoded.pixels.height()),
            (256, 256)
        );
        let four: &[&[u8]] = &[&[1], &[2], &[3], &[4]];
        let four = made_up_jpeg(0xC0, (256, 256), &[0x11; 4], four, 32 * 32 * 2 / 8);
        assert!(jpeg_kept_bytes(&four, 256, 256) > max_alloc);
        assert!(decode_with_limits(&four, FULL_PIXELS, limits(max_alloc)).is_ok());
    }

    /// A CMYK JPEG of one colour, 272 by 272, whose components are 200, 64, 58 and 220 all
    /// over, with or without Adobe's segment that says how they are stored.
    fn cmyk_jpeg(transform: Option<u8>) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        if let Some(transform) = transform {
            out.extend(b"\xFF\xEE\0\x0EAdobe\0\x64\0\0\0\0");
            out.extend([transform]);
        }
        out.extend([0xFF, 0xDB, 0, 67, 0]);
        out.extend([8; 64]);
        // For the first value of a block: `0` is the one before again, `10` and seven bits
        // a difference. For the others: `0` is the end of the block.
        out.extend([0xFF, 0xC4, 0, 21, 0x00, 1, 1]);
        out.extend([0; 14]);
        out.extend([0, 7]);
        out.extend([0xFF, 0xC4, 0, 20, 0x10, 1]);
        out.extend([0; 16]);
        out.extend([0xFF, 0xC0, 0, 20, 8, 1, 16, 1, 16, 4]);
        out.extend([1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0]);
        out.extend([0xFF, 0xDA, 0, 14, 4, 1, 0, 2, 0, 3, 0, 4, 0, 0, 63, 0]);
        // The differences from 128: 72, -64, -70 and 92, then the same in all other blocks.
        out.extend([0xA4, 0x27, 0xE9, 0xCA, 0xB8]);
        out.extend([0; 34 * 34 - 1]);
        out.extend([0xFF, 0xD9]);
        out
    }

    #[test]
    fn a_reduced_cmyk_photo_has_the_colours_of_the_whole_one() {
        // As libjpeg-turbo has them: each ink times the black, for `YCCK` after its own
        // conversion.
        for (transform, colour) in [
            (None, [173, 55, 50]),
            (Some(0), [173, 55, 50]),
            (Some(2), [132, 0, 145]),
        ] {
            let jpeg = cmyk_jpeg(transform);
            for max in [FULL_PIXELS, EMOTE_PIXELS] {
                let decoded = decode(&jpeg, max).unwrap();
                assert_eq!(decoded.original, (272, 272));
                for pixel in decoded.pixels.to_rgb8().pixels() {
                    let near = |(is, wanted): (&u8, &u8)| is.abs_diff(*wanted) <= 1;
                    let close = pixel.0.iter().zip(&colour).all(near);
                    assert!(close, "{transform:?} at {max:?}: {pixel:?}");
                }
            }
        }
    }

    #[test]
    fn what_a_jpeg_takes_is_worked_out_from_its_blocks() {
        const PHOTO: (u16, u16) = (4032, 3024);
        let kept = |process, size: (u16, u16), factors: &[u8], scans: &[&[u8]]| {
            let jpeg = made_up_jpeg(process, size, factors, scans, 1);
            jpeg_kept_bytes(&jpeg, size.0.into(), size.1.into())
        };
        let blocks = 504 * 378;
        let halved = &[0x22, 0x11, 0x11];
        let all: &[&[u8]] = &[&[1, 2, 3]];
        // Baseline: nothing with all components in the first scan, also a grey one's only.
        assert_eq!(kept(0xC0, PHOTO, halved, all), 0);
        assert_eq!(kept(0xC1, PHOTO, FLAT, all), 0);
        assert_eq!(kept(0xC0, PHOTO, &[0x22], &[&[1]]), 0);
        assert_eq!(kept(0xC0, PHOTO, FLAT, ONE_EACH), blocks * 3 * 256);
        assert_eq!(kept(0xC1, PHOTO, FLAT, &[&[1, 2]]), blocks * 3 * 256);
        assert_eq!(kept(0xC0, PHOTO, halved, ONE_EACH), blocks * 3 / 2 * 256);
        // Progressive always, a grey one as if it had no factors; lossless never.
        assert_eq!(kept(0xC2, PHOTO, halved, all), blocks * 3 / 2 * 136);
        assert_eq!(kept(0xC2, PHOTO, &[0x22], &[&[1]]), blocks * 136);
        assert_eq!(kept(0xC3, PHOTO, FLAT, ONE_EACH), 0);
        // Whole MCUs: 17 by 9 pixels are 2 by 1 of them at 16 by 16.
        assert_eq!(kept(0xC2, (17, 9), halved, all), 2 * 6 * 136);
        assert_eq!(kept(0xC2, (17, 9), &[0x41, 0x14, 0x11], all), 9 * 136);
        // The largest there is does not overflow.
        let most = kept(0xC0, (u16::MAX, u16::MAX), &[0x44; 4], ONE_EACH);
        assert_eq!(most, 2048 * 2048 * 64 * 256);

        // What is not an ordinary header is taken for the most there can be.
        let most = 126 * 95 * 64 * 256;
        for factor in [0x00, 0x01, 0x10, 0x51, 0x15] {
            assert_eq!(kept(0xC0, PHOTO, &[0x11, factor, 0x11], all), most);
        }
        assert_eq!(kept(0xC0, PHOTO, &[0x11; 5], all), most);
        let jpeg = made_up_jpeg(0xC0, PHOTO, halved, all, 1);
        assert_eq!(jpeg_kept_bytes(&jpeg, 4032, 3024), 0);
        assert_eq!(jpeg_kept_bytes(&jpeg, 4031, 3024), most);
        let frame = jpeg.windows(2).position(|at| at == [0xFF, 0xC0]).unwrap();
        // Another frame, a byte of nothing, a marker without a length.
        let second = jpeg[frame..frame + 19].to_vec();
        for between in [second, vec![0], vec![0xFF, 0xD0], vec![0xFF, 0x01]] {
            let mut odd = jpeg.clone();
            odd.splice(frame..frame, between);
            assert_eq!(jpeg_kept_bytes(&odd, 4032, 3024), most);
        }
        // Fill bytes before a marker are ordinary.
        let mut filled = jpeg.clone();
        filled.splice(frame..frame, [0xFF; 3]);
        assert_eq!(jpeg_kept_bytes(&filled, 4032, 3024), 0);
        // Cut off anywhere before the first scan's data, too.
        let scan = jpeg.windows(2).position(|at| at == [0xFF, 0xDA]).unwrap();
        for end in 0..scan + 14 {
            assert_eq!(jpeg_kept_bytes(&jpeg[..end], 4032, 3024), most);
        }
    }

    #[test]
    fn a_jpeg_whose_scans_repeat_is_not_decoded_scan_by_scan() {
        // Baseline: the first component again and again before the others come.
        let again: Vec<&[u8]> = [&[1][..]; 97].into_iter().chain([&[2][..], &[3]]).collect();
        for size in [(8192, 8192), (64, 64)] {
            let jpeg = made_up_jpeg(0xC0, size, FLAT, &again, 8);
            assert_eq!(refused(&jpeg), "the file is damaged");
        }
        let once = made_up_jpeg(0xC0, (64, 64), FLAT, &[&[1], &[1], &[2], &[3]], 16);
        assert_eq!(refused(&once), "the file is damaged");
        // Scans after all components had theirs are passed over, as before.
        for scans in [
            &[&[1, 2, 3][..], &[1], &[1], &[1]],
            &[&[1][..], &[2], &[3], &[1]],
        ] {
            let jpeg = made_up_jpeg(0xC0, (64, 64), FLAT, scans, 48);
            assert_eq!(refused(&jpeg), "shown: (64, 64)");
        }
    }

    #[test]
    fn a_progressive_jpeg_may_have_many_scans_or_be_large_but_not_both() {
        let halved = &[0x22, 0x11, 0x11];
        let hundred = [&[1, 2, 3][..]; MAX_JPEG_SCANS];
        let jpeg = made_up_jpeg(0xC2, (8192, 8192), halved, &hundred, 1);
        assert_eq!(refused(&jpeg), "too large to show");
        assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_err());
        // 12 megapixels with as many are decoded, and the largest photo with the scans that
        // encoders make.
        let jpeg = made_up_jpeg(0xC2, (4032, 3024), halved, &hundred, 1);
        assert!(check_jpeg_scans(&jpeg, 4032, 3024).is_ok());
        let usual: &[&[u8]] = &[
            &[1, 2, 3],
            &[1],
            &[3],
            &[2],
            &[1],
            &[1],
            &[1, 2, 3],
            &[3],
            &[2],
            &[1],
        ];
        let jpeg = made_up_jpeg(0xC2, (8192, 8192), halved, usual, 1);
        assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_ok());
        assert!(jpeg_kept_bytes(&jpeg, 8192, 8192) < MAX_DECODE_ALLOC);
        // Also in a baseline one that has all components in its first scan: `jpeg-decoder`
        // goes on with those after it.
        let after = [&[1, 2, 3][..]; 11];
        let jpeg = made_up_jpeg(0xC0, (8192, 8192), FLAT, &after, 8192 * 8192 / 64 * 6 / 8);
        assert_eq!(refused(&jpeg), "too large to show");
        assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_err());
        let jpeg = made_up_jpeg(0xC0, (8192, 8192), FLAT, &after[..10], 8);
        assert!(check_jpeg_scans(&jpeg, 8192, 8192).is_ok());
        // A second start marker, which the decoders pass over by a length that follows it. A
        // walk that does not take it for one meets a segment that hides all the scans.
        let mut hidden = made_up_jpeg(0xC2, (8192, 8192), halved, &hundred, 1);
        let first = hidden.windows(2).position(|two| two == [0xFF, 0xDA]);
        // After its marker, its header of three components and its byte of data.
        let after = first.unwrap() + 2 + 12 + 1;
        let start = [0xFF, 0xD8, 0, 6, 0xFF, 0xE0, 0xFF, 0xFF];
        hidden.splice(after..after, start);
        assert_eq!(jpeg_scan_bytes(&hidden, MAX_JPEG_SCANS), Err(()));
        assert_eq!(refused(&hidden), "too large to show");
        // An odd header hides nothing.
        let mut odd = made_up_jpeg(0xC0, (4096, 4096), FLAT, &[&[1][..]; 40], 8);
        odd.splice(2..2, [0]);
        assert!(check_jpeg_scans(&odd, 4096, 4096).is_err());
    }

    #[test]
    fn progressive_jpeg_above_scan_limit_is_rejected_without_fallback() {
        // 272 > EMOTE_PIXELS.0 * 2 (256), so decoding routes through `decode_jpeg_scaled`.
        let within = synthetic_progressive_gray_jpeg(272, 16, MAX_JPEG_SCANS);
        // 34 by 2 blocks of a bit each.
        assert_eq!(
            jpeg_scan_bytes(&within, MAX_JPEG_SCANS),
            Ok(Some(MAX_JPEG_SCANS * 9))
        );
        let decoded = decode(&within, EMOTE_PIXELS).expect("100 scans should decode cleanly");
        assert_eq!(decoded.original, (272, 16));

        let too_many = synthetic_progressive_gray_jpeg(272, 16, MAX_JPEG_SCANS + 5);
        assert_eq!(jpeg_scan_bytes(&too_many, MAX_JPEG_SCANS), Ok(None));
        assert_eq!(
            decode(&too_many, EMOTE_PIXELS).err().as_deref(),
            Some("the file is damaged")
        );
    }

    #[test]
    fn a_large_jpeg_without_its_pixels_is_not_made_up_block_by_block() {
        // The smallest whole one: a bit for each of the 34 by 2 blocks.
        let whole = synthetic_progressive_gray_jpeg(272, 16, 1);
        assert_eq!(jpeg_scan_bytes(&whole, MAX_JPEG_SCANS), Ok(Some(9)));
        assert!(jpeg_may_be_whole(9, 272, 16) && !jpeg_may_be_whole(8, 272, 16));
        // Cut off in the scan it has what is there, also with a stuffed byte in it.
        let cut = &whole[..whole.len() - 5];
        assert_eq!(jpeg_scan_bytes(cut, MAX_JPEG_SCANS), Ok(Some(6)));
        let mut stuffed = whole[..whole.len() - 4].to_vec();
        stuffed.extend_from_slice(&[0xFF, 0x00, 0xFF, 0xD9]);
        assert_eq!(jpeg_scan_bytes(&stuffed, MAX_JPEG_SCANS), Ok(Some(9)));

        // A photo that lost its end is shown as far as it goes, as before.
        let mut photo = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_fn(1400, 1000, |x, y| {
            image::Rgb([(x / 6) as u8, (y / 4) as u8, 90])
        }))
        .write_to(&mut Cursor::new(&mut photo), ImageFormat::Jpeg)
        .unwrap();
        let scan_bytes = jpeg_scan_bytes(&photo, MAX_JPEG_SCANS).unwrap().unwrap();
        assert!(jpeg_may_be_whole(scan_bytes, 1400, 1000));
        photo.truncate(photo.len() - scan_bytes + 1000);
        assert!(!jpeg_may_be_whole(1000, 1400, 1000));
        let decoded = decode(&photo, EMOTE_PIXELS).expect("the part that is there");
        assert_eq!(decoded.original, (1400, 1000));
    }

    #[test]
    fn jpeg_scan_counter_skips_app_segment_payload_bytes() {
        let mut base = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(272, 16, image::Rgb([30, 90, 150])))
            .write_to(&mut Cursor::new(&mut base), ImageFormat::Jpeg)
            .unwrap();
        // Repeat 0xFF 0xDA 120 times inside an APP1 segment (payload length 240 + 2).
        let payload: Vec<u8> = [0xFFu8, 0xDA].into_iter().cycle().take(240).collect();
        let seg_len = (payload.len() + 2) as u16;
        let mut with_app1 = Vec::with_capacity(base.len() + payload.len() + 4);
        with_app1.extend_from_slice(&base[..2]);
        with_app1.extend_from_slice(&[0xFF, 0xE1]);
        with_app1.extend_from_slice(&seg_len.to_be_bytes());
        with_app1.extend_from_slice(&payload);
        with_app1.extend_from_slice(&base[2..]);

        let scan_bytes = jpeg_scan_bytes(&with_app1, MAX_JPEG_SCANS);
        assert!(matches!(scan_bytes, Ok(Some(_))));
        assert_eq!(scan_bytes, jpeg_scan_bytes(&base, MAX_JPEG_SCANS));
        let decoded = decode(&with_app1, EMOTE_PIXELS).expect("APP1 payload bytes are not SOS");
        assert_eq!(decoded.original, (272, 16));
    }

    #[test]
    fn expired_decode_deadline_fails_without_fallback() {
        let mut large_jpg = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(1400, 64, image::Rgb([80, 120, 200])))
            .write_to(&mut Cursor::new(&mut large_jpg), ImageFormat::Jpeg)
            .unwrap();
        let expired = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap_or_else(std::time::Instant::now);

        assert!(matches!(
            decode_jpeg_scaled(
                &large_jpg,
                THUMBNAIL_PIXELS,
                DecodeLimits::NATIVE,
                Some(expired)
            ),
            Err(JpegScaledError::TimedOut)
        ));
        assert_eq!(
            decode_within(&large_jpg, THUMBNAIL_PIXELS, Some(expired))
                .err()
                .as_deref(),
            Some(TIMED_OUT_REASON)
        );
    }

    #[test]
    fn deadline_cursor_checks_immediately_and_aborts_within_one_stride_after_expiry() {
        use std::io::Read as _;

        let data = vec![0x42u8; DEADLINE_CHECK_STRIDE * 3];
        let past = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap_or_else(std::time::Instant::now);
        let mut expired = DeadlineCursor::new(&data, Some(past));
        let mut one = [0u8; 1];
        assert_eq!(
            expired.read(&mut one).unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );

        let future = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut cursor = DeadlineCursor::new(&data, Some(future));
        // First read succeeds before expiry.
        assert_eq!(cursor.read(&mut one).unwrap(), 1);
        // Once the deadline passes mid-stream, byte-at-a-time reads fail within one stride.
        cursor.deadline = Some(past);
        let mut reads_after_expiry = 0usize;
        loop {
            match cursor.read(&mut one) {
                Ok(1) => {
                    reads_after_expiry += 1;
                    assert!(
                        reads_after_expiry <= DEADLINE_CHECK_STRIDE,
                        "deadline not enforced within one stride"
                    );
                }
                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => break,
                other => panic!("unexpected read result: {other:?}"),
            }
        }
        assert!(reads_after_expiry < DEADLINE_CHECK_STRIDE);
    }

    #[test]
    fn jpeg_with_truncated_trailing_segment_falls_through_to_image_reader() {
        let mut jpg = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(32, 32, image::Rgb([40, 120, 200])))
            .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
            .unwrap();
        // Pad 16 bytes past the last MCU's bit buffer, then place an unstuffed marker
        // with an out-of-bounds length before EOI: `jpeg_scan_bytes` returns
        // `Err(())`, so decoding skips `jpeg-decoder` and lets `ImageReader` decode it.
        let eoi = jpg.len() - 2;
        assert_eq!(jpg.get(eoi..), Some(&[0xFF, 0xD9][..]));
        let mut trailer = vec![0u8; 16];
        trailer.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF]);
        jpg.splice(eoi..eoi, trailer);
        assert_eq!(jpeg_scan_bytes(&jpg, MAX_JPEG_SCANS), Err(()));
        let decoded = decode(&jpg, THUMBNAIL_PIXELS)
            .expect("truncated trailing marker should skip jpeg-decoder and reach ImageReader");
        assert_eq!(decoded.original, (32, 32));
    }
}
