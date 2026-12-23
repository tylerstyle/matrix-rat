//! What a downloaded file is, by its own bytes. What its sender calls it, or says it
//! is, plays no part: a program named `photo.jpg` is not a picture.
//!
//! Only what is surely one of a few well-known kinds is named. All else is `.bin`, and
//! text of any kind is `.txt`: a page, a script or a launcher that came as a file is
//! nothing that a double-click would run.

/// A kind of file: its type, and the ending it is saved with (without the dot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileType {
    pub mime: &'static str,
    pub ending: &'static str,
}

const fn kind(mime: &'static str, ending: &'static str) -> FileType {
    FileType { mime, ending }
}

const UNKNOWN: FileType = kind("application/octet-stream", "bin");
const TEXT: FileType = kind("text/plain", "txt");
const PDF: FileType = kind("application/pdf", "pdf");

/// What `bytes` are. A text is read to its end (it takes one byte that is none to not
/// be one), all else is known by its start.
///
/// Text is text however it begins: "GIF89a is a format" is no picture. Every other kind
/// here has bytes in it that no text has, but for a PDF, which can do without.
pub fn of(bytes: &[u8]) -> FileType {
    match by_start(bytes) {
        Some(PDF) => PDF,
        _ if is_text(bytes) => TEXT,
        Some(found) => found,
        None => UNKNOWN,
    }
}

/// The size of a picture as it is shown, in pixels, if `bytes` are one that this
/// program can read. Only its header is looked at.
pub fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    of(bytes).mime.starts_with("image/").then_some(())?;
    crate::images::check_browser_bitmap_header(bytes)
        .ok()
        .map(|header| header.oriented_dimensions)
}

fn by_start(bytes: &[u8]) -> Option<FileType> {
    let has = |at: usize, what: &[u8]| bytes.get(at..).is_some_and(|rest| rest.starts_with(what));
    let known: [(&[u8], FileType); 13] = [
        (b"\x89PNG\r\n\x1a\n", kind("image/png", "png")),
        (b"\xff\xd8\xff", kind("image/jpeg", "jpg")),
        (b"GIF87a", kind("image/gif", "gif")),
        (b"GIF89a", kind("image/gif", "gif")),
        (b"%PDF-", PDF),
        (b"fLaC", kind("audio/flac", "flac")),
        (b"ID3", kind("audio/mpeg", "mp3")),
        (b"PK\x03\x04", kind("application/zip", "zip")),
        (b"\x1f\x8b\x08", kind("application/gzip", "gz")),
        (b"\xfd7zXZ\0", kind("application/x-xz", "xz")),
        (b"\x28\xb5\x2f\xfd", kind("application/zstd", "zst")),
        (
            b"7z\xbc\xaf\x27\x1c",
            kind("application/x-7z-compressed", "7z"),
        ),
        (b"OggS", kind("audio/ogg", "ogg")),
    ];
    if let Some((_, found)) = known.iter().find(|(start, _)| has(0, start)) {
        return Some(*found);
    }
    if has(0, b"RIFF") {
        return match bytes.get(8..12)? {
            b"WEBP" => Some(kind("image/webp", "webp")),
            b"WAVE" => Some(kind("audio/wav", "wav")),
            b"AVI " => Some(kind("video/x-msvideo", "avi")),
            _ => None,
        };
    }
    // Its first four bytes are its length: a few dozen, so the first two are none.
    if has(4, b"ftyp") && has(0, b"\0\0") {
        return Some(match bytes.get(8..12)? {
            b"avif" | b"avis" => kind("image/avif", "avif"),
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1" => {
                kind("image/heic", "heic")
            }
            b"M4A " | b"M4B " => kind("audio/mp4", "m4a"),
            b"qt  " => kind("video/quicktime", "mov"),
            _ => kind("video/mp4", "mp4"),
        });
    }
    if has(0, b"\x1a\x45\xdf\xa3") {
        // The name of the format stands in the first few elements.
        let start = bytes.get(..64.min(bytes.len()))?;
        let names = |name: &[u8]| start.windows(name.len()).any(|part| part == name);
        return if names(b"webm") {
            Some(kind("video/webm", "webm"))
        } else if names(b"matroska") {
            Some(kind("video/x-matroska", "mkv"))
        } else {
            None
        };
    }
    if has(257, b"ustar") {
        return Some(kind("application/x-tar", "tar"));
    }
    is_mp3(bytes).then_some(kind("audio/mpeg", "mp3"))
}

/// How long the MPEG audio frame (layer III) that `bytes` begin with is; `None` if they
/// begin with none.
fn frame(bytes: &[u8]) -> Option<usize> {
    const NEW: [usize; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const OLD: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let [sync, version, rates, ..] = *bytes.get(..4)? else {
        return None;
    };
    // Eleven bits set, and the two that say "layer III".
    if sync != 0xff || version & 0xe6 != 0xe2 {
        return None;
    }
    let (table, samples, divide) = match version >> 3 & 3 {
        3 => (NEW, 144_000, 1),
        2 => (OLD, 72_000, 2),
        0 => (OLD, 72_000, 4),
        _ => return None,
    };
    let kilobits = *table
        .get(usize::from(rates >> 4))
        .filter(|rate| **rate > 0)?;
    let hertz = *[44_100, 48_000, 32_000].get(usize::from(rates >> 2 & 3))? / divide;
    Some(samples * kilobits / hertz + usize::from(rates >> 1 & 1))
}

/// An MP3 without a tag: one frame, and another right behind it (two bytes alone are
/// found in anything).
fn is_mp3(bytes: &[u8]) -> bool {
    frame(bytes)
        .and_then(|length| bytes.get(length..))
        .is_some_and(|rest| frame(rest).is_some())
}

/// Whether all of it is text: UTF-8, and no control characters but line ends and tabs.
fn is_text(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && std::str::from_utf8(bytes).is_ok_and(|text| {
            !text.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ending(bytes: &[u8]) -> &'static str {
        of(bytes).ending
    }

    #[test]
    fn a_file_is_known_by_its_bytes() {
        for (bytes, expected) in [
            (&b"\x89PNG\r\n\x1a\n...."[..], "png"),
            (b"\xff\xd8\xff\xe0..JFIF", "jpg"),
            (b"GIF89a\x01\0\x01\0", "gif"),
            (b"RIFF\x10\0\0\0WEBPVP8 ", "webp"),
            (b"RIFF\x10\0\0\0WAVEfmt ", "wav"),
            (b"RIFF\x10\0\0\0AVI LIST", "avi"),
            (b"%PDF-1.7\n", "pdf"),
            (b"PK\x03\x04....", "zip"),
            (b"\0\0\0\x18ftypmp42....", "mp4"),
            (b"\0\0\0\x18ftypqt  ....", "mov"),
            (b"\0\0\0\x18ftypM4A ....", "m4a"),
            (b"\0\0\0\x18ftypheic....", "heic"),
            (b"\0\0\0\x18ftypavif....", "avif"),
            (b"\x1a\x45\xdf\xa3\x9fB\x86\x81\x01B\x82\x84webm", "webm"),
            (b"\x1a\x45\xdf\xa3\x9fB\x86\x81\x01B\x82\x88matroska", "mkv"),
            (b"OggS\0\x02", "ogg"),
            (b"ID3\x04\0\0", "mp3"),
            (b"fLaC\0\0", "flac"),
        ] {
            assert_eq!(ending(bytes), expected, "{:?}", bytes.escape_ascii());
        }
        // Each of the known starts, cut anywhere, is looked at without a fault.
        let whole = b"\0\0\0\x18ftypmp42RIFF";
        for end in 0..whole.len() {
            let _ = of(&whole[..end]);
        }
    }

    /// What a program would run, or a browser open as a page, is saved as text or as
    /// nothing in particular.
    #[test]
    fn a_page_a_script_and_a_program_get_a_harmless_ending() {
        for text in [
            "<!doctype html><script>alert(1)</script>",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            "#!/bin/sh\nrm -rf ~\n",
            "[Desktop Entry]\nExec=sh\n",
            "ordinary words, \u{fc} and \u{1f400}\r\n\ttoo",
            // Words that begin as another kind of file does.
            "the ftype is wrong",
            "var ftyp = 1;",
            "GIF89a is a format",
            "ID3 tags, explained",
            "OggS, fLaC and others",
            "RIFF: WAVE and WEBP",
        ] {
            assert_eq!(of(text.as_bytes()), TEXT, "{text}");
        }
        for bytes in [
            &b""[..],
            b"\x7fELF\x02\x01\x01\0",
            b"MZ\x90\0",
            // An escape sequence is no text for a terminal.
            b"words\x1b[31m",
            b"half a letter \xc3",
            // The mark of UTF-16, which looks like the start of an MPEG frame.
            b"\xff\xfeh\0i\0",
            b"\x1a\x45\xdf\xa3unheard of",
            b"RIFF\x10\0\0\0????",
            // Text in an older encoding.
            b"the ftype f\xfcr all",
        ] {
            assert_eq!(of(bytes), UNKNOWN, "{:?}", bytes.escape_ascii());
        }
    }

    #[test]
    fn an_mp3_without_a_tag_takes_two_frames() {
        // MPEG 1, layer III, 128 kbit/s, 44.1 kHz: 417 bytes.
        let mut sound = vec![0u8; 2 * 417];
        for at in [0, 417] {
            sound[at..at + 4].copy_from_slice(b"\xff\xfb\x90\x00");
        }
        assert_eq!(frame(&sound), Some(417));
        assert_eq!(ending(&sound), "mp3");
        assert_eq!(ending(&sound[..417]), "bin");
        sound[417] = 0;
        assert_eq!(ending(&sound), "bin");
    }

    #[test]
    fn the_size_of_a_picture_is_read_from_its_header() {
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(7, 5)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(picture_size(&png), Some((7, 5)));
        assert_eq!(picture_size(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(picture_size(b"words"), None);
    }
}
