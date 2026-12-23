//! JPEG: segments, each with its length, and the compressed data after each scan's
//! header, which runs to the next marker.

use super::{New, Walk, Walked, ensure, orientation, turned};

/// A JFIF header without a thumbnail, and what says that it is one.
const JFIF: usize = 14;
/// Adobe's segment: it says how the colours are stored.
const ADOBE: usize = 12;

/// Stays: the tables, the frame, the scans with their data, the restart interval and the
/// line count; before the first scan also the JFIF header (without its thumbnail),
/// Adobe's segment and the colour profile. A new Exif block with the orientation takes
/// the place of the first one. All else goes: every other application segment (Exif, XMP,
/// Photoshop's, the list of further pictures), comments, and what follows the end of the
/// image: a motion photo's video, the gain map of an HDR photo.
pub(super) fn walk(file: &mut Walk<'_>) -> Walked<Option<New>> {
    ensure(file.read(0)? == [0xFF, 0xD8])?;
    file.keep(0, 2)?;
    let mut at = 2;
    let (mut jfif, mut frame, mut scan) = (false, false, false);
    // Where the first Exif block was, and how the last one that says so turns the picture:
    // the app's decoders, and others, go by the last.
    let (mut exif, mut turn) = (None, None);
    loop {
        // A marker: 0xFF (any number of them: only the last is kept), and which one.
        ensure(file.byte(at)? == 0xFF)?;
        while file.byte(at)? == 0xFF {
            at += 1;
        }
        let (start, marker) = (at - 1, file.byte(at)?);
        if marker == 0xD9 {
            ensure(scan)?;
            // What follows is not looked at, and goes.
            file.keep(start, 2)?;
            break;
        }
        // Every other marker allowed here has a length, which counts itself.
        let length = usize::from(u16::from_be_bytes(file.read(at + 1)?));
        ensure(length >= 2)?;
        let body = file.part(at + 3, length - 2)?;
        at += 1 + length;
        let stays = match marker {
            // Quantization and Huffman tables, the arithmetic coder's settings.
            0xDB => ensure(tables(body, quantization_table)).map(|()| true)?,
            0xC4 => ensure(tables(body, huffman_table)).map(|()| true)?,
            0xCC => ensure(body.len() % 2 == 0).map(|()| true)?,
            // The frame: its kind, its size and its colour channels.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let channels = body.get(5).copied().map_or(0, usize::from);
                ensure(!frame && channels > 0 && body.len() == 6 + 3 * channels)?;
                frame = true;
                true
            }
            // The restart interval; the number of lines, told after the first scan.
            0xDD => ensure(body.len() == 2).map(|()| true)?,
            0xDC => ensure(scan && body.len() == 2).map(|()| true)?,
            0xDA => {
                let channels = body.first().copied().map_or(0, usize::from);
                ensure(frame && (1..=4).contains(&channels) && body.len() == 4 + 2 * channels)?;
                scan = true;
                at = scan_end(file, at)?;
                true
            }
            0xE0 if !scan && !jfif && body.starts_with(b"JFIF\0") && body.len() >= JFIF => {
                let mut header = cut(marker, body, JFIF);
                // The thumbnail's width and height.
                header.iter_mut().rev().take(2).for_each(|side| *side = 0);
                file.put(&header, at)?;
                jfif = true;
                false
            }
            0xE1 if !scan && body.starts_with(b"Exif\0\0") => {
                turn = orientation(body).or(turn);
                exif.get_or_insert(file.kept);
                false
            }
            0xE2 if !scan => profile_part(body),
            0xEE if !scan && body.starts_with(b"Adobe\0") && body.len() >= ADOBE => {
                let segment = cut(marker, body, ADOBE);
                file.put(&segment, at)?;
                false
            }
            // Other application segments, and comments.
            0xE0..=0xEF | 0xFE => false,
            // Markers without a length have no place here; others are of kinds no photo
            // has (hierarchical ones) or stand for nothing yet.
            _ => return Err(super::CannotClean),
        };
        if stays {
            file.keep(start, at - start)?;
        }
    }
    Ok(exif.zip(turned(turn)).map(|(at, tiff)| {
        let mut bytes = vec![0xFF, 0xE1, 0, 0];
        bytes.extend_from_slice(b"Exif\0\0");
        bytes.extend_from_slice(&tiff);
        New {
            at,
            bytes: with_length(bytes),
        }
    }))
}

/// Segment `marker` with the first `len` bytes of `body`.
fn cut(marker: u8, body: &[u8], len: usize) -> Vec<u8> {
    let mut segment = vec![0xFF, marker, 0, 0];
    segment.extend(body.iter().take(len));
    with_length(segment)
}

/// `segment` with its length written where it belongs: all but the marker counts.
fn with_length(mut segment: Vec<u8>) -> Vec<u8> {
    // Only for the few dozen bytes made here.
    let length = u16::try_from(segment.len().saturating_sub(2)).unwrap_or(u16::MAX);
    let bytes = length.to_be_bytes();
    let place = segment.iter_mut().skip(2).zip(bytes);
    place.for_each(|(to, from)| *to = from);
    segment
}

/// Whether `body` is nothing but whole tables; `table` gives the length of the one it
/// starts with.
fn tables(mut body: &[u8], table: impl Fn(&[u8]) -> Option<usize>) -> bool {
    while !body.is_empty() {
        let Some(rest) = table(body).and_then(|length| body.get(length..)) else {
            return false;
        };
        body = rest;
    }
    true
}

/// Its number and how wide its 64 values are, then the values.
fn quantization_table(body: &[u8]) -> Option<usize> {
    match body.first()? >> 4 {
        0 => Some(1 + 64),
        1 => Some(1 + 128),
        _ => None,
    }
}

/// Its number, how many codes there are of each of 16 lengths, and a value for each.
fn huffman_table(body: &[u8]) -> Option<usize> {
    let codes: usize = body.get(1..17)?.iter().copied().map(usize::from).sum();
    (codes <= 256).then_some(17 + codes)
}

/// A part of a colour profile, which says that it is one, and which of how many. Other
/// things live in the same kind of segment: the list of the further pictures in the file,
/// FlashPix data.
fn profile_part(body: &[u8]) -> bool {
    let part = body.strip_prefix(b"ICC_PROFILE\0");
    matches!(part, Some([number, count, ..]) if *number >= 1 && number <= count)
}

/// Where the data of a scan ends: at the next marker that is not one of the data's own (a
/// 0xFF of the data is followed by a zero, and restart markers stand between its parts).
fn scan_end(file: &Walk<'_>, mut at: usize) -> Walked<usize> {
    loop {
        let rest = file.bytes().get(at..).unwrap_or_default();
        let marker = rest.iter().position(|byte| *byte == 0xFF);
        let start = at + marker.ok_or(super::CannotClean)?;
        at = start;
        while file.byte(at)? == 0xFF {
            at += 1;
        }
        if !matches!(file.byte(at)?, 0x00 | 0xD0..=0xD7) {
            return Ok(start);
        }
        at += 1;
    }
}
