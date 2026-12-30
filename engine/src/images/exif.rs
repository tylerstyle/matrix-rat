//! Which way up a photo is: the orientation that a camera writes into the file, read from the Exif data of
//! a JPEG or from a TIFF header.

use super::jpeg::jpeg_header;

/// Validates JPEG segment framing up to `SOFn`/`SOS` (preventing malformed zero-length
/// marker loops) and extracts whether an EXIF Orientation tag (`0x0112`) swaps width and
/// height (values `5..=8`), without decoding any pixels.
pub(super) fn jpeg_header_exif_swaps(bytes: &[u8]) -> Result<bool, String> {
    jpeg_header(bytes).map(|header| header.swaps)
}

/// Parses EXIF `APP1` payload (`Exif\0\0` + TIFF header + IFD0) for tag `0x0112`
/// (Orientation) with zero allocations.
pub(super) fn parse_exif_orientation(payload: &[u8]) -> Option<u16> {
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

#[cfg(test)]
mod tests;
