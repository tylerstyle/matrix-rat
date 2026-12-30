//! What the first bytes of a picture say, before the browser is given the file to decode: its format, its
//! size, whether it moves. A file that is no picture, or too large a one, is refused here.

use super::exif::jpeg_header_exif_swaps;
use super::limits::DecodeLimits;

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

#[cfg(test)]
mod tests;
