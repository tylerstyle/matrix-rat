//! Decoding: from the bytes of a file to pixels, made smaller and turned the right way up, within limits of
//! size, memory and time.

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use std::io::Cursor;
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use std::sync::Arc;
// The clock of a decoder's deadline. The worker of the terminal gives it as std's; the browser
// has no such clock, and decodes here only to measure pictures.
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;

#[cfg(any(not(target_family = "wasm"), test))]
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat};
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use image::{GrayImage, ImageReader, Limits, Luma, RgbImage};

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use super::jpeg::{MAX_JPEG_SCANS, jpeg_may_be_whole, jpeg_scan_bytes};
use super::jpeg::{check_jpeg_scans, damaged_jpeg, jpeg_kept_bytes, too_much_for_memory};
#[cfg(any(not(target_family = "wasm"), test))]
use super::limits::AVATAR_PIXELS;
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use super::limits::{DecodeLimits, MAX_DECODE_SIDE, fit_within};
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
use super::{Decoded, animation};
#[cfg(all(target_family = "wasm", any(test, feature = "bench-pictures")))]
use crate::time::Instant;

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

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
const TIMED_OUT_REASON: &str = "took too long to load";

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
    pub(super) inner: Cursor<&'a [u8]>,
    pub(super) deadline: Option<Instant>,
    /// Remaining read/seek budget before the next clock check (`0` checks immediately).
    until_check: usize,
}

#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
impl<'a> DeadlineCursor<'a> {
    pub(super) fn new(bytes: &'a [u8], deadline: Option<Instant>) -> Self {
        Self {
            inner: Cursor::new(bytes),
            deadline,
            until_check: 0,
        }
    }

    pub(super) fn check(&mut self, work: usize) -> std::io::Result<()> {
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

/// [`decode_avatar_within`], without a deadline.
#[cfg(any(test, feature = "fuzzing"))]
pub fn decode_avatar(bytes: &[u8]) -> Result<Decoded, String> {
    decode_avatar_within(bytes, None)
}

/// Decodes a room picture and makes it a small square, cut from the middle.
/// Stops early once `deadline` has passed.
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

#[cfg(test)]
mod tests;
