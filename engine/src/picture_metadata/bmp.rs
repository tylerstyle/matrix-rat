//! BMP: two headers, a palette, the pixels, and at most a colour profile after them. It
//! has no place for metadata; what could hide some goes or is not accepted.

use super::{New, Walk, Walked, ensure};

/// The file's own header: what it is, its length, where the pixels are.
const FILE: usize = 14;
/// The oldest of the headers about the picture, with smaller numbers.
const CORE: usize = 12;
/// The first header that can name a colour profile.
const WITH_PROFILE: usize = 124;
/// What the last header says of the colours: a profile in the file, or the path of one on
/// the disk.
const PROFILE_HERE: [u8; 4] = *b"DEBM";
const PROFILE_LINKED: [u8; 4] = *b"KNIL";

/// The size of the header about the picture, if it is one that this module knows: the
/// letters "BM" alone begin many a text.
pub(super) fn header(head: &[u8]) -> Option<usize> {
    let size = head.get(FILE..FILE + 4)?.try_into().ok()?;
    let size = usize::try_from(u32::from_le_bytes(size)).ok()?;
    (head.starts_with(b"BM") && matches!(size, CORE | 40 | 52 | 56 | 108 | WITH_PROFILE))
        .then_some(size)
}

/// Everything up to the end of the pixels, or of the colour profile after them, stays; what
/// follows goes. Bytes between the parts must be zeros.
pub(super) fn walk(file: &mut Walk<'_>) -> Walked<Option<New>> {
    let header = header(file.bytes()).ok_or(super::CannotClean)?;
    let pixels = number(file, 10)?;
    let (width, height, depth, compression, stated, colors) = if header == CORE {
        let [width, height, _, depth] = [18, 20, 22, 24].map(|at| file.read(at).ok());
        let number = |bytes: Option<[u8; 2]>| bytes.map(u16::from_le_bytes).map(u64::from);
        let (width, height) = (number(width), number(height));
        let depth = number(depth).ok_or(super::CannotClean)?;
        (
            width.ok_or(super::CannotClean)?,
            height.ok_or(super::CannotClean)?,
            depth,
            0,
            0,
            0,
        )
    } else {
        // Negative sizes are of pictures that are stored from the top.
        let side = |at| -> Walked<u64> {
            Ok(u64::from(i32::from_le_bytes(file.read(at)?).unsigned_abs()))
        };
        (
            side(18)?,
            side(22)?,
            u64::from(u16::from_le_bytes(file.read(28)?)),
            number(file, 30)?,
            number(file, 34)?,
            number(file, 46)?,
        )
    };
    ensure(width > 0 && height > 0 && matches!(depth, 1 | 2 | 4 | 8 | 16 | 24 | 32))?;
    let size = match (compression, depth) {
        // Rows of whole 32-bit words. Two 32-bit numbers and a depth of at most 32: no
        // product of the first line overflows, that of the second is checked.
        (0 | 3 | 6, _) => (width * depth)
            .div_ceil(32)
            .checked_mul(4 * height)
            .ok_or(super::CannotClean)?,
        // Run lengths: only the header knows.
        (1, 8) | (2, 4) if stated > 0 => stated,
        // A whole JPEG or PNG in place of the pixels, or nothing known.
        _ => return Err(super::CannotClean),
    };
    let masks = match (compression, header) {
        (3, 40) => 12,
        (6, 40) => 16,
        _ => 0,
    };
    let palette = match (header, depth) {
        (CORE, 1..=8) => 3 << depth,
        (CORE, _) => 0,
        (_, 1..=8) if colors == 0 => 4 << depth,
        _ => 4 * colors,
    };
    let headers = (FILE + header) as u64 + masks + palette;
    zeros(file, headers, pixels)?;
    let mut end = pixels.checked_add(size).ok_or(super::CannotClean)?;
    if header == WITH_PROFILE {
        let kind: [u8; 4] = file.read(FILE + 56)?;
        // The path of a file on the user's disk.
        ensure(kind != PROFILE_LINKED)?;
        if kind == PROFILE_HERE {
            let profile = FILE as u64 + number(file, FILE + 112)?;
            zeros(file, end, profile)?;
            end = profile + number(file, FILE + 116)?;
        }
    }
    let length = u32::try_from(end).map_err(|_| super::CannotClean)?;
    file.keep(0, usize::try_from(end).map_err(|_| super::CannotClean)?)?;
    // The file's length, and four bytes for whoever wrote it.
    file.patch(2, &length.to_le_bytes())?;
    file.patch(6, &[0; 4])?;
    Ok(None)
}

fn number(file: &Walk<'_>, at: usize) -> Walked<u64> {
    Ok(u64::from(u32::from_le_bytes(file.read(at)?)))
}

/// Nothing is between `from` and `to`, which comes after it.
fn zeros(file: &Walk<'_>, from: u64, to: u64) -> Walked<()> {
    let length = to.checked_sub(from).ok_or(super::CannotClean)?;
    let place = |at: u64| usize::try_from(at).map_err(|_| super::CannotClean);
    let gap = file.part(place(from)?, place(length)?)?;
    ensure(gap.iter().all(|byte| *byte == 0))
}
