//! What is sent beside a picture: its size, a small version of it and a blurred preview. The terminal makes
//! them here; the browser makes them itself, and what it gives is checked.

use std::io::Cursor;

use image::{ImageDecoder, ImageReader, Limits};

use crate::files::BrowserThumbnail;
use crate::images::{BlurHash, MAX_DECODE_ALLOC, MAX_DECODE_SIDE};

/// The box a picture's or video poster's small version fits into, as other Matrix apps
/// make them.
pub const THUMBNAIL: (u32, u32) = (800, 600);

/// Hard upper bound on a browser-extracted video poster thumbnail's encoded bytes (1 MiB).
pub const MAX_VIDEO_THUMBNAIL_BYTES: usize = 1024 * 1024;

pub struct Picture {
    /// Pixel size as it is meant to be seen (after turning a camera's picture upright).
    pub width: u32,
    pub height: u32,
    pub thumbnail: Option<Thumbnail>,
    /// A blurred preview, where its pixels were at hand: only for a picture that was
    /// made smaller, whether that small version is worth sending or not. Content, as
    /// the picture is: it goes into the event and nowhere else.
    pub blurhash: Option<BlurHash>,
}

pub struct Thumbnail {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

impl BrowserThumbnail {
    /// Whether it is within the engine's bounds for a small version: in the box, at most
    /// [`MAX_VIDEO_THUMBNAIL_BYTES`], and a JPEG or PNG by its first bytes, as its type
    /// says. The browser checks what it made with this as well.
    pub fn within_bounds(&self) -> bool {
        let magic_matches = match self.mime {
            "image/jpeg" => self.bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "image/png" => self.bytes.starts_with(&[0x89, b'P', b'N', b'G']),
            _ => false,
        };
        self.width != 0
            && self.height != 0
            && self.width <= THUMBNAIL.0
            && self.height <= THUMBNAIL.1
            && self.bytes.len() <= MAX_VIDEO_THUMBNAIL_BYTES
            && magic_matches
    }
}

/// A small version the browser made (a video's poster, a picture's), when it is
/// [within bounds](BrowserThumbnail::within_bounds). `None` (and no small version, the
/// file still sent) for anything else.
pub(super) fn validated_thumbnail(small: &BrowserThumbnail) -> Option<Thumbnail> {
    small.within_bounds().then(|| Thumbnail {
        bytes: small.bytes.to_vec(),
        mime: small.mime,
        width: small.width,
        height: small.height,
    })
}

/// The blurred preview of a small version that passes the same check.
pub(super) fn validated_blurhash(small: &BrowserThumbnail) -> Option<BlurHash> {
    small.blurhash.clone().filter(|_| small.within_bounds())
}

/// `None` for anything this app cannot read as a picture; it is then sent as a file
/// of its type like any other. `small`: with a small version, when one is worth it.
pub(super) fn picture(bytes: &[u8], format: image::ImageFormat, small: bool) -> Option<Picture> {
    if !small {
        let Size {
            shown: (width, height),
            ..
        } = size(bytes, format)?;
        return Some(Picture {
            width,
            height,
            thumbnail: None,
            blurhash: None,
        });
    }
    let Header {
        decoder,
        stored: (width, height),
        orientation,
        shown: (shown_width, shown_height),
    } = header(bytes, format)?;
    let mut picture = Picture {
        width: shown_width,
        height: shown_height,
        thumbnail: None,
        blurhash: None,
    };
    // A picture that is small already is its own small version.
    if fits_the_box(shown_width, shown_height) {
        return Some(picture);
    }
    // Whatever the file's own format, turning and scaling may need four bytes a pixel.
    let as_rgba = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4);
    if decoder.total_bytes().max(as_rgba) > MAX_DECODE_ALLOC {
        return Some(picture);
    }
    let decoded = crate::images::decode_pixels(decoder, bytes, Some(format), MAX_DECODE_ALLOC);
    let Ok(mut image) = decoded else {
        // Damaged somewhere past its header, or too much to decode: still the user's file
        // to send.
        return Some(picture);
    };
    image.apply_orientation(orientation);
    let small = image.thumbnail(THUMBNAIL.0, THUMBNAIL.1);
    picture.blurhash = BlurHash::of(&small);
    let mut out = Vec::new();
    let (encoded, mime) = if small.color().has_alpha() {
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        (small.write_with_encoder(encoder), "image/png")
    } else {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
        (small.to_rgb8().write_with_encoder(encoder), "image/jpeg")
    };
    // Only worth sending along if it saves anything.
    if encoded.is_ok() && out.len() < bytes.len() {
        picture.thumbnail = Some(Thumbnail {
            width: small.width(),
            height: small.height(),
            bytes: out,
            mime,
        });
    }
    Some(picture)
}

/// A picture's header, read: nothing of its pixels is decoded.
struct Header<D> {
    /// Within the bounds for pictures that are shown.
    decoder: D,
    /// Its size as stored.
    stored: (u32, u32),
    /// How a camera says it is to be turned.
    orientation: image::metadata::Orientation,
    /// Its size as it is meant to be seen (turned upright).
    shown: (u32, u32),
}

/// [`Header`] of `bytes` in `format`; `None` for anything this app cannot read as a
/// picture, or beyond the bounds for pictures that are shown: such a picture is sent as
/// the file it is, without a size in pixels or a small version.
fn header(bytes: &[u8], format: image::ImageFormat) -> Option<Header<impl ImageDecoder + '_>> {
    use image::metadata::Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let sideways = matches!(
        orientation,
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH
    );
    let shown = if sideways {
        (height, width)
    } else {
        (width, height)
    };
    Some(Header {
        decoder,
        stored: (width, height),
        orientation,
        shown,
    })
}

/// A picture's size and kind, from its header alone.
struct Size {
    /// As it is meant to be seen (turned upright).
    shown: (u32, u32),
    /// Whether it has an alpha channel.
    alpha: bool,
}

/// [`Size`] of `bytes` in `format`, within the bounds [`header`] keeps; `None` where it
/// gives none. A JPEG's is read in place, without its decoder: that one takes the whole
/// file in first, and in the browser a copy of a large photo stays as wasm memory for
/// good, though only the header was wanted.
fn size(bytes: &[u8], format: image::ImageFormat) -> Option<Size> {
    if format != image::ImageFormat::Jpeg {
        let header = header(bytes, format)?;
        return Some(Size {
            shown: header.shown,
            alpha: header.decoder.color_type().has_alpha(),
        });
    }
    let jpeg = crate::images::jpeg_header(bytes).ok()?;
    let (width, height) = jpeg.stored?;
    if width == 0 || height == 0 || width > MAX_DECODE_SIDE || height > MAX_DECODE_SIDE {
        return None;
    }
    Some(Size {
        shown: if jpeg.swaps {
            (height, width)
        } else {
            (width, height)
        },
        alpha: false,
    })
}

/// Whether a picture of this size (as it is meant to be seen) fits the box of a small
/// version ([`THUMBNAIL`]): it is then its own small version.
pub(super) fn fits_the_box(width: u32, height: u32) -> bool {
    width <= THUMBNAIL.0 && height <= THUMBNAIL.1
}

/// The small version the browser makes of a picture given as its bytes, before it is
/// sent: its size, and whether it keeps an alpha channel (a PNG; else a JPEG).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SmallVersionBox {
    /// The picture as it is meant to be seen, fitted into [`THUMBNAIL`].
    pub width: u32,
    pub height: u32,
    /// Original oriented pixel dimensions from the header (used by browser fallback caps).
    pub original: (u32, u32),
    pub alpha: bool,
}

/// Result of probing leading image bytes (or a full file) for a browser-made small
/// version (`H3-7`, `uploads N5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmallVersionProbe {
    /// Image already fits within [`THUMBNAIL`] (it is its own small version); do not retry.
    FitsBox,
    /// Image exceeds [`THUMBNAIL`] and passes browser header limits; resize to this box.
    NeedsResize(SmallVersionBox),
    /// Supported image format whose header or orientation metadata was incomplete within
    /// this prefix (for example a JPEG with large APPn metadata past 256 KiB, or a VP8X
    /// extended WebP whose EXIF/XMP chunk sits past 256 KiB); retry once on the full file.
    HeaderIncomplete,
    /// Not a supported image format, corrupt header, or exceeds browser decode limits; do
    /// not retry with the full file resident in wasm memory.
    Unsupported,
}

/// Probes `bytes` (which may be a leading prefix of a file of `full_file_len` bytes) to
/// decide whether the browser should make a small version, skip it as already fitting or
/// unsupported, or retry once on the full file because the header was cut off (`uploads N5`).
pub fn probe_small_version_box(bytes: &[u8], full_file_len: u64) -> SmallVersionProbe {
    let truncated = (bytes.len() as u64) < full_file_len;
    let Ok(format) = image::guess_format(bytes) else {
        return SmallVersionProbe::Unsupported;
    };
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
            | image::ImageFormat::Bmp
    ) {
        return SmallVersionProbe::Unsupported;
    }
    let Some(Size { shown, alpha }) = size(bytes, format) else {
        if !truncated {
            return SmallVersionProbe::Unsupported;
        }
        // If `imagesize` already knows the dimensions exceed browser limits, refuse without
        // retrying on full bytes.
        match crate::images::check_browser_bitmap_header(bytes) {
            Err(ref err) if err == crate::images::DecodeLimits::BROWSER_BITMAP.too_large_reason => {
                return SmallVersionProbe::Unsupported;
            }
            Ok(hdr)
                if hdr.oriented_dimensions.0.max(hdr.oriented_dimensions.1)
                    <= THUMBNAIL.0.min(THUMBNAIL.1) =>
            {
                // Fits in the thumbnail box under any EXIF rotation.
                return SmallVersionProbe::FitsBox;
            }
            Ok(_) | Err(_) => {}
        }
        // Formats whose header/orientation chunks can legitimately lie past a 256 KiB
        // prefix (PNG with >256 KiB of iTXt/ICC/C2PA before IDAT, JPEG APPn metadata,
        // VP8X extended WebP trailing EXIF/XMP, GIF extensions), or genuinely short
        // prefixes (< 64 bytes) (`uploads N5`, `R3-12`).
        if matches!(
            format,
            image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::WebP
                | image::ImageFormat::Gif
        ) || bytes.len() < 64
        {
            return SmallVersionProbe::HeaderIncomplete;
        }
        return SmallVersionProbe::Unsupported;
    };
    if fits_the_box(shown.0, shown.1) {
        return SmallVersionProbe::FitsBox;
    }
    match crate::images::check_browser_bitmap_header(bytes) {
        Ok(_) => {
            let (width, height) = crate::images::fit_within(shown, THUMBNAIL);
            SmallVersionProbe::NeedsResize(SmallVersionBox {
                width,
                height,
                original: shown,
                alpha,
            })
        }
        Err(ref err) if err == crate::images::DecodeLimits::BROWSER_BITMAP.too_large_reason => {
            SmallVersionProbe::Unsupported
        }
        Err(_) if truncated => SmallVersionProbe::HeaderIncomplete,
        Err(_) => SmallVersionProbe::Unsupported,
    }
}

/// What the browser makes a small version at for `bytes` ([`DECODE_HERE`](super::prepare::DECODE_HERE)): only for a
/// file sent as a picture (its [`size`] read as [`prepare_bytes`](super::prepare_bytes) reads it), larger than
/// the box, and one the browser may decode outside wasm memory as it may a picture
/// received ([`check_browser_bitmap_header`](crate::images::check_browser_bitmap_header):
/// its kind, and its size within
/// [`DecodeLimits::BROWSER_BITMAP`](crate::images::DecodeLimits::BROWSER_BITMAP), a GIF's
/// as far as its first frame reaches). `None` otherwise: the file goes without one.
/// Reads the header only, and copies nothing.
pub fn small_version_box(bytes: &[u8]) -> Option<SmallVersionBox> {
    match probe_small_version_box(bytes, bytes.len() as u64) {
        SmallVersionProbe::NeedsResize(wanted) => Some(wanted),
        SmallVersionProbe::FitsBox
        | SmallVersionProbe::HeaderIncomplete
        | SmallVersionProbe::Unsupported => None,
    }
}

#[cfg(test)]
mod tests;
