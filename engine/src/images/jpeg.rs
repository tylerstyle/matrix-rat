//! What a JPEG says of itself before it is decoded: size and orientation, how much memory its blocks
//! would take, how many scans it has. A small file can ask for gigabytes or for hours, and is refused.

use image::ImageFormat;

use super::DAMAGED;
use super::exif::parse_exif_orientation;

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
/// [`jpeg_header_exif_swaps`](super::exif::jpeg_header_exif_swaps)).
pub(crate) fn jpeg_header(bytes: &[u8]) -> Result<JpegHeader, String> {
    let damaged = || DAMAGED.to_owned();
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
        // A frame header (`SOF0`..`SOF15`; `0xC4`, `0xC8` and `0xCC` are other segments):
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
pub(super) fn jpeg_kept_bytes(bytes: &[u8], width: u32, height: u32) -> u64 {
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
pub(super) fn check_jpeg_scans(bytes: &[u8], width: u32, height: u32) -> image::ImageResult<()> {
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

/// The `image` crate's own error for a JPEG that no decoder needs to see.
pub(super) fn damaged_jpeg(why: &'static str) -> image::ImageError {
    image::ImageError::Decoding(image::error::DecodingError::new(
        ImageFormat::Jpeg.into(),
        why,
    ))
}

/// The `image` crate's own error for a picture that is over a limit.
pub(super) fn too_much_for_memory() -> image::ImageError {
    image::ImageError::Limits(image::error::LimitError::from_kind(
        image::error::LimitErrorKind::InsufficientMemory,
    ))
}

/// Maximum Start of Scan (`0xFF 0xDA`) segments accepted in one JPEG, matching
/// `zune-jpeg`.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
pub(super) const MAX_JPEG_SCANS: usize = 100;

/// Walks JPEG marker segments and skips entropy-coded scan bytes (stuffed `0xFF 0x00`
/// and restart markers `RST0..=RST7`), stopping as soon as more than `max_scans` SOS
/// markers are seen. Returns `Ok(None)` above the limit, how many bytes the scans have
/// within it, or `Err(())` for a missing SOI or truncated/invalid segment length.
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
pub(super) fn jpeg_scan_bytes(bytes: &[u8], max_scans: usize) -> Result<Option<usize>, ()> {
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
pub(super) fn jpeg_may_be_whole(scan_bytes: usize, width: u32, height: u32) -> bool {
    let blocks = u64::from(width.div_ceil(8)) * u64::from(height.div_ceil(8));
    scan_bytes as u64 >= blocks.div_ceil(8)
}

#[cfg(test)]
mod tests;
