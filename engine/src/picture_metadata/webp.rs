//! WebP: a RIFF file, whose chunks have a kind, a length and a zero after an odd length.
//! A simple one is a single chunk with the picture. An extended one starts with `VP8X`,
//! whose flags say what follows, and an animation's frames hold chunks of their own.

use super::{New, TURNED, Walk, Walked, ensure, orientation, turned};

/// A chunk's kind and length.
const HEAD: usize = 8;
/// Where the flags are: after the file's own header and that of `VP8X`, the first chunk.
const FLAGS: usize = 20;
const HAS_PROFILE: u8 = 0x20;
const HAS_ALPHA: u8 = 0x10;
const HAS_EXIF: u8 = 0x08;
const ANIMATED: u8 = 0x02;
/// What a frame of an animation says of itself before its own chunks: its place, its
/// size and its time.
const FRAME: usize = 16;

/// A frame of an animation, while its chunks are walked.
struct Frame {
    /// Where its chunk begins in the kept part.
    kept: usize,
    /// Where it ends in the file.
    end: usize,
    alpha: bool,
    image: bool,
}

/// Stays: the picture (its transparency, its colour profile) and the animation. A new
/// `EXIF` chunk with the orientation takes the place of the first one. Any other chunk
/// goes, XMP among them, in the frames of an animation too, and so does what follows the
/// file's own end.
pub(super) fn walk(file: &mut Walk<'_>) -> Walked<Option<New>> {
    ensure(file.read(0)? == *b"RIFF" && file.read(8)? == *b"WEBP")?;
    let end = length_at(file, 4)?
        .checked_add(HEAD)
        .ok_or(super::CannotClean)?;
    ensure(end <= file.bytes().len())?;
    file.keep(0, 12)?;
    let mut at = 12;
    let extended = file.read(at)? == *b"VP8X";
    let mut flags = 0;
    let (mut profile, mut alpha, mut image) = (false, false, false);
    let mut frame: Option<Frame> = None;
    // Where the first `EXIF` was and how it turns the picture: the app's decoder goes by
    // that one.
    let mut exif = None;
    loop {
        if let Some(done) = frame.take_if(|frame| frame.end == at) {
            ensure(done.image)?;
            // Its length, without the chunks that went.
            let length = length_of(file.kept - done.kept - HEAD)?;
            file.patch(done.kept + 4, &length)?;
        }
        if at == end {
            break;
        }
        let kind: [u8; 4] = file.read(at)?;
        let length = length_at(file, at + 4)?;
        let body = file.part(at + HEAD, length)?;
        // The zero after an odd length is there too, and all of it before the end of what
        // it is in.
        let next = at + HEAD + length + length % 2;
        ensure(next <= frame.as_ref().map_or(end, |frame| frame.end))?;
        let animated = flags & ANIMATED != 0;
        let stays = match (&kind, &mut frame) {
            (b"ALPH", Some(frame)) => {
                ensure(!frame.alpha && !frame.image)?;
                frame.alpha = true;
                true
            }
            (b"VP8 " | b"VP8L", Some(frame)) => {
                ensure(!frame.image)?;
                frame.image = true;
                true
            }
            (_, Some(_)) => false,
            (b"VP8X", None) => {
                ensure(at == 12 && length == 10)?;
                flags = body.first().copied().unwrap_or_default();
                true
            }
            (b"ICCP", None) if extended && !profile => {
                profile = true;
                true
            }
            (b"ANIM", None) if animated => ensure(length == 6).map(|()| true)?,
            (b"ANMF", None) if animated => {
                ensure(length >= FRAME && length % 2 == 0)?;
                frame = Some(Frame {
                    kept: file.kept,
                    end: next,
                    alpha: false,
                    image: false,
                });
                image = true;
                file.keep(at, HEAD + FRAME)?;
                at += HEAD + FRAME;
                continue;
            }
            (b"ALPH", None) if extended && !animated => {
                ensure(!alpha && !image)?;
                alpha = true;
                true
            }
            (b"VP8 " | b"VP8L", None) if !animated && (extended || at == 12) => {
                ensure(!image)?;
                image = true;
                true
            }
            (b"EXIF", None) if extended => {
                if exif.is_none() {
                    exif = Some((file.kept, orientation(body)));
                }
                false
            }
            _ => false,
        };
        if stays {
            file.keep(at, HEAD + length)?;
            if length % 2 == 1 {
                file.put(&[0], next)?;
            }
        }
        at = next;
    }
    ensure(image)?;
    let turn = exif.and_then(|(at, turn)| Some((at, turned(turn)?)));
    if extended {
        let mut kept = flags & (HAS_ALPHA | ANIMATED);
        if profile {
            kept |= HAS_PROFILE;
        }
        if turn.is_some() {
            kept |= HAS_EXIF;
        }
        // The three bytes after the flags are of no use yet.
        file.patch(FLAGS, &[kept, 0, 0, 0])?;
    }
    let new = turn.map(|(at, tiff)| {
        let mut bytes = b"EXIF".to_vec();
        // Of a fixed, small size.
        bytes.extend_from_slice(&(TURNED as u32).to_le_bytes());
        bytes.extend_from_slice(&tiff);
        New { at, bytes }
    });
    let added = new.as_ref().map_or(0, |new| new.bytes.len());
    let length = length_of(file.kept - HEAD + added)?;
    file.patch(4, &length)?;
    Ok(new)
}

fn length_at(file: &Walk<'_>, at: usize) -> Walked<usize> {
    usize::try_from(u32::from_le_bytes(file.read(at)?)).map_err(|_| super::CannotClean)
}

fn length_of(length: usize) -> Walked<[u8; 4]> {
    let length = u32::try_from(length).map_err(|_| super::CannotClean)?;
    Ok(length.to_le_bytes())
}
