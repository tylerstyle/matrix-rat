//! GIF: a header, then blocks: images, and extensions, whose data comes in pieces of up to
//! 255 bytes.

use super::{New, Walk, Walked, ensure};

/// How often an animation is played: the block of an application's extension that says
/// so, of the two applications that every other app understands.
const LOOPS: [&[u8; 11]; 2] = [b"NETSCAPE2.0", b"ANIMEXTS1.0"];

/// Stays: the header, the images with their colour tables, what says how long each is
/// shown and what of it is transparent, and how often the animation is played. All else
/// goes: comments, texts, the extensions of applications (XMP is one), and what follows
/// the end.
pub(super) fn walk(file: &mut Walk<'_>) -> Walked<Option<New>> {
    ensure(matches!(&file.read(0)?, b"GIF87a" | b"GIF89a"))?;
    let mut at = 13 + color_table(file.byte(10)?);
    file.keep(0, at)?;
    // What says how the next image is shown: written with that image, or gone with a text.
    let mut control: Option<[u8; 8]> = None;
    let (mut looped, mut image) = (false, false);
    loop {
        let start = at;
        match file.byte(at)? {
            // An image: its place and size, its colour table, how its codes begin.
            0x2C => {
                let table = color_table(file.byte(at + 9)?);
                at = blocks_end(file, at + 10 + table + 1)?;
                if let Some(control) = control.take() {
                    file.put(&control, start)?;
                }
                file.keep(start, at - start)?;
                image = true;
            }
            0x21 => {
                let label = file.byte(at + 1)?;
                at = blocks_end(file, at + 2)?;
                match label {
                    0xF9 => {
                        ensure(at - start == 8)?;
                        control = Some(file.read(start)?);
                    }
                    0x01 => control = None,
                    0xFF if !looped => {
                        if let Some(block) = loop_block(file, start) {
                            file.put(&block, at)?;
                            looped = true;
                        }
                    }
                    _ => {}
                }
            }
            0x3B => {
                ensure(image)?;
                // What follows is not looked at, and goes.
                file.keep(at, 1)?;
                return Ok(None);
            }
            _ => return Err(super::CannotClean),
        }
    }
}

/// The length of the colour table that `flags` tell of: three bytes a colour.
fn color_table(flags: u8) -> usize {
    if flags & 0x80 == 0 {
        0
    } else {
        3 << ((flags & 7) + 1)
    }
}

/// Where the pieces of data that begin at `at` end: after the empty one.
fn blocks_end(file: &Walk<'_>, mut at: usize) -> Walked<usize> {
    loop {
        let length = usize::from(file.byte(at)?);
        at += 1 + length;
        if length == 0 {
            return Ok(at);
        }
    }
}

/// The extension at `start` made anew with nothing but how often the animation is
/// played, if that is what it is for.
fn loop_block(file: &Walk<'_>, start: usize) -> Option<Vec<u8>> {
    let head = file.part(start, 14).ok()?;
    let [_, _, 11, name @ ..] = head else {
        return None;
    };
    LOOPS.iter().find(|known| known.as_slice() == name)?;
    // An app may put more into it than the count.
    let mut at = start + head.len();
    loop {
        let length = usize::from(file.byte(at).ok()?);
        if length == 0 {
            return None;
        }
        let piece = file.part(at, 1 + length).ok()?;
        if let [3, 1, ..] = piece {
            let mut block = head.to_vec();
            block.extend_from_slice(piece);
            block.push(0);
            return Some(block);
        }
        at += 1 + length;
    }
}
