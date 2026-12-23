//! Removing the metadata of a picture before it is sent (the setting "Remove picture
//! metadata", off by default): the place, the date, the camera, comments, embedded
//! previews, and whatever follows the picture in its file, as a motion photo's video
//! does. Only how the picture is turned and what its colours mean stay. Nothing is
//! decoded and encoded again: the pixels are the very bytes they were.
//!
//! Each format has a list of what stays; what is not on it goes, known or not. A file
//! that is not built as its format says cannot be cleaned ([`CannotClean`]), and so
//! cannot a picture of a format this module does not know (HEIC, AVIF, TIFF, camera raw,
//! SVG, ...): it is not sent. Nobody gets the original instead: [`clean`] takes the
//! file's bytes and gives none back unless they are clean.
//!
//! The bytes come from anywhere, so nothing here believes a length before it was checked
//! against what is there: each file is walked once from front to back, without recursion,
//! and shortened in place, so that a large photo needs no second copy (the browser's
//! memory never shrinks).
//!
//! What a picture's own data holds is not looked at: a colour profile stays whole (it may
//! name the screen of a screenshot), and so does what is hidden within the pixels.

// The bytes come from a file of someone else's: they are read with `get` and the like,
// and an index or slice that cannot fail says why.
#![cfg_attr(not(test), warn(clippy::indexing_slicing))]

mod bmp;
mod gif;
mod jpeg;
mod kinds;
mod png;
#[cfg(test)]
pub(crate) mod tests;
mod webp;

use std::io::Cursor;

use image::{ImageDecoder, ImageFormat, ImageReader, Limits};

pub use kinds::{Told, What, told, what};

/// What becomes of the metadata of the pictures that are sent: the setting
/// `remove_picture_metadata`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Metadata {
    /// Every file goes as it is, to the byte.
    #[default]
    Keep,
    /// It is removed; a picture it cannot be removed from is not sent.
    Remove,
}

impl Metadata {
    /// As the setting says.
    pub fn from_setting(remove: bool) -> Self {
        if remove { Self::Remove } else { Self::Keep }
    }
}

/// A picture's metadata cannot be removed: its format is none this module knows, or the
/// file is damaged. It says no more: what is wrong with the file helps nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CannotClean;

type Walked<T> = Result<T, CannotClean>;

/// Goes on only if `sound`.
fn ensure(sound: bool) -> Walked<()> {
    if sound { Ok(()) } else { Err(CannotClean) }
}

/// `bytes` without their metadata, if they are a picture: by what they are, else by the
/// file's `name` or the type it was given with (`hint`). Any other file comes back as it
/// is. A picture that cannot be cleaned does not come back at all.
///
/// Linear in the file's size; the file is shortened in place.
pub fn clean(name: &str, hint: Option<&str>, bytes: Vec<u8>) -> Result<Vec<u8>, CannotClean> {
    let format = match what(name, hint, &bytes) {
        What::Other => return Ok(bytes),
        What::Uncleanable => return Err(CannotClean),
        What::Cleanable(format) => format,
    };
    let before = stored_size(&bytes, format).ok_or(CannotClean)?;
    let mut file = Walk::new(Bytes::Taken(bytes));
    let new = walk(&mut file, format)?;
    let cleaned = file.finish(new);
    // Read again as any other app will: still that format, still that size.
    let same = image::guess_format(&cleaned).ok() == Some(format)
        && stored_size(&cleaned, format) == Some(before);
    if same { Ok(cleaned) } else { Err(CannotClean) }
}

/// Whether [`clean`] would clean `bytes`, or has nothing to clean in them; nothing is
/// copied. For telling before the first of several files goes out.
pub fn check(name: &str, hint: Option<&str>, bytes: &[u8]) -> Result<(), CannotClean> {
    match what(name, hint, bytes) {
        What::Other => Ok(()),
        What::Uncleanable => Err(CannotClean),
        What::Cleanable(format) => {
            stored_size(bytes, format).ok_or(CannotClean)?;
            walk(&mut Walk::new(Bytes::Looked(bytes)), format).map(drop)
        }
    }
}

fn walk(file: &mut Walk<'_>, format: ImageFormat) -> Walked<Option<New>> {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign image::ImageFormat")]
    match format {
        ImageFormat::Jpeg => jpeg::walk(file),
        ImageFormat::Png => png::walk(file),
        ImageFormat::WebP => webp::walk(file),
        ImageFormat::Gif => gif::walk(file),
        ImageFormat::Bmp => bmp::walk(file),
        _ => Err(CannotClean),
    }
}

/// The size in pixels a picture is stored at (not turned), as the app's decoders read it
/// from its header. A JPEG's is read in place: its decoder would take a copy of the file.
fn stored_size(bytes: &[u8], format: ImageFormat) -> Option<(u32, u32)> {
    if format == ImageFormat::Jpeg {
        return crate::images::jpeg_header(bytes).ok()?.stored;
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(crate::images::MAX_DECODE_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    Some(reader.into_decoder().ok()?.dimensions())
}

/// The file being walked: only looked at, or taken, to be shortened in place.
enum Bytes<'a> {
    Looked(&'a [u8]),
    Taken(Vec<u8>),
}

/// A file walked from front to back. What stays is kept in its order ([`Walk::keep`]),
/// moved up to where the kept part ends; what is passed over is gone. The kept part never
/// reaches past what was read, so that what is still to be read is as it was.
struct Walk<'a> {
    bytes: Bytes<'a>,
    /// How much of the front is kept.
    kept: usize,
}

/// Bytes of our own to put into the kept part, once the walk is done.
struct New {
    /// Where, in the kept part.
    at: usize,
    bytes: Vec<u8>,
}

impl<'a> Walk<'a> {
    fn new(bytes: Bytes<'a>) -> Self {
        Self { bytes, kept: 0 }
    }

    fn bytes(&self) -> &[u8] {
        match &self.bytes {
            Bytes::Looked(bytes) => bytes,
            Bytes::Taken(bytes) => bytes,
        }
    }

    /// The `len` bytes at `at`, all of them there.
    fn part(&self, at: usize, len: usize) -> Walked<&[u8]> {
        at.checked_add(len)
            .and_then(|end| self.bytes().get(at..end))
            .ok_or(CannotClean)
    }

    fn read<const N: usize>(&self, at: usize) -> Walked<[u8; N]> {
        self.part(at, N)?.try_into().map_err(|_| CannotClean)
    }

    fn byte(&self, at: usize) -> Walked<u8> {
        self.bytes().get(at).copied().ok_or(CannotClean)
    }

    /// The `len` bytes at `from` stay.
    fn keep(&mut self, from: usize, len: usize) -> Walked<()> {
        self.part(from, len)?;
        ensure(from >= self.kept)?;
        if let Bytes::Taken(bytes) = &mut self.bytes
            && from > self.kept
        {
            bytes.copy_within(from..from + len, self.kept);
        }
        self.kept += len;
        Ok(())
    }

    /// Writes `new` in place of something passed over; the file was read up to `read`,
    /// which it does not reach past.
    fn put(&mut self, new: &[u8], read: usize) -> Walked<()> {
        let end = self.kept.checked_add(new.len()).ok_or(CannotClean)?;
        ensure(end <= read && end <= self.bytes().len())?;
        self.patch(self.kept, new)?;
        self.kept = end;
        Ok(())
    }

    /// Writes `new` over what was kept at `at`.
    fn patch(&mut self, at: usize, new: &[u8]) -> Walked<()> {
        if let Bytes::Taken(bytes) = &mut self.bytes {
            at.checked_add(new.len())
                .and_then(|end| bytes.get_mut(at..end))
                .ok_or(CannotClean)?
                .copy_from_slice(new);
        }
        Ok(())
    }

    /// What was kept, with `new` put in. Nothing of a file that was only looked at.
    fn finish(self, new: Option<New>) -> Vec<u8> {
        let Bytes::Taken(mut bytes) = self.bytes else {
            return Vec::new();
        };
        bytes.truncate(self.kept);
        if let Some(new) = new {
            // Nearly always there is room: it replaces a larger block. Else just as much
            // more, not the double that a growing `Vec` takes.
            bytes.reserve_exact(new.bytes.len());
            let at = new.at.min(bytes.len());
            bytes.splice(at..at, new.bytes);
        }
        bytes
    }
}

/// The length of [`turned`].
const TURNED: usize = 26;

/// How a picture is to be turned, as the orientation tag of its Exif (`tiff`, from the
/// TIFF header on) says. Some writers put the JPEG's `Exif\0\0` in front where it does
/// not belong (WebP, PNG): passed over.
fn orientation(exif: &[u8]) -> Option<u16> {
    let tiff = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    crate::images::tiff_orientation(tiff)
}

/// An Exif block, from the TIFF header on, that says how the picture is to be turned and
/// nothing else. `None` for a picture that stands upright, or whose orientation is none
/// there is.
fn turned(orientation: Option<u16>) -> Option<[u8; TURNED]> {
    let orientation = orientation
        .and_then(|orientation| u8::try_from(orientation).ok())
        .filter(|orientation| (2..=8).contains(orientation))?;
    let mut tiff = [0; TURNED];
    let (header, rest) = tiff.split_at_mut(8);
    // Little endian; the first directory follows at 8.
    header.copy_from_slice(b"II\x2a\0\x08\0\0\0");
    // One entry: tag 0x0112, one 16-bit number, its value; and no directory after it.
    let entry = [1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0];
    rest.iter_mut().zip(entry).for_each(|(to, from)| *to = from);
    Some(tiff)
}
