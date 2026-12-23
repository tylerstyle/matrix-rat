//! PNG, with its animations (APNG): chunks, each with its length, its kind and a checksum.

use super::{New, Walk, Walked, ensure, orientation, turned};

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

/// Stays: the picture's own chunks, transparency, what the colours mean, the size of a
/// pixel and the animation. A new `eXIf` chunk with the orientation takes the place of
/// the first one. All else goes: texts (XMP among them), the time, chunks of any app's
/// own, and what follows the end: an editor that wrote a cropped screenshot over the old
/// file has left the rest of that one there.
pub(super) fn walk(file: &mut Walk<'_>) -> Walked<Option<New>> {
    ensure(file.read(0)? == SIGNATURE)?;
    file.keep(0, SIGNATURE.len())?;
    let mut at = SIGNATURE.len();
    let (mut first, mut data) = (true, false);
    // Where the first `eXIf` was and how it turns the picture: the app's decoder, and
    // others, go by that one.
    let mut exif = None;
    loop {
        let length = u32::from_be_bytes(file.read(at)?);
        ensure(length <= i32::MAX.unsigned_abs())?;
        let length = usize::try_from(length).map_err(|_| super::CannotClean)?;
        let kind: [u8; 4] = file.read(at + 4)?;
        let body = file.part(at + 8, length)?;
        // The checksum is there too.
        let sum: [u8; 4] = file.read(at + 8 + length)?;
        ensure(first == (kind == *b"IHDR"))?;
        first = false;
        if kind == *b"IEND" {
            // Always the same four bytes. Others would stay, at the very end of the file.
            ensure(sum == crc(&[&kind, body]).to_be_bytes())?;
        }
        let stays = match &kind {
            b"eXIf" => {
                if exif.is_none() {
                    let sound = crc(&[&kind, body]).to_be_bytes() == sum;
                    exif = Some((file.kept, sound.then(|| orientation(body)).flatten()));
                }
                false
            }
            _ => match size_is_right(&kind, length) {
                Some(right) => ensure(right).map(|()| true)?,
                // A chunk nobody needs to know (its first letter is small) goes. Without
                // any other the picture could not be read.
                None => {
                    ensure(kind.iter().all(u8::is_ascii_alphabetic))?;
                    ensure(kind.first().is_some_and(u8::is_ascii_lowercase))?;
                    false
                }
            },
        };
        let whole = length + 12;
        if stays {
            file.keep(at, whole)?;
        }
        at += whole;
        data |= kind == *b"IDAT";
        if kind == *b"IEND" {
            ensure(data)?;
            // What follows is not looked at, and goes.
            break;
        }
    }
    let turn = exif.and_then(|(at, turn)| Some((at, turned(turn)?)));
    Ok(turn.map(|(at, tiff)| {
        // Of a fixed, small size.
        let mut bytes = (tiff.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"eXIf");
        bytes.extend_from_slice(&tiff);
        bytes.extend_from_slice(&crc(&[b"eXIf", &tiff]).to_be_bytes());
        New { at, bytes }
    }))
}

/// Whether a chunk that stays has a size it can have; `None` for one that does not stay.
fn size_is_right(kind: &[u8; 4], length: usize) -> Option<bool> {
    Some(match kind {
        b"IHDR" => length == 13,
        b"PLTE" => length <= 3 * 256 && length.is_multiple_of(3),
        b"IDAT" => true,
        b"IEND" => length == 0,
        // Transparency.
        b"tRNS" => length <= 256,
        // What the colours mean. Two were first proposed with a small last letter: files
        // have both.
        b"cHRM" => length == 32,
        b"gAMA" => length == 4,
        b"iCCP" => true,
        b"sBIT" => (1..=4).contains(&length),
        b"sRGB" => length == 1,
        b"cICP" => length == 4,
        b"mDCV" | b"mDCv" => length == 24,
        b"cLLI" | b"cLLi" => length == 8,
        b"bKGD" => matches!(length, 1 | 2 | 6),
        // The size of a pixel.
        b"pHYs" => length == 9,
        // The animation: how long, each frame's place and time, its data.
        b"acTL" => length == 8,
        b"fcTL" => length == 26,
        b"fdAT" => length >= 4,
        _ => return None,
    })
}

/// The checksum of a chunk (CRC-32, as in zip and gzip) over its kind and its data.
fn crc(parts: &[&[u8]]) -> u32 {
    !parts.iter().copied().flatten().fold(!0, |crc, byte| {
        let low = (crc ^ u32::from(*byte)) & 0xFF;
        // At most 255, and the table has 256.
        CRC.get(low as usize).copied().unwrap_or_default() ^ (crc >> 8)
    })
}

/// The checksum of each single byte, by the reversed polynomial 0xEDB88320.
#[expect(
    clippy::indexing_slicing,
    reason = "worked out while building: `byte` runs over the 256 entries, and an index out \
              of range would stop the build, not the app"
)]
const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
};
