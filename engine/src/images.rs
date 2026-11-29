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
//! made on a thread of their own for the viewer), is in [`store`].

#[cfg(feature = "bench-pictures")]
pub mod bench;
#[cfg(not(target_family = "wasm"))]
mod detect;
#[cfg(any(target_family = "wasm", test))]
pub(crate) mod halfblocks;
mod store;

use std::io::Cursor;
use std::sync::Arc;

use image::imageops::FilterType;
use image::{
    DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader, Limits, Luma, RgbImage, Rgba,
    RgbaImage,
};
use matrix_sdk::ruma::events::room::MediaSource;

use crate::model::{ImageInfo, ImageSource, MediaRef};
use crate::platform::Platform;

#[cfg(not(target_family = "wasm"))]
pub(crate) use detect::{in_multiplexer, placeholders_broken};
#[cfg(not(target_family = "wasm"))]
pub use store::EncodeDone;
#[cfg(target_family = "wasm")]
pub use store::SlicedProtocol;
pub use store::{
    AvatarKind, AvatarPlacement, BROWSER_ENCODE_PER_FRAME, Encoded, ImageStore, ViewerContent,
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
/// (0.48 MP) and HD 1280×720 (0.92 MP) sender thumbnails. Above these ceilings, decoding
/// refuses at the header with "too large to show here" while Save still downloads the
/// original file.
pub const BROWSER_MAX_DECODE_SIDE: u32 = 2048;
pub const BROWSER_MAX_DECODE_PIXELS: u64 = 1_200_000;
pub const BROWSER_MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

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
    pub const NATIVE: Self = Self {
        max_side: MAX_DECODE_SIDE,
        max_pixels: u64::MAX,
        max_alloc: MAX_DECODE_ALLOC,
        too_large_reason: "too large to show",
    };

    /// Browser limits: single-threaded wasm where linear memory never shrinks back.
    pub const BROWSER: Self = Self {
        max_side: BROWSER_MAX_DECODE_SIDE,
        max_pixels: BROWSER_MAX_DECODE_PIXELS,
        max_alloc: BROWSER_MAX_DECODE_ALLOC,
        too_large_reason: "too large to show here",
    };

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

/// Returns the user-facing refusal reason (`"too large to show here"`) when `platform`
/// is [`Platform::Browser`], `info` has no usable thumbnail, and its event-declared
/// dimensions already exceed [`DecodeLimits::BROWSER`] even after maximum JPEG DCT
/// downscaling (1/8) when the image may be a JPEG.
///
/// In that case the app skips downloading the image altogether (both inline and in the
/// viewer) while keeping Save (`s`) working for the original file. The post-download
/// header check in [`decode_with_limits`] still stays active because event-declared
/// dimensions and MIME types are optional and untrusted.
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
    // JPEGs decode via 1/8 DCT scaling (e.g. a 12 MP 4032x3024 camera photo decodes at
    // 504x378 = 0.19 MP), so only pre-skip JPEGs that exceed MAX_DECODE_SIDE or still
    // exceed BROWSER limits at 1/8 scale. Non-JPEGs (PNG/WebP/GIF) cannot DCT-scale.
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
/// Custom emoji are fetched as thumbnails no larger than this.
pub const EMOTE_PIXELS: (u32, u32) = (64, 64);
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Kitty {
        /// The terminal accepts compressed transmissions.
        compress: bool,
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

/// The most cells a picture may take between messages in a pane this wide.
pub fn inline_limit(width: usize) -> (u16, u16) {
    let cols = MAX_COLS
        .min(u16::try_from(width).unwrap_or(u16::MAX))
        .max(1);
    // A narrow pane also gets less height, or one picture would fill the screen.
    (cols, MAX_ROWS.min((cols / 3).max(3)))
}

/// Decodes a downloaded file and scales it down to fit `max` pixels. Runs on a blocking
/// thread natively, or bounded by [`DecodeLimits::BROWSER`] in the browser. The error is
/// a short reason for the user.
pub fn decode(bytes: &[u8], max: (u32, u32)) -> Result<Decoded, String> {
    decode_with_limits(bytes, max, DecodeLimits::for_target())
}

/// Target dimensions fitting `original` inside `max` while keeping aspect ratio.
fn fit_within(original: (u32, u32), max: (u32, u32)) -> (u32, u32) {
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

const fn orientation_swaps_axes(orientation: image::metadata::Orientation) -> bool {
    matches!(
        orientation,
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    )
}

enum JpegScaledError {
    TooLarge,
    Damaged,
    Fallback,
}

/// Decodes a large JPEG with IDCT downscaling (`1/2`, `1/4`, or `1/8` via
/// [`jpeg_decoder::Decoder::scale`]) so a 12 MP phone camera photo decodes at ~0.19 MP
/// (~570 KiB) instead of allocating a 48 MiB full-resolution buffer, while preserving
/// EXIF orientation and true original dimensions.
fn decode_jpeg_scaled(
    bytes: &[u8],
    max: (u32, u32),
    decode_limits: DecodeLimits,
) -> Result<Decoded, JpegScaledError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().map_err(|_| JpegScaledError::Fallback)?;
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
    let orientation = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))
        .ok()
        .and_then(|mut d| d.orientation().ok())
        .unwrap_or(image::metadata::Orientation::NoTransforms);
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
        .map_err(|_| JpegScaledError::Fallback)?;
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
    let pixels = decoder.decode().map_err(|_| JpegScaledError::Fallback)?;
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
            for cmyk in pixels.as_chunks::<4>().0 {
                let k = u16::from(cmyk[3]);
                rgb.push(((u16::from(cmyk[0]) * k) / 255) as u8);
                rgb.push(((u16::from(cmyk[1]) * k) / 255) as u8);
                rgb.push(((u16::from(cmyk[2]) * k) / 255) as u8);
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
    Ok(Decoded { pixels, original })
}

/// [`decode`] with explicit [`DecodeLimits`], so browser and native limits are both
/// unit-tested natively.
pub fn decode_with_limits(
    bytes: &[u8],
    max: (u32, u32),
    decode_limits: DecodeLimits,
) -> Result<Decoded, String> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(decode_limits.max_side);
    limits.max_image_height = Some(decode_limits.max_side);
    limits.max_alloc = Some(decode_limits.max_alloc);
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "not a picture this app can read".to_owned())?;
    let too_large = decode_limits.too_large_reason;
    if reader.format() == Some(ImageFormat::Jpeg) {
        let mut probe = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        if probe.read_info().is_ok()
            && let Some(info) = probe.info()
        {
            let (w, h) = (u32::from(info.width), u32::from(info.height));
            if w > max.0.saturating_mul(2)
                || h > max.1.saturating_mul(2)
                || decode_limits.exceeds_dimensions(w, h)
            {
                match decode_jpeg_scaled(bytes, max, decode_limits) {
                    Ok(decoded) => return Ok(decoded),
                    Err(JpegScaledError::TooLarge) => return Err(too_large.to_owned()),
                    Err(JpegScaledError::Damaged) => return Err("the file is damaged".to_owned()),
                    Err(JpegScaledError::Fallback) => {
                        if decode_limits.exceeds_dimensions(w, h) {
                            return Err(too_large.to_owned());
                        }
                    }
                }
            }
        }
    }
    reader.limits(limits);
    let reason = |err: image::ImageError| {
        #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageError")]
        match err {
            image::ImageError::Limits(_) => too_large.to_owned(),
            image::ImageError::Unsupported(_) => "not a picture this app can read".to_owned(),
            _ => "the file is damaged".to_owned(),
        }
    };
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
    let mut image = DynamicImage::from_decoder(decoder).map_err(reason)?;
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
    Ok(Decoded { pixels, original })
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
pub fn decode_avatar(bytes: &[u8]) -> Result<Decoded, String> {
    // Larger than it is kept at, to leave enough of a non-square one for cutting.
    let decoded = decode(bytes, (AVATAR_PIXELS.0 * 4, AVATAR_PIXELS.1 * 4))?;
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
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use crate::model::{ImageInfo, ImageSource, MediaRef};
    use matrix_sdk::ruma::OwnedMxcUri;
    use matrix_sdk::ruma::events::room::MediaSource;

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
        }
    }

    pub fn decoded(width: u32, height: u32) -> Decoded {
        Decoded {
            pixels: Arc::new(demo_picture(width, height)),
            original: (width, height),
        }
    }

    pub fn kitty() -> Graphics {
        Graphics {
            protocol: Some(Protocol::Kitty { compress: false }),
            font: (10, 20),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend(kind);
        chunk.extend(data);
        let crc = crc32(&chunk[4..]);
        chunk.extend(crc.to_be_bytes());
        chunk
    }

    /// The chunks of a PNG file as (type, data).
    fn png_chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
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

    const FIRST: Rgba<u8> = Rgba([220, 30, 30, 255]);
    const SECOND: Rgba<u8> = Rgba([30, 30, 220, 255]);
    const ANIMATED: (u32, u32) = (8, 6);

    /// Whether `pixel` is `colour`, give or take a shade: a GIF keeps its colours in a
    /// table, and an animated WebP rounds them when a frame is laid on its canvas.
    fn same_colour(pixel: [u8; 4], colour: Rgba<u8>) -> bool {
        pixel
            .iter()
            .zip(colour.0)
            .all(|(got, want)| got.abs_diff(want) <= 12)
    }

    /// A GIF of two frames: the first all `FIRST`, the second all `SECOND`.
    fn animated_gif() -> Vec<u8> {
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
    fn animated_png() -> Vec<u8> {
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
    fn animated_webp() -> Vec<u8> {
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

        // 3. Encrypted non-JPEG WITHOUT sender thumbnail within the browser limit -> allowed;
        //    above 1.2 MP or 2048 px -> skips download immediately.
        for dims in [(800, 600), (1200, 1000), (1280, 720), (2048, 500)] {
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
                "{dims:?} PNG should be allowed"
            );
        }
        for dims in [
            (4032, 3024),
            (1600, 1200),
            (1200, 1001),
            (3000, 100),
            (100, 2049),
        ] {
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
                "{dims:?} PNG should skip download in browser"
            );
            assert_eq!(
                browser_skip_download_reason(Platform::Terminal, &huge),
                None,
                "{dims:?} must never skip on Terminal"
            );
        }

        // 4. Encrypted camera JPEG WITHOUT sender thumbnail: DCT 1/8 scaling covers up to
        //    ~48+ MP, while colossal (>76 MP or >16384 px) JPEGs still pre-skip.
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
                "{dims:?} JPEG should be allowed via 1/8 DCT scaling"
            );
        }
        for dims in [(12000, 9000), (20000, 1000)] {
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
                "{dims:?} JPEG exceeds even 1/8 DCT browser limits"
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
        };
        assert_eq!(browser_skip_download_reason(Platform::Browser, &demo), None);
    }
}
